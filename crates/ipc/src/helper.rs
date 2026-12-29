//! The side with administrator rights.

use crate::message::{Command, Done, Reply};
use fx_volume::mft::{Mft, Options};
use fx_volume::{Sink, Source};
use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// Carries out commands until the other side closes the pipe. `scan` does the
/// work for the drive with the given letter, see [`scan_volume`].
pub fn serve(
    mut commands: impl Read,
    replies: impl Write + Send,
    scan: impl Fn(char, Sink<'_>) -> io::Result<Done> + Sync,
) -> io::Result<()> {
    let replies = Mutex::new(replies);
    std::thread::scope(|s| {
        let mut stop = Arc::new(AtomicBool::new(false));
        let mut running: Option<std::thread::ScopedJoinHandle<'_, ()>> = None;
        loop {
            let command = Command::read(&mut commands);
            // Every command, and the end too, puts an end to what is running.
            stop.store(true, Relaxed);
            if let Some(thread) = running.take() {
                let _ = thread.join();
            }
            match command? {
                None => return Ok(()),
                Some(Command::Stop) => {}
                Some(Command::Scan { id, drive }) => {
                    stop = Arc::new(AtomicBool::new(false));
                    let (stop, replies, scan) = (stop.clone(), &replies, &scan);
                    running = Some(s.spawn(move || {
                        let sink = |piece| {
                            if stop.load(Relaxed) || send(replies, id, &Reply::Piece(piece)).is_err() {
                                return ControlFlow::Break(());
                            }
                            ControlFlow::Continue(())
                        };
                        // The app waits for an answer, whatever happens here.
                        let result = catch_unwind(AssertUnwindSafe(|| scan(char::from(drive), &sink)))
                            .unwrap_or_else(|_| Err(io::Error::other("the helper made a mistake")));
                        let reply = result.map_or_else(Reply::Failed, Reply::Done);
                        // If this fails the app is gone, and there will be no more commands.
                        let _ = send(replies, id, &reply);
                    }));
                }
            }
        }
    })
}

/// Reads the MFT of a volume, or of an image of one.
pub fn scan_volume(source: &Source, sink: Sink<'_>) -> io::Result<Done> {
    let mft = Mft::open(source)?;
    let scan = mft.scan_into(Options::suggested(&mft), sink)?;
    Ok(Done { capacity: mft.geometry.volume_bytes(), used: mft.used_bytes().ok(), reread: scan.reread })
}

fn send(replies: &Mutex<impl Write>, id: u32, reply: &Reply) -> io::Result<()> {
    thread_local!(static MESSAGE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) });
    MESSAGE.with_borrow_mut(|message| {
        // Outside the lock, so that threads do it at the same time.
        reply.encode(id, message);
        // Another thread's panic does not make the pipe unusable.
        let mut replies = replies.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        replies.write_all(message)?;
        replies.flush()
    })
}
