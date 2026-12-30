//! Newer versions of the app: hearing of them, and changing to them.

use eframe::egui;
use fx_update::{Release, Version};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// How long to leave the start alone.
const FIRST: Duration = Duration::from_secs(3);
/// When to look again if the app stays open.
const AGAIN: Duration = Duration::from_secs(24 * 3600);
/// The same if that did not work. GitHub answers 60 questions an hour from one
/// address, which many people can share.
const SOONER: Duration = Duration::from_secs(3600);

enum News {
    Looked(Result<Option<Release>, String>),
    /// So many percent of the installer are here.
    Fetched(u64),
    Installing,
    /// This is still the old version.
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Doing {
    Nothing,
    Looking,
    Fetching(u64),
    Installing,
}

pub struct Updates {
    /// Where to put installers, if this copy came from one and they can replace it.
    folder: Option<PathBuf>,
    newer: Option<Release>,
    doing: Doing,
    looked: Option<Instant>,
    /// What came of it.
    result: Option<Result<(), String>>,
    news: (Sender<News>, Receiver<News>),
}

/// A button that leads to a newer version.
pub struct Offer {
    pub text: String,
    pub hint: String,
    /// Not while it is at work.
    pub ready: bool,
}

impl Updates {
    /// `kept` is the folder for everything that the app keeps.
    pub fn new(kept: Option<&Path>) -> Self {
        let folder = kept.filter(|_| fx_update::is_installed()).map(|kept| kept.join("update"));
        if let Some(old) = folder.clone().filter(|f| f.exists()) {
            std::thread::spawn(move || {
                // It may still be at work if it has just opened this.
                std::thread::sleep(FIRST);
                fx_update::clear(&old);
            });
        }
        Self { folder, newer: None, doing: Doing::Nothing, looked: None, result: None, news: channel() }
    }

    /// As if there were a newer version.
    pub fn pretend(&mut self) {
        self.newer = Some(Release::made_up());
        self.folder = Some(std::env::temp_dir().join("Files Explorer"));
    }

    /// Takes note of what has happened in the background. Call once per frame.
    /// Gives what to tell the user.
    pub fn update(&mut self, ctx: &egui::Context, by_itself: bool) -> Option<String> {
        let pause = if matches!(self.result, Some(Err(_))) { SOONER } else { AGAIN };
        if by_itself && self.looked.is_none_or(|t| t.elapsed() > pause) {
            self.look_after(ctx, if self.looked.is_none() { FIRST } else { Duration::ZERO });
        }
        let mut complaint = None;
        while let Ok(news) = self.news.1.try_recv() {
            self.doing = match news {
                News::Fetched(percent) => Doing::Fetching(percent),
                News::Installing => Doing::Installing,
                News::Looked(result) => {
                    self.result = Some(result.map(|newer| self.newer = newer));
                    Doing::Nothing
                }
                News::Failed(why) => {
                    complaint = Some(why);
                    Doing::Nothing
                }
            };
        }
        complaint
    }

    pub fn look(&mut self, ctx: &egui::Context) {
        self.look_after(ctx, Duration::ZERO);
    }

    fn look_after(&mut self, ctx: &egui::Context, wait: Duration) {
        if self.doing != Doing::Nothing {
            return;
        }
        self.doing = Doing::Looking;
        self.looked = Some(Instant::now());
        let (send, ctx) = (self.news.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            let _ = send.send(News::Looked(fx_update::look().map_err(|e| e.to_string())));
            ctx.request_repaint();
        });
    }

    /// Changes to the newer version. If the user has to do that, gives the page for it.
    pub fn accept(&mut self, ctx: &egui::Context) -> Option<String> {
        let release = self.newer.clone().filter(|_| self.doing == Doing::Nothing)?;
        let version = release.version;
        let (Some(folder), Some(setup)) = (self.folder.clone(), &release.setup) else {
            return Some(version.page());
        };
        self.doing = Doing::Fetching(0);
        let (size, send, ctx) = (setup.size.max(1), self.news.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            let tell = |news| {
                let _ = send.send(news);
                ctx.request_repaint();
            };
            let mut before = 0;
            let ready = fx_update::fetch(&release, &folder, |bytes| {
                let percent = bytes * 100 / size;
                if percent != std::mem::replace(&mut before, percent) {
                    tell(News::Fetched(percent));
                }
            });
            tell(match ready {
                Err(e) => News::Failed(format!("Version {version} could not be fetched. {e}")),
                Ok(ready) => {
                    tell(News::Installing);
                    // If all goes well, the installer closes the app before it ends.
                    let why = ready.install().err().map(|e| format!(" {e}")).unwrap_or_default();
                    News::Failed(format!("Version {version} was not installed.{why}"))
                }
            });
        });
        None
    }

    pub fn is_looking(&self) -> bool {
        self.doing == Doing::Looking
    }

    pub fn offer(&self) -> Option<Offer> {
        let Release { version, setup } = self.newer.as_ref()?;
        let by_itself = self.folder.is_some() && setup.is_some();
        let text = match self.doing {
            Doing::Fetching(percent) => format!("Getting {version}, {percent}%"),
            Doing::Installing => format!("Installing {version}"),
            _ if by_itself => format!("Update to {version}"),
            _ => format!("Get version {version}"),
        };
        let hint = if by_itself {
            "Closes the app, installs the new version and opens that."
        } else {
            "Opens its page on GitHub."
        };
        let ready = matches!(self.doing, Doing::Nothing | Doing::Looking);
        Some(Offer { text, hint: hint.to_owned(), ready })
    }

    /// What is known, for the settings.
    pub fn text(&self) -> String {
        match (&self.newer, &self.result) {
            _ if self.doing == Doing::Looking => "Looking for a newer version.".to_owned(),
            (Some(Release { version, setup }), _) if self.folder.is_some() && setup.is_some() => format!(
                "Version {version} is out. Windows asks for administrator rights to install it, and the app \
                 closes and opens again."
            ),
            (Some(Release { version, .. }), _) => format!("Version {version} is out."),
            (None, Some(Ok(()))) => "This is the newest version.".to_owned(),
            (None, Some(Err(why))) => format!("Whether there is a newer version is not known. {why}"),
            (None, None) => String::new(),
        }
    }

    /// The version to read about: the newer one, or else this one.
    pub fn version(&self) -> Version {
        self.newer.as_ref().map_or_else(Version::own, |newer| newer.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_update_can_be_tried_again() {
        let ctx = egui::Context::default();
        let mut updates = Updates::new(None);
        assert!(updates.offer().is_none() && updates.accept(&ctx).is_none());
        updates.pretend();
        for _ in 0..2 {
            let offer = updates.offer().unwrap();
            assert!(offer.ready && offer.text == "Update to 9.9.9", "{}", offer.text);
            // It leads to nothing, as there is no such version.
            assert_eq!(updates.accept(&ctx), None);
            assert!(!updates.offer().unwrap().ready);
            let start = Instant::now();
            let complaint = loop {
                if let Some(complaint) = updates.update(&ctx, false) {
                    break complaint;
                }
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::yield_now();
            };
            assert!(complaint.starts_with("Version 9.9.9 could not be fetched."), "{complaint}");
        }
    }

    #[test]
    fn a_copy_that_was_not_installed_leads_to_the_page() {
        let mut updates = Updates::new(None);
        updates.pretend();
        updates.folder = None;
        assert_eq!(updates.offer().unwrap().text, "Get version 9.9.9");
        let page = updates.accept(&egui::Context::default()).unwrap();
        assert!(page.ends_with("/releases/tag/v9.9.9"), "{page}");
    }
}
