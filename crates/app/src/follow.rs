//! Hears of what changes on a drive after it was scanned.

use crate::disk::Disk;
use fx_index::Live;
use fx_volume::journal::{Changes, Problem};
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

/// How often to ask how full the drive is.
const CAPACITY: Duration = Duration::from_secs(1);

/// Capacity and bytes in use.
pub type Capacity = (u64, u64);

pub struct Fresh {
    pub changes: Changes,
    pub capacity: Option<Capacity>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// What happened during the scan is still to come.
    CatchingUp,
    Live,
    /// So much has changed that it takes a new scan.
    Behind,
    /// Why there is nothing more to come.
    Ended(String),
}

pub struct Follow {
    pub live: Live,
    pub state: State,
    news: Receiver<io::Result<Fresh>>,
    /// Already taken, but nobody could use it yet.
    waiting: Option<Fresh>,
    stop: Box<dyn Fn() + Send>,
}

impl Follow {
    /// `next` waits for the next changes, and fails once `stop` is called. `wake`
    /// is called when there are some.
    pub fn start(
        disk: &Disk,
        mut next: impl FnMut() -> io::Result<Changes> + Send + 'static,
        stop: impl Fn() + Send + 'static,
        capacity: impl Fn() -> Option<Capacity> + Send + 'static,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        // As long as the window does not take them, the changes are better off in the journal.
        let (send, news) = sync_channel(0);
        std::thread::spawn(move || {
            let mut asked = None::<Instant>;
            loop {
                let changes = next();
                let last = changes.is_err();
                let capacity = asked.is_none_or(|t| t.elapsed() > CAPACITY).then(|| {
                    asked = Some(Instant::now());
                    capacity()
                });
                let fresh = changes.map(|changes| Fresh { changes, capacity: capacity.flatten() });
                wake();
                if send.send(fresh).is_err() || last {
                    return;
                }
            }
        });
        Self {
            live: Live::new(&disk.tree),
            state: State::CatchingUp,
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
            news: sync_channel(0).1,
            waiting: None,
            stop: Box::new(|| {}),
        };
        follow.end(why);
        follow
    }

    /// What there is to apply, if anything.
    pub fn next(&mut self) -> Option<Fresh> {
        if self.waiting.is_some() {
            return self.waiting.take();
        }
        if matches!(self.state, State::Behind | State::Ended(_)) {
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
            Some(Problem::TooOld) => State::Behind,
            Some(Problem::NoJournal) => {
                State::Ended("Windows keeps no journal of this drive, so changes cannot be followed.".into())
            }
            None => State::Ended(format!("Changes cannot be followed any more. The reason given is: {why}.")),
        };
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        (self.stop)();
    }
}
