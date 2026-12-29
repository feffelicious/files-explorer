//! The app's side.

use crate::helper::Drives;
use crate::message::{Command, Done, Reply, malformed, read_message};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use fx_volume::Sink;
use fx_volume::journal::{Changes, Position};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

/// A helper that is ready for work. It ends when this is dropped.
pub struct Session {
    commands: Mutex<Box<dyn Write + Send>>,
    routes: Arc<Mutex<Routes>>,
    last_id: AtomicU32,
    /// Takes back the memory of messages that are dealt with.
    done_with: Sender<Vec<u8>>,
}

/// Who waits for the replies to which command. Nothing once the helper is gone.
type Routes = Option<HashMap<u32, Sender<Vec<u8>>>>;

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the helper has ended")
}

fn letter(drive: char) -> io::Result<u8> {
    let letter = u8::try_from(drive.to_ascii_uppercase()).ok().filter(u8::is_ascii_uppercase);
    letter.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a drive letter"))
}

impl Session {
    pub fn new(commands: impl Write + Send + 'static, mut replies: impl Read + Send + 'static) -> Self {
        let routes = Arc::new(Mutex::new(Some(HashMap::<u32, Sender<Vec<u8>>>::new())));
        let (done_with, used) = unbounded::<Vec<u8>>();
        let known = routes.clone();
        // Only empties the pipe, so that the helper does not have to wait.
        std::thread::spawn(move || {
            loop {
                let mut message = used.try_recv().unwrap_or_default();
                let Ok(id) = read_message(&mut replies, &mut message) else { break };
                let to = lock(&known).as_ref().and_then(|routes| routes.get(&id).cloned());
                // Without one it is left over from something that was stopped.
                if let Some(to) = to {
                    let _ = to.send(message);
                }
            }
            // Those who wait learn from this that nothing will come.
            *lock(&known) = None;
        });
        Self { commands: Mutex::new(Box::new(commands)), routes, last_id: AtomicU32::new(0), done_with }
    }

    /// A helper within this process, with this process' rights. For tests and measurements.
    pub fn local(drives: impl Drives + Send + Sync + 'static) -> io::Result<Self> {
        #[cfg(windows)]
        let ((theirs, commands), (replies, ours)) = crate::win::local_pipes()?;
        #[cfg(not(windows))]
        let ((theirs, commands), (replies, ours)) = (io::pipe()?, io::pipe()?);
        std::thread::spawn(move || crate::serve(theirs, ours, drives));
        Ok(Self::new(commands, replies))
    }

    fn send(&self, command: Command) -> io::Result<()> {
        command.write(&mut *lock(&self.commands))
    }

    /// Has replies with a new number sent to `to`.
    fn expect(&self, to: Sender<Vec<u8>>) -> io::Result<u32> {
        let id = self.last_id.fetch_add(1, Relaxed).wrapping_add(1);
        lock(&self.routes).as_mut().ok_or_else(gone)?.insert(id, to);
        Ok(id)
    }

    fn forget(&self, id: u32) {
        if let Some(routes) = &mut *lock(&self.routes) {
            routes.remove(&id);
        }
    }

    /// Has the helper scan an NTFS drive. Works like `Mft::scan_into`.
    pub fn scan(&self, drive: char, sink: Sink<'_>) -> io::Result<Done> {
        let drive = letter(drive)?;
        let unpackers = std::thread::available_parallelism().map_or(4, usize::from).clamp(2, 8);
        let (full, messages) = bounded::<Vec<u8>>(unpackers * 2);
        let id = self.expect(full)?;
        let stop = AtomicBool::new(false);
        let end = OnceLock::new();
        let finish = |result: io::Result<Done>| {
            let _ = end.set(result);
            // With this the threads end, after what has arrived already.
            self.forget(id);
        };
        if let Err(e) = self.send(Command::Scan { id, drive }) {
            finish(Err(e));
        }
        std::thread::scope(|s| {
            for _ in 0..unpackers {
                let (messages, stop, finish) = (messages.clone(), &stop, &finish);
                s.spawn(move || {
                    for message in messages {
                        match Reply::decode(&message) {
                            Some(Reply::Piece(piece)) => {
                                if !stop.load(Relaxed)
                                    && sink(piece).is_break()
                                    && !stop.swap(true, Relaxed)
                                    && let Err(e) = self.send(Command::Stop { id })
                                {
                                    finish(Err(e));
                                }
                            }
                            Some(Reply::Done(done)) => finish(Ok(done)),
                            Some(Reply::Failed(e)) => finish(Err(e)),
                            Some(Reply::Changes(_)) | None => {
                                finish(Err(malformed()));
                                let _ = self.send(Command::Stop { id });
                            }
                        }
                        let _ = self.done_with.send(message);
                    }
                });
            }
            drop(messages);
        });
        let result = end.into_inner().unwrap_or_else(|| Err(gone()));
        // The helper may have been done before it heard of it.
        if stop.into_inner() && result.is_ok() { Err(io::ErrorKind::Interrupted.into()) } else { result }
    }

    /// Has the helper tell what changes on a drive.
    pub fn follow(self: &Arc<Self>, drive: char, from: Position) -> io::Result<Following> {
        let drive = letter(drive)?;
        let (to, replies) = unbounded();
        let following = Following { id: self.expect(to)?, session: self.clone(), replies };
        self.send(Command::Follow { id: following.id, drive, from })?;
        Ok(following)
    }
}

/// Tells what changes on a drive until it is dropped.
pub struct Following {
    session: Arc<Session>,
    id: u32,
    replies: Receiver<Vec<u8>>,
}

