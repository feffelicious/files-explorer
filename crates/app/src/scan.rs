//! Scans in the background, so that the window never waits.

use crate::disk::Disk;
use crate::follow::Follow;
use fx_index::{NONE, Tree};
use fx_ipc::Session;
use fx_volume::journal::{Position, Problem};
use fx_volume::{Piece, drives, in_order, walk};
use std::io;
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::time::{Duration, Instant};

/// When to first show what has been found so far. Later ones come less often,
/// so that at most a tenth of the time goes into them.
const FIRST_LOOK: Duration = Duration::from_millis(700);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// So many made-up files, for trying out the design.
    MadeUp(u32),
    /// The same, but things change all the time.
    Busy(u32),
    Drive(char),
    Folder(PathBuf),
    /// A copy of a whole NTFS volume in a file, for development.
    Image(PathBuf),
}

impl Target {
    /// From what the user typed, dropped or chose. For a file, the folder it is in.
    pub fn from_path(path: &Path) -> io::Result<Self> {
        if let Some(letter) = drive_letter(path) {
            return Ok(Self::Drive(letter));
        }
        let path = std::path::absolute(path)?;
        let folder = if std::fs::metadata(&path)?.is_dir() { &path } else { path.parent().unwrap_or(&path) };
        Ok(drive_letter(folder).map_or_else(|| Self::Folder(folder.to_owned()), Self::Drive))
    }

    pub fn name(&self) -> String {
        match self {
            Self::MadeUp(_) | Self::Busy(_) => "C:".to_owned(),
            Self::Drive(letter) => format!("{letter}:"),
            Self::Folder(path) | Self::Image(path) => path.display().to_string(),
        }
    }
}

/// `C:` and `C:\`, but not `C:folder`, which means something else.
fn drive_letter(path: &Path) -> Option<char> {
    let mut text = path.to_str()?.trim_end_matches(['\\', '/']).chars();
    match (text.next()?, text.next(), text.next()) {
        (letter, Some(':'), None) if letter.is_ascii_alphabetic() => Some(letter.to_ascii_uppercase()),
        _ => None,
    }
}

/// Splits a folder's path into its drive and the names below it.
pub fn below_drive(path: &Path) -> Option<(char, Vec<String>)> {
    let mut parts = path.components();
    let Component::Prefix(prefix) = parts.next()? else { return None };
    let letter = drive_letter(Path::new(prefix.as_os_str()))?;
    let names = parts.filter_map(|p| match p {
        Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
        _ => None,
    });
    Some((letter, names.collect()))
}

/// Why a drive was read folder by folder, which is slower and less exact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// Only a folder was asked for, or the drive has no MFT.
    NoOtherWay,
    /// The user does not want to give administrator rights.
    Declined,
    /// The helper could not do it.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum How {
    MadeUp,
    WholeDrive,
    FolderByFolder(Why),
}

/// What a scan found.
pub struct Found {
    pub disk: Disk,
    pub how: How,
    pub took: Duration,
    /// False while the scan goes on, and if it was stopped.
    pub complete: bool,
    /// Tells what changes from now on. Only for whole drives.
    pub follow: Option<Follow>,
}

pub enum Event {
    SoFar(Box<Found>),
    Done(Box<Found>),
    Failed(String),
    /// Stopped before there was anything to show.
    Stopped,
}

/// The helper with administrator rights. Windows asks for them once at most,
/// unless the user wants to be asked again.
pub struct Access {
    window: isize,
    state: Mutex<State>,
}

#[derive(Clone)]
enum State {
    NotAsked,
    Declined,
    Granted(Arc<Session>),
}

impl Access {
    /// `window` is the handle of the window to ask in front of.
    pub fn new(window: isize) -> Arc<Self> {
        Arc::new(Self { window, state: Mutex::new(State::NotAsked) })
    }

