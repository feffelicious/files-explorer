//! The side with administrator rights.

use crate::message::{Command, Done, Reply};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use fx_volume::journal::{Changes, Position, Problem};
use fx_volume::mft::{Mft, Options};
use fx_volume::{Sink, Source};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How often to look into the journal. Costs next to nothing if there is nothing new.
const POLL: Duration = Duration::from_millis(250);

/// Gives what has changed since the last time, which may be nothing.
pub type News = Box<dyn FnMut() -> io::Result<Changes>>;

/// What the commands are about.
pub trait Drives {
    /// Scans the drive with this letter.
    fn scan(&self, drive: char, sink: Sink<'_>) -> io::Result<Done>;

    /// Follows the drive with this letter from a position on.
    fn follow(&self, drive: char, from: Position) -> io::Result<News>;
}

/// Something that can only be scanned.
impl<F: Fn(char, Sink<'_>) -> io::Result<Done>> Drives for F {
    fn scan(&self, drive: char, sink: Sink<'_>) -> io::Result<Done> {
        self(drive, sink)
    }

    fn follow(&self, _: char, _: Position) -> io::Result<News> {
        Err(Problem::NoJournal.into())
    }
}

/// The drives of this computer.
#[cfg(windows)]
pub struct Local;

#[cfg(windows)]
impl Drives for Local {
    fn scan(&self, drive: char, sink: Sink<'_>) -> io::Result<Done> {
        scan_volume(&Source::new(&format!("{drive}:")), sink)
    }

    fn follow(&self, drive: char, from: Position) -> io::Result<News> {
        let mut follower = fx_volume::journal::Follower::open(&Source::new(&format!("{drive}:")), from)?;
        Ok(Box::new(move || follower.read()))
    }
}

/// Takes whether to stop, and when the next changes are wanted.
type Work<'a> = Box<dyn FnOnce(&AtomicBool, &Receiver<()>) -> Reply + Send + 'a>;

/// Something that goes on until it is done or this is dropped.
struct Job<'s> {
    stop: Arc<AtomicBool>,
    /// Passes on that the next changes are wanted.
    next: Sender<()>,
    thread: std::thread::ScopedJoinHandle<'s, ()>,
}

impl Drop for Job<'_> {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

/// Carries out commands until the other side closes the pipe.
pub fn serve(
    mut commands: impl Read,
    replies: impl Write + Send,
    drives: impl Drives + Sync,
) -> io::Result<()> {
    let replies = Mutex::new(replies);
    let (replies, drives) = (&replies, &drives);
    std::thread::scope(|s| {
        let mut jobs = HashMap::<u32, Job<'_>>::new();
        loop {
            // The end drops all jobs, and that ends them.
            let Some(command) = Command::read(&mut commands)? else { return Ok(()) };
            jobs.retain(|_, job| !job.thread.is_finished());
            let (id, work): (u32, Work<'_>) = match command {
                Command::Next { id } => {
                    if let Some(job) = jobs.get(&id) {
                        let _ = job.next.send(());
                    }
                    continue;
                }
                Command::Stop { id } => {
                    jobs.remove(&id);
                    continue;
                }
                Command::Scan { id, drive } => {
                    let scan = move |stop: &AtomicBool, _: &Receiver<()>| {
                        let sink = |piece| {
                            if stop.load(Relaxed) || send(replies, id, &Reply::Piece(piece)).is_err() {
                                return ControlFlow::Break(());
                            }
                            ControlFlow::Continue(())
                        };
                        drives.scan(char::from(drive), &sink).map_or_else(Reply::Failed, Reply::Done)
                    };
                    (id, Box::new(scan))
                }
                Command::Follow { id, drive, from } => {
                    let follow = move |_: &AtomicBool, wanted: &Receiver<()>| {
                        let pass_on = |changes| send(replies, id, &Reply::Changes(changes));
                        let news = drives.follow(char::from(drive), from);
                        let end = news.and_then(|news| tell(news, wanted, pass_on));
                        Reply::Failed(end.err().unwrap_or_else(|| io::ErrorKind::Interrupted.into()))
                    };
                    (id, Box::new(follow))
                }
            };
            let stop = Arc::new(AtomicBool::new(false));
            let (next, wanted) = unbounded();
            let stopped = stop.clone();
            let thread = s.spawn(move || {
                // The app waits for an answer, whatever happens here.
                let reply = catch_unwind(AssertUnwindSafe(|| work(&stopped, &wanted)))
                    .unwrap_or_else(|_| Reply::Failed(io::Error::other("the helper made a mistake")));
                // If this fails the app is gone, and there will be no more commands.
                let _ = send(replies, id, &reply);
            });
            jobs.insert(id, Job { stop, next, thread });
        }
    })
}

/// Passes on changes, whenever they are wanted and there are any. Ends when nobody can want them any more.
fn tell(mut news: News, wanted: &Receiver<()>, send: impl Fn(Changes) -> io::Result<()>) -> io::Result<()> {
    // The first time it also tells of no changes, so that the app knows that it is up to date.
    let mut told = false;
    while wanted.recv().is_ok() {
        loop {
            let changes = news()?;
            let more = !changes.up_to_date;
            if !told || !changes.records.is_empty() {
                told = true;
                send(changes)?;
                if more {
                    break;
                }
            }
            // Gathers what happens within this time, and lets a file be written before looking at it again.
            match wanted.recv_timeout(POLL) {
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
                Err(RecvTimeoutError::Timeout) | Ok(()) => {}
            }
        }
    }
    Ok(())
}

/// Reads the MFT of a volume, or of an image of one.
pub fn scan_volume(source: &Source, sink: Sink<'_>) -> io::Result<Done> {
    // Before anything else, so that no change can be missed.
    #[cfg(windows)]
    let position = source.is_live().then(|| fx_volume::journal::start(source).ok()).flatten();
    #[cfg(not(windows))]
    let position = None;
    let mft = Mft::open(source)?;
    let scan = mft.scan_into(Options::suggested(&mft), sink)?;
    let (capacity, used) = (mft.geometry.volume_bytes(), mft.used_bytes().ok());
    Ok(Done { capacity, used, reread: scan.reread, position })
}

fn send(replies: &Mutex<impl Write>, id: u32, reply: &Reply) -> io::Result<()> {
    thread_local!(static MESSAGE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) });
    MESSAGE.with_borrow_mut(|message| {
        // Outside the lock, so that threads do it at the same time.
        reply.encode(id, message);
        // Another thread's panic does not make the pipe unusable.
        let mut replies = replies.lock().unwrap_or_else(PoisonError::into_inner);
        replies.write_all(message)?;
        replies.flush()
    })
}