impl Following {
    /// Waits for the next changes. The first ones come at once, even if there are none.
    pub fn next(&self) -> io::Result<Changes> {
        self.session.send(Command::Next { id: self.id })?;
        let message = self.replies.recv().map_err(|_| gone())?;
        match Reply::decode(&message) {
            Some(Reply::Changes(changes)) => Ok(changes),
            Some(Reply::Failed(e)) => Err(e),
            _ => Err(malformed()),
        }
    }

    /// Ends it, also for a thread that waits in `next`, which then fails.
    pub fn stop(&self) {
        self.session.forget(self.id);
        let _ = self.session.send(Command::Stop { id: self.id });
    }
}

impl Drop for Following {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::News;
    use fx_ntfs::{Batch, FileEntry};
    use fx_volume::Piece;
    use fx_volume::journal::Problem;
    use std::ops::ControlFlow;
    use std::time::{Duration, Instant};

    /// Drive `C` has a journal, whose entries are the numbers of the files that change.
    struct Made;

    impl Drives for Made {
        fn scan(&self, drive: char, sink: Sink<'_>) -> io::Result<Done> {
            for order in 0..200 {
                let mut batch = Batch::default();
                for record in 0..500 {
                    let record = order * 500 + record;
                    batch.files.push(FileEntry { record, size: u64::from(drive), ..FileEntry::default() });
                }
                if sink(Piece { order, of: 200, batch }).is_break() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
            }
            Ok(Done { position: Some(Position { journal: 7, next: 100 }), ..Done::default() })
        }

        fn follow(&self, drive: char, from: Position) -> io::Result<News> {
            if drive != 'C' {
                return Err(Problem::NoJournal.into());
            }
            if from.journal != 7 {
                return Err(Problem::TooOld.into());
            }
            // 103 numbers in tens, and after that one from time to time.
            let mut next = from.next;
            Ok(Box::new(move || {
                let until = if next < 200 { next + 10 } else { next + 1 };
                let records: Vec<u32> = (next as u32..until as u32).collect();
                next = until;
                let up_to_date = next >= 200;
                let position = Position { journal: 7, next };
                Ok(Changes { records, now: Batch::default(), position, up_to_date })
            }))
        }
    }

    fn session() -> Arc<Session> {
        Arc::new(Session::local(Made).unwrap())
    }

    fn count(session: &Session, drive: char) -> io::Result<(Done, u64)> {
        let sum = std::sync::atomic::AtomicU64::new(0);
        let done = session.scan(drive, &|piece| {
            let size: u64 = piece.batch.files.iter().map(|f| f.size).sum();
            sum.fetch_add(size, Relaxed);
            ControlFlow::Continue(())
        })?;
        Ok((done, sum.into_inner()))
    }

    #[test]
    fn scans_and_changes_arrive_side_by_side() {
        let session = session();
        std::thread::scope(|s| {
            for drive in ['C', 'D'] {
                let session = &session;
                s.spawn(move || {
                    for _ in 0..5 {
                        let (done, sum) = count(session, drive).unwrap();
                        assert_eq!((done.position.unwrap().next, sum), (100, 100_000 * u64::from(drive)));
                    }
                });
            }
            let following = session.follow('c', Position { journal: 7, next: 100 }).unwrap();
            let mut all = Vec::new();
            loop {
                let changes = following.next().unwrap();
                all.extend(changes.records);
                assert_eq!(changes.position.next, u64::from(all.last().unwrap() + 1));
                if all.len() > 102 {
                    break;
                }
            }
            assert!(all.iter().copied().eq(100..100 + all.len() as u32));
        });
    }

    #[test]
    fn says_why_a_drive_cannot_be_followed() {
        let session = session();
        let problem = |drive, journal| {
            let following = session.follow(drive, Position { journal, next: 0 }).unwrap();
            Problem::of(&following.next().unwrap_err())
        };
        assert_eq!(problem('D', 7), Some(Problem::NoJournal));
        assert_eq!(problem('C', 8), Some(Problem::TooOld));
    }

    #[test]
    fn stopping_wakes_who_waits() {
        let session = session();
        let following = Arc::new(session.follow('C', Position { journal: 7, next: 200 }).unwrap());
        assert_eq!(following.next().unwrap().records, [200]);
        let waiting = following.clone();
        let thread = std::thread::spawn(move || while waiting.next().is_ok() {});
        std::thread::sleep(Duration::from_millis(20));
        let start = Instant::now();
        following.stop();
        thread.join().unwrap();
        assert!(start.elapsed() < Duration::from_millis(200));
        // The helper goes on working.
        assert!(count(&session, 'C').is_ok());
        let stopped = session.scan('C', &|_| ControlFlow::Break(()));
        assert_eq!(stopped.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(count(&session, 'C').is_ok());
    }

    #[test]
    fn a_helper_that_ends_leaves_nobody_waiting() {
        let ((commands, to), (from, mut replies)) = (io::pipe().unwrap(), io::pipe().unwrap());
        let session = Arc::new(Session::new(to, from));
        let following = session.follow('C', Position::default()).unwrap();
        std::thread::scope(|s| {
            let scan = s.spawn(|| session.scan('C', &|_| ControlFlow::Continue(())));
            let next = s.spawn(|| following.next());
            std::thread::sleep(Duration::from_millis(20));
            // Ends in the middle of a message.
            replies.write_all(&[9, 0, 0, 0, 1]).unwrap();
            drop((commands, replies));
            assert_eq!(scan.join().unwrap().unwrap_err().kind(), io::ErrorKind::BrokenPipe);
            assert_eq!(next.join().unwrap().unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        });
        assert!(session.follow('C', Position::default()).is_err());
    }
}
