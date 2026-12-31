//! Hears of what changes on a drive after it was scanned.

use crate::disk::Disk;
use crate::words::here;
use fx_index::{Ask, Live};
use fx_ntfs::Seen;
use fx_volume::journal::{Changes, Position, Problem};
use fx_volume::watch::Remote;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

/// What `next` fails with if the user does not give administrator rights. Windows has the same.
pub const DECLINED: i32 = 1223;

/// How often to ask how full the drive is.
const CAPACITY: Duration = Duration::from_secs(1);

/// Capacity and bytes in use.
pub type Capacity = (u64, u64);

pub enum Fresh {
    Changes(Box<Changes>),
    /// What is in some folders now, on a drive without news about single files.
    Seen(Box<Seen>),
    Capacity(Capacity),
}

impl From<Changes> for Fresh {
    fn from(changes: Changes) -> Self {
        Self::Changes(Box::new(changes))
    }
}

impl From<Seen> for Fresh {
    fn from(seen: Seen) -> Self {
        Self::Seen(Box::new(seen))
    }
}

impl Fresh {
    /// Whether nothing more is to come for now.
    pub fn is_last(&self) -> bool {
        match self {
            Self::Changes(changes) => changes.up_to_date,
            Self::Seen(seen) => seen.up_to_date,
            Self::Capacity(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// What happened since the drive was read is still to come.
    CatchingUp,
    /// It takes administrator rights, and the user does not give them.
    Declined,
    Live,
    /// So much has changed that it takes a new scan.
    Behind,
    /// Why there is nothing more to come.
    Ended(String),
}

pub struct Follow {
    pub live: Live,
    pub state: State,
    /// Everything up to here is applied.
    pub position: Option<Position>,
    /// It goes on from what was kept from an earlier time. If that does not
    /// work for any reason, the drive has to be read again.
    pub from_store: bool,
    /// Answers questions about single folders, if that is how it is followed.
    pub remote: Option<Remote>,
    /// Files have the same numbers when the drive is read again.
    pub lasting: bool,
    news: Receiver<io::Result<Fresh>>,
    /// Already taken, but nobody could use it yet.
    waiting: Option<Fresh>,
    stop: Box<dyn Fn() + Send>,
}

impl Follow {
    /// `next` waits for the next changes, and fails once `stop` is called. `wake`
    /// is called when there are some.
    pub fn start<T: Into<Fresh>>(
        disk: &Disk,
        mut next: impl FnMut() -> io::Result<T> + Send + 'static,
        stop: impl Fn() + Send + 'static,
        capacity: impl Fn() -> Option<Capacity> + Send + 'static,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        // As long as the window does not take them, the changes are better off in the journal.
        let (send, news) = sync_channel(1);
        // Tells that something has changed since it was last asked how full the drive is.
        let (changed, ask) = sync_channel(1);
        let (send_capacity, wake_too) = (send.clone(), wake.clone());
        std::thread::spawn(move || {
            loop {
                let news = next();
                let last = news.is_err();
                if send.send(news.map(Into::into)).is_err() || last {
                    return wake();
                }
                wake();
                let _ = changed.try_send(());
            }
        });
        std::thread::spawn(move || {
            let mut asked = None::<Instant>;
            // The answer always comes after the last change, so that both fit together in the end.
            while ask.recv().is_ok() {
                if let Some(rest) = asked.and_then(|t| CAPACITY.checked_sub(t.elapsed())) {
                    std::thread::sleep(rest);
                    let _ = ask.try_recv();
                }
                asked = Some(Instant::now());
                let Some(capacity) = capacity() else { continue };
                if send_capacity.send(Ok(Fresh::Capacity(capacity))).is_err() {
                    return;
                }
                wake_too();
            }
        });
        Self {
            live: Live::new(&disk.tree),
            state: State::CatchingUp,
            position: None,
            from_store: false,
            remote: None,
            lasting: true,
            news,
            waiting: None,
            stop: Box::new(stop),
        }
    }

    /// For a drive that cannot be followed.
    pub fn failed(disk: &Disk, why: &io::Error) -> Self {
        let mut follow = Self {
            live: Live::new(&disk.tree),
            state: State::CatchingUp,
            position: None,
            from_store: false,
            remote: None,
            lasting: true,
            news: sync_channel(0).1,
            waiting: None,
            stop: Box::new(|| {}),
        };
        follow.end(why);
        follow
    }

    /// Has some folders looked at.
    pub fn ask(&self, asks: Vec<Ask>) {
        if let Some(remote) = &self.remote {
            asks.into_iter().for_each(|a| remote.ask(a.path, a.deep, a.again));
        }
    }

    /// What there is to apply, if anything.
    pub fn next(&mut self) -> Option<Fresh> {
        if self.waiting.is_some() {
            return self.waiting.take();
        }
        if !matches!(self.state, State::CatchingUp | State::Live) {
            return None;
        }
        match self.news.try_recv() {
            Ok(Ok(fresh)) => Some(fresh),
            Ok(Err(e)) => {
                self.end(&e);
                None
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.end(&io::ErrorKind::BrokenPipe.into());
                None
            }
        }
    }

    /// Takes something back until later.
    pub fn put_back(&mut self, fresh: Fresh) {
        self.waiting = Some(fresh);
    }

    fn end(&mut self, why: &io::Error) {
        self.state = match Problem::of(why) {
            _ if why.raw_os_error() == Some(DECLINED) => State::Declined,
            Some(Problem::Removed) => {
                State::Ended("The drive was about to be taken out, so nothing here uses it any more.".into())
            }
            _ if self.from_store && self.state == State::CatchingUp => State::Behind,
            Some(Problem::TooOld) => State::Behind,
            Some(Problem::NoJournal) => {
                State::Ended("Windows keeps no journal of this drive, so changes cannot be followed.".into())
            }
            None if why.kind() == io::ErrorKind::NotFound => {
                State::Ended("The folder is not there any more. It was moved, renamed or deleted.".into())
            }
            None if why.kind() == io::ErrorKind::Unsupported => State::Ended(
                here!(
                    "Windows does not tell reliably what changes on network drives. F5 scans again.",
                    "macOS does not tell what changes on network disks. ⌘R scans again."
                )
                .into(),
            ),
            None => State::Ended(format!("Changes cannot be followed any more. The reason given is: {why}.")),
        };
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        (self.stop)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Follows until there is nothing more, and gives the state after each step.
    fn states(from_store: bool, news: Vec<Result<bool, i32>>) -> Vec<State> {
        let disk = crate::synthetic::disk(1_000);
        let mut news = news.into_iter();
        let next = move || match news.next().expect("no more after a failure") {
            Ok(up_to_date) => Ok(Changes { up_to_date, ..Changes::default() }),
            Err(e) => Err(io::Error::from_raw_os_error(e)),
        };
        let mut follow = Follow::start(&disk, next, || {}, || None, Arc::new(|| {}));
        follow.from_store = from_store;
        let mut all = vec![follow.state.clone()];
        while matches!(follow.state, State::CatchingUp | State::Live) {
            if matches!(follow.next(), Some(Fresh::Changes(c)) if c.up_to_date) {
                follow.state = State::Live;
            }
            if all.last() != Some(&follow.state) {
                all.push(follow.state.clone());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(follow.next().is_none());
        all
    }

    #[test]
    fn the_last_change_is_followed_by_how_full_it_is() {
        let disk = crate::synthetic::disk(1_000);
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let next = move || match wait.recv() {
            Ok(()) => Ok(Changes::default()),
            Err(_) => Err(io::ErrorKind::Interrupted.into()),
        };
        let clock = Instant::now();
        let capacity = move || Some((1, clock.elapsed().as_micros() as u64));
        let mut follow = Follow::start(&disk, next, || {}, capacity, Arc::new(|| {}));
        let mut last = 0;
        for _ in 0..5 {
            last = clock.elapsed().as_micros() as u64;
            go.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        let (mut changes, mut asked) = (0, Vec::new());
        while changes < 5 || asked.last().is_none_or(|&t| t < last) {
            assert!(clock.elapsed() < 20 * CAPACITY);
            match follow.next() {
                Some(Fresh::Changes(_) | Fresh::Seen(_)) => changes += 1,
                Some(Fresh::Capacity((_, t))) => asked.push(t),
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        assert!(asked.len() < 5, "not after every change");
    }

    #[test]
    fn failures_have_the_right_consequences() {
        use State::{Behind, CatchingUp, Declined, Ended, Live};
        let raw = |p: Problem| io::Error::from(p).raw_os_error().unwrap();
        let [too_old, no_journal] = [Problem::TooOld, Problem::NoJournal].map(raw);
        assert_eq!(states(true, vec![Err(DECLINED)]), [CatchingUp, Declined]);
        let removed = states(true, vec![Err(raw(Problem::Removed))]).pop();
        assert!(matches!(removed, Some(Ended(_))), "reading it again would keep it in use: {removed:?}");
        assert_eq!(states(true, vec![Err(too_old)]), [CatchingUp, Behind]);
        // Without a journal nothing is known about what happened since it was kept.
        assert_eq!(states(true, vec![Ok(false), Err(no_journal)]), [CatchingUp, Behind]);
        assert_eq!(states(true, vec![Err(5)]), [CatchingUp, Behind]);
        assert_eq!(states(false, vec![Ok(true), Err(too_old)]), [CatchingUp, Live, Behind]);
        for (from_store, news) in [(false, vec![Err(no_journal)]), (true, vec![Ok(true), Err(5)])] {
            let last = states(from_store, news).pop();
            assert!(matches!(last, Some(Ended(_))), "{last:?}");
        }
    }
}
