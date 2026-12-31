//! Things that are worked out in the background.

use crate::disk::News;
use crate::pace::Pace;
use eframe::egui;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// How often it is worked out again while the drive is in use.
const EVERY: Duration = Duration::from_secs(2);

/// Something worked out in the background. Until it is ready the last one stays.
pub struct Later<K, T> {
    key: Option<K>,
    pub value: Option<T>,
    job: Option<(Receiver<T>, Instant)>,
    /// The drive has changed since.
    outdated: bool,
    pace: Pace,
}

impl<K, T> Default for Later<K, T> {
    fn default() -> Self {
        Self { key: None, value: None, job: None, outdated: false, pace: Pace::default() }
    }
}

impl<K: Copy + PartialEq, T: Send + 'static> Later<K, T> {
    /// `key` tells when to work it out again.
    pub fn get(
        &mut self,
        ctx: &egui::Context,
        key: K,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<&T> {
        let again = self.outdated && self.job.is_none() && self.pace.is_due(ctx);
        if self.key != Some(key) || again {
            self.key = Some(key);
            self.outdated = false;
            let (send, receive) = channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = send.send(work());
                ctx.request_repaint();
            });
            self.job = Some((receive, Instant::now()));
        }
        self.receive();
        self.value.as_ref()
    }

    fn receive(&mut self) {
        if let Some((value, started)) = self.job.as_ref().and_then(|(j, s)| Some((j.try_recv().ok()?, *s))) {
            self.value = Some(value);
            self.job = None;
            self.pace.done(started, EVERY);
        }
    }

    /// Whether what is there is for this key.
    pub fn is_for(&self, key: K) -> bool {
        self.key == Some(key) && self.job.is_none() && self.value.is_some()
    }

    /// The drive has changed. `folder` tells which one a key is about.
    pub fn update(&mut self, news: &News, folder: impl Fn(&K) -> u32) {
        // Whatever is ready by now is from before.
        self.receive();
        self.outdated |= self.key.as_ref().is_some_and(|key| news.is_about(folder(key)));
    }
}
