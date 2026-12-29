//! The app's side.

use crate::message::{Command, Done, Reply, malformed, read_message};
use fx_volume::Sink;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

/// A helper that is ready for work. It ends when this is dropped.
pub struct Session(Mutex<Pipes>);

struct Pipes {
    commands: Box<dyn Write + Send>,
    replies: Box<dyn Read + Send>,
    last_id: u32,
}

impl Session {
    pub fn new(commands: impl Write + Send + 'static, replies: impl Read + Send + 'static) -> Self {
        Self(Mutex::new(Pipes { commands: Box::new(commands), replies: Box::new(replies), last_id: 0 }))
    }

    /// A helper within this process, with this process' rights. For tests and measurements.
    pub fn local(
        scan: impl Fn(char, Sink<'_>) -> io::Result<Done> + Send + Sync + 'static,
    ) -> io::Result<Self> {
        #[cfg(windows)]
        let ((theirs, commands), (replies, ours)) = crate::win::local_pipes()?;
        #[cfg(not(windows))]
        let ((theirs, commands), (replies, ours)) = (io::pipe()?, io::pipe()?);
        std::thread::spawn(move || crate::serve(theirs, ours, scan));
        Ok(Self::new(commands, replies))
    }

    /// Has the helper scan an NTFS drive. Works like `Mft::scan_into`. Waits if
    /// another scan is running.
    pub fn scan(&self, drive: char, sink: Sink<'_>) -> io::Result<Done> {
        let drive = u8::try_from(drive.to_ascii_uppercase()).ok().filter(u8::is_ascii_uppercase);
        let drive = drive.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a drive letter"))?;
        let mut pipes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Pipes { commands, replies, last_id } = &mut *pipes;
        *last_id = last_id.wrapping_add(1);
        let id = *last_id;
        Command::Scan { id, drive }.write(commands)?;

        // This thread only empties the pipe, so that the helper does not have to wait.
        let unpackers = std::thread::available_parallelism().map_or(4, usize::from).clamp(2, 8);
        let (full_tx, full_rx) = crossbeam_channel::bounded::<Vec<u8>>(unpackers * 2);
        let (free_tx, free_rx) = crossbeam_channel::unbounded();
        let stop = AtomicBool::new(false);
        let broken = AtomicBool::new(false);
        let result = std::thread::scope(|s| {
            for _ in 0..unpackers {
                let (full, free, stop, broken) = (full_rx.clone(), free_tx.clone(), &stop, &broken);
                s.spawn(move || {
                    for message in full {
                        if !stop.load(Relaxed) {
                            match Reply::decode(&message) {
                                Some(Reply::Piece(piece)) => {
                                    if sink(piece).is_break() {
                                        stop.store(true, Relaxed);
                                    }
                                }
                                _ => {
                                    broken.store(true, Relaxed);
                                    stop.store(true, Relaxed);
                                }
                            }
                        }
                        let _ = free.send(message);
                    }
                });
            }
            let mut told = false;
            // Owned by this closure, so that the threads end with it.
            let full = full_tx;
            loop {
                let mut message = free_rx.try_recv().unwrap_or_default();
                let head = read_message(replies, &mut message)?;
                if head.id != id {
                    // Left over from a scan that ended in the middle.
                    continue;
                }
                if head.is_piece {
                    let _ = full.send(message);
                    if stop.load(Relaxed) && !told {
                        told = true;
                        Command::Stop.write(commands)?;
                    }
                    continue;
                }
                return match Reply::decode(&message) {
                    Some(Reply::Done(done)) => Ok(done),
                    Some(Reply::Failed(e)) => Err(e),
                    _ => Err(malformed()),
                };
            }
        });
        if broken.into_inner() {
            return Err(malformed());
        }
        // The helper may have been done before it heard of it.
        if stop.into_inner() && result.is_ok() { Err(io::ErrorKind::Interrupted.into()) } else { result }
    }
}