    /// The next scan may ask again.
    pub fn forget_no(&self) {
        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            // The question is on the screen right now.
            Err(TryLockError::WouldBlock) => return,
        };
        if matches!(*state, State::Declined) {
            *state = State::NotAsked;
        }
    }

    fn helper(&self, progress: &Progress) -> Result<Arc<Session>, Why> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            State::Granted(session) => return Ok(session.clone()),
            State::Declined => return Err(Why::Declined),
            State::NotAsked => {}
        }
        progress.step(Step::Asking);
        match start_helper(self.window) {
            Ok(Some(session)) => {
                let session = Arc::new(session);
                *state = State::Granted(session.clone());
                Ok(session)
            }
            Ok(None) => {
                *state = State::Declined;
                Err(Why::Declined)
            }
            Err(e) => Err(Why::Failed(e.to_string())),
        }
    }

    /// Something is wrong with the helper. The next scan starts another.
    fn give_up(&self) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = State::NotAsked;
    }

    #[cfg(test)]
    fn with(state: State) -> Arc<Self> {
        Arc::new(Self { window: 0, state: Mutex::new(state) })
    }
}

/// Nothing if the user said no.
#[cfg(windows)]
fn start_helper(window: isize) -> io::Result<Option<Session>> {
    match fx_ipc::start_helper(window) {
        Ok(session) => Ok(Some(session)),
        Err(e) if fx_ipc::was_declined(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(not(windows))]
fn start_helper(_: isize) -> io::Result<Option<Session>> {
    Err(io::ErrorKind::Unsupported.into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Starting,
    /// Windows' question about administrator rights is on the screen.
    Asking,
    Reading,
    /// Everything is read, and only has to be put in order.
    Arranging,
}

/// Kept up to date by the scan, for the window to read.
#[derive(Default)]
struct Progress {
    step: AtomicU8,
    files: AtomicU64,
    bytes: AtomicU64,
    pieces: AtomicU32,
    of: AtomicU32,
    /// Bytes in use on the drive, or 0 if that is not known.
    used: AtomicU64,
    stop: AtomicBool,
}

impl Progress {
    fn step(&self, step: Step) {
        self.step.store(step as u8, Relaxed);
    }

    fn count(&self, piece: &Piece) -> ControlFlow<()> {
        self.files.fetch_add(piece.batch.files.len() as u64, Relaxed);
        let bytes = piece.batch.files.iter().map(|f| f.allocated).fold(0, u64::saturating_add);
        self.bytes.fetch_add(bytes, Relaxed);
        self.of.store(piece.of, Relaxed);
        self.pieces.fetch_add(1, Relaxed);
        self.go_on()
    }

    fn go_on(&self) -> ControlFlow<()> {
        if self.stop.load(Relaxed) { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
    }

    /// Before starting over in another way.
    fn reset(&self) {
        for counter in [&self.files, &self.bytes, &self.used] {
            counter.store(0, Relaxed);
        }
        self.pieces.store(0, Relaxed);
        self.of.store(0, Relaxed);
    }
}

pub struct Status {
    pub step: Step,
    /// Files and folders.
    pub files: u64,
    pub bytes: u64,
    /// How much is done, from 0 to 1, if there is a way to tell.
    pub fraction: Option<f32>,
}

/// A scan. Dropping it stops the scan.
pub struct Job {
    pub target: Target,
    pub started: Instant,
    progress: Arc<Progress>,
    events: Receiver<Event>,
}

impl Job {
    /// Calls `wake` whenever there is something new.
    pub fn start(target: Target, access: Arc<Access>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let progress = Arc::new(Progress::default());
        let (send, events) = channel();
        let work =
            Work { progress: progress.clone(), events: send, wake: Arc::new(wake), started: Instant::now() };
        let what = target.clone();
        std::thread::spawn(move || {
            // Whatever happens, the window must not wait forever.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work.scan(&what, &access)));
            work.tell(match result {
                Ok(Ok(found)) => Event::Done(Box::new(found)),
                Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => Event::Stopped,
                Ok(Err(e)) => Event::Failed(explain(&e)),
                Err(_) => Event::Failed("This is a mistake in Files Explorer.".to_owned()),
            });
        });
        Self { target, started: Instant::now(), progress, events }
    }

    pub fn status(&self) -> Status {
        let p = &self.progress;
        let step = match p.step.load(Relaxed) {
            1 => Step::Asking,
            2 => Step::Reading,
            3 => Step::Arranging,
            _ => Step::Starting,
        };
        let (bytes, used, of) = (p.bytes.load(Relaxed), p.used.load(Relaxed), p.of.load(Relaxed));
        let fraction = if step == Step::Arranging {
            Some(1.0)
        } else if of > 0 {
            Some(p.pieces.load(Relaxed) as f32 / of as f32)
        } else {
            // Not exact, so it must not look finished before it is.
            (used > 0).then(|| (bytes as f64 / used as f64).min(0.98) as f32)
        };
        Status { step, files: p.files.load(Relaxed), bytes, fraction }
    }

    /// Ends the scan early. What was found so far still arrives, if it is of any use.
    pub fn stop(&self) {
        self.progress.stop.store(true, Relaxed);
    }

    pub fn event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop();
    }
}

fn explain(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => "It cannot be found. Was it moved, renamed or unplugged?".to_owned(),
        io::ErrorKind::PermissionDenied => "Your Windows account may not open it.".to_owned(),
        _ => format!("The reason given is: {e}."),
    }
}

struct Work {
    progress: Arc<Progress>,
    events: Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
    started: Instant,
}

impl Work {
    fn tell(&self, event: Event) {
        // Fails when nobody is interested any more.
        let _ = self.events.send(event);
        (self.wake)();
    }

    fn scan(&self, target: &Target, access: &Access) -> io::Result<Found> {
        match target {
            Target::MadeUp(files) => {
                self.progress.step(Step::Arranging);
                Ok(self.found(crate::synthetic::disk(*files), How::MadeUp))
            }
            Target::Busy(files) => {
                self.progress.step(Step::Arranging);
                let found = self.found(crate::synthetic::disk(*files), How::MadeUp);
                let mut busy = crate::synthetic::Busy::new(*files);
                let next = move || {
                    std::thread::sleep(Duration::from_millis(250));
                    Ok(busy.next())
                };
                let follow = Follow::start(&found.disk, next, || {}, || None, self.wake.clone());
                Ok(Found { follow: Some(follow), ..found })
            }
            Target::Folder(path) => self.walk(path, target.name(), None, Why::NoOtherWay),
            Target::Image(path) => {
                let source = fx_volume::Source::new(&path.to_string_lossy());
                Ok(self.whole(target.name(), |sink| fx_ipc::scan_volume(&source, sink))?.0)
            }
            Target::Drive(letter) => self.drive(*letter, access),
        }
    }

    fn drive(&self, letter: char, access: &Access) -> io::Result<Found> {
        let volume = volume(letter);
        let mut why = Why::NoOtherWay;
        if volume.as_ref().is_some_and(drives::Volume::is_ntfs) {
            why = match access.helper(&self.progress) {
                Err(why) => why,
                Ok(session) => match self.whole(format!("{letter}:"), |sink| session.scan(letter, sink)) {
                    Err(e) if e.kind() != io::ErrorKind::Interrupted => {
                        access.give_up();
                        Why::Failed(e.to_string())
                    }
                    result => {
                        return result
                            .map(|(found, position)| self.follow(found, letter, &session, position));
                    }
                },
            };
        }
        // The question may have been on the screen for a while.
        if self.progress.go_on().is_break() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let capacity = volume.as_ref().map(capacity);
        self.walk(Path::new(&format!(r"{letter}:\")), format!("{letter}:"), capacity, why)
    }

    /// Has the helper tell what changes on the drive from now on.
    fn follow(&self, found: Found, letter: char, session: &Arc<Session>, from: Option<Position>) -> Found {
        let following =
            from.ok_or_else(|| Problem::NoJournal.into()).and_then(|from| session.follow(letter, from));
        let follow = match following.map(Arc::new) {
            Ok(following) => {
                let next = following.clone();
                let capacity = move || volume(letter).as_ref().map(capacity);
                Follow::start(
                    &found.disk,
                    move || next.next(),
                    move || following.stop(),
                    capacity,
                    self.wake.clone(),
                )
            }
            Err(e) => Follow::failed(&found.disk, &e),
        };
        Found { follow: Some(follow), ..found }
    }

    /// Reads the MFT with `scan`. Also gives where to follow the drive from.
    fn whole(
        &self,
        label: String,
        scan: impl FnOnce(fx_volume::Sink<'_>) -> io::Result<fx_ipc::Done>,
    ) -> io::Result<(Found, Option<Position>)> {
        self.progress.reset();
        self.progress.step(Step::Reading);
        let pieces = Mutex::new(Vec::new());
        let done = scan(&|piece| {
            slow_down();
            let go_on = self.progress.count(&piece);
            pieces.lock().unwrap_or_else(PoisonError::into_inner).push(piece);
            go_on
        })?;
        self.progress.step(Step::Arranging);
        let pieces = pieces.into_inner().unwrap_or_else(PoisonError::into_inner);
        let mut disk = arrange(label, pieces)?;
        disk.capacity = done.used.map(|used| (done.capacity, used));
        Ok((self.found(disk, How::WholeDrive), done.position))
    }

    /// Reads folder by folder, and shows what there is from time to time.
    fn walk(&self, root: &Path, label: String, capacity: Option<(u64, u64)>, why: Why) -> io::Result<Found> {
        self.progress.reset();
        self.progress.used.store(capacity.map_or(0, |(_, used)| used), Relaxed);
        self.progress.step(Step::Reading);
        let pieces = Mutex::new(Vec::<Arc<Piece>>::new());
        let how = How::FolderByFolder(why);
        let result = |pieces: Vec<Arc<Piece>>| {
            // Without copying, unless something else still uses it.
            let own = |p: Arc<Piece>| Arc::try_unwrap(p).unwrap_or_else(|p| (*p).clone());
            let mut disk = arrange(label.clone(), pieces.into_iter().map(own).collect())?;
            disk.capacity = capacity;
            io::Result::Ok(self.found(disk, how.clone()))
        };
        let end = std::thread::scope(|s| {
            let (ended, wait_for_end) = channel::<()>();
            let (pieces, result) = (&pieces, &result);
            s.spawn(move || {
                let mut wait = FIRST_LOOK;
                while wait_for_end.recv_timeout(wait) == Err(RecvTimeoutError::Timeout) {
                    let start = Instant::now();
                    let so_far = pieces.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    // Folders alone say nothing yet.
                    if let Some(found) = result(so_far).ok().filter(|f| f.disk.tree.totals.files > 0) {
                        self.tell(Event::SoFar(Box::new(Found { complete: false, ..found })));
                    }
                    wait = (start.elapsed() * 10).max(FIRST_LOOK);
                }
            });
            let end = walk::walk_into(root, walk::threads_for(root), &|piece| {
                slow_down();
                let go_on = self.progress.count(&piece);
                pieces.lock().unwrap_or_else(PoisonError::into_inner).push(Arc::new(piece));
                go_on
            });
            drop(ended);
            end
        });
        let complete = match end {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => false,
            Err(e) => return Err(e),
        };
        self.progress.step(Step::Arranging);
        let found = result(pieces.into_inner().unwrap_or_else(PoisonError::into_inner));
        match found {
            Ok(found) => Ok(Found { complete, ..found }),
            Err(_) if !complete => Err(io::ErrorKind::Interrupted.into()),
            Err(e) => Err(e),
        }
    }

    fn found(&self, disk: Disk, how: How) -> Found {
        Found { disk, how, took: self.started.elapsed(), complete: true, follow: None }
    }
}

fn arrange(label: String, pieces: Vec<Piece>) -> io::Result<Disk> {
    let tree = Tree::build(in_order(pieces));
    if tree.is_empty() || tree.root == NONE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "it has no root folder"));
    }
    Ok(Disk::new(label, tree, fx_volume::now()))
}

fn capacity(volume: &drives::Volume) -> (u64, u64) {
    (volume.capacity, volume.capacity.saturating_sub(volume.free))
}

#[cfg(windows)]
fn volume(letter: char) -> Option<drives::Volume> {
    drives::volume(letter)
}

#[cfg(not(windows))]
fn volume(_: char) -> Option<drives::Volume> {
    None
}

/// To see in a debug build what a slow disk looks like: `FX_SLOW` is in milliseconds per piece.
fn slow_down() {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("FX_SLOW").ok().and_then(|v| v.parse().ok()) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything a job has to say, up to the end.
    fn events(job: &Job) -> Vec<Event> {
        let mut all = Vec::new();
        loop {
            let event = job.events.recv_timeout(Duration::from_secs(30)).expect("an end");
            let last = !matches!(event, Event::SoFar(_));
            all.push(event);
            if last {
                return all;
            }
        }
    }

    /// Three folders with ten files each.
    struct Sample(PathBuf);

    impl Sample {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("fx-app-{name}-{}", std::process::id()));
            for folder in ["a", "b", "c"] {
                std::fs::create_dir_all(root.join(folder)).unwrap();
                for file in 0..10 {
                    std::fs::write(root.join(folder).join(format!("{file}.txt")), [1; 5000]).unwrap();
                }
            }
            Self(root)
        }
    }

    impl Drop for Sample {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_folder_is_read_to_the_end() {
        let sample = Sample::new("whole");
        let target = Target::from_path(&sample.0).unwrap();
        assert_eq!(target, Target::from_path(&sample.0.join("a/1.txt")).map(|_| target.clone()).unwrap());
        assert_eq!(Target::from_path(&sample.0.join("a/1.txt")).unwrap(), Target::Folder(sample.0.join("a")));
        assert!(Target::from_path(&sample.0.join("missing")).is_err());
        let job = Job::start(target, Access::new(0), || {});
        let Some(Event::Done(found)) = events(&job).pop() else { panic!("no result") };
        assert!(found.complete && found.how == How::FolderByFolder(Why::NoOtherWay));
        assert_eq!(found.disk.tree.totals.files, 30);
        assert_eq!(job.status().files, 34);
        assert_eq!(job.status().step, Step::Arranging);
        assert_eq!(found.disk.name(found.disk.tree.root), sample.0.display().to_string());
    }

    #[test]
    fn a_missing_folder_is_explained() {
        let job = Job::start(Target::Folder("/no/such/folder".into()), Access::new(0), || {});
        let Some(Event::Failed(why)) = events(&job).pop() else { panic!("no error") };
        assert!(why.contains("cannot be found"), "{why}");
    }

    #[test]
    fn stopping_ends_the_scan() {
        let sample = Sample::new("stop");
        let progress = Arc::new(Progress::default());
        progress.stop.store(true, Relaxed);
        let (events, _receive) = channel();
        let work = Work { progress, events, wake: Arc::new(|| {}), started: Instant::now() };
        match work.scan(&Target::Folder(sample.0.clone()), &Access::new(0)) {
            Ok(found) => assert!(!found.complete),
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::Interrupted),
        }
    }

    #[test]
    fn a_no_is_remembered_until_asked_again() {
        let access = Access::with(State::Declined);
        assert!(access.helper(&Progress::default()).is_err_and(|why| why == Why::Declined));
        access.forget_no();
        assert!(matches!(*access.state.lock().unwrap(), State::NotAsked));
        let session =
            Session::local(|_: char, _: fx_volume::Sink<'_>| Err(io::ErrorKind::Other.into())).unwrap();
        let access = Access::with(State::Granted(Arc::new(session)));
        access.forget_no();
        assert!(access.helper(&Progress::default()).is_ok());
        access.give_up();
        assert!(matches!(*access.state.lock().unwrap(), State::NotAsked));
    }

    #[test]
    fn drives_are_recognised() {
        for (text, letter) in [("c:", Some('C')), (r"D:\", Some('D')), ("C:x", None), ("C", None), ("", None)]
        {
            assert_eq!(drive_letter(Path::new(text)), letter, "{text}");
        }
        #[cfg(windows)]
        {
            let (letter, names) = below_drive(Path::new(r"c:\Users\Anna")).unwrap();
            assert_eq!((letter, names), ('C', vec!["Users".to_owned(), "Anna".to_owned()]));
            assert!(below_drive(Path::new(r"\\server\share\x")).is_none());
        }
    }
}
