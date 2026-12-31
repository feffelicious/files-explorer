//! What to scan, and the wait for it.

use crate::disk::{count_text, size_text};
use crate::follow::State;
use crate::keys;
use crate::kinds::{ALL, COUNT, Kind};
use crate::scan::{Job, Step, Target};
use crate::stored::{About, Store};
use crate::theme::{self, Palette};
use crate::treemap::{clipped, text_at};
use crate::window::Window;
use crate::words::{DRIVES, here};
use eframe::egui::{self, Align2, Color32, Rect, RichText, Role, Sense, Ui, WidgetInfo, pos2, vec2};
use fx_volume::drives::{Kind as DriveKind, Volume};
use std::collections::HashSet;
#[cfg(target_os = "macos")]
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const WIDTH: f32 = 720.0;
const ROW: f32 = 84.0;
/// How often to look for drives that were plugged in or removed.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

#[cfg(target_os = "macos")]
use crate::mac::volumes::{Id, made_up, real};
/// Tells drives apart.
#[cfg(not(target_os = "macos"))]
type Id = char;

struct Known {
    letter: Id,
    kind: DriveKind,
    /// Nothing inside means that there is no disk in it, or that it does not answer.
    volume: Option<Option<Volume>>,
    /// What was found the last time.
    about: Option<About>,
}

type News = (Id, Option<Volume>, Option<About>);

pub struct Drives {
    made_up: Option<u32>,
    known: Vec<Known>,
    /// Slow drives must not be asked again and again.
    waiting: HashSet<Id>,
    send: Sender<News>,
    receive: Receiver<News>,
    looked: Option<Instant>,
}

/// Whether there is a dialog to choose a folder.
const CAN_CHOOSE: bool = cfg!(any(windows, target_os = "macos"));

pub enum Choice {
    Open(Target),
    PickFolder,
}

impl Drives {
    /// `made_up` shows drives that do not exist, with so many files on the first.
    pub fn new(made_up: Option<u32>) -> Self {
        let (send, receive) = channel();
        Self { made_up, known: Vec::new(), waiting: HashSet::new(), send, receive, looked: None }
    }

    /// Asks all drives how full they are when they are next shown.
    pub fn refresh(&mut self) {
        self.looked = None;
    }

    fn update(&mut self, ctx: &egui::Context) {
        for (letter, volume, about) in self.receive.try_iter() {
            self.waiting.remove(&letter);
            if let Some(known) = self.known.iter_mut().find(|k| k.letter == letter) {
                (known.volume, known.about) = (Some(volume), about);
            }
        }
        ctx.request_repaint_after(LOOK_AGAIN);
        let all = self.looked.is_none();
        if self.looked.is_some_and(|t| t.elapsed() < LOOK_AGAIN) {
            return;
        }
        self.looked = Some(Instant::now());
        let letters = if self.made_up.is_some() { made_up::letters() } else { real::letters() };
        self.known.retain(|k| letters.contains(&(k.letter, k.kind)));
        for (letter, kind) in letters {
            let new = !self.known.iter().any(|k| k.letter == letter);
            if new {
                self.known.push(Known { letter, kind, volume: None, about: None });
            }
            // A card reader keeps its letter when a card is put in, so ask those every time.
            let changes = matches!(kind, DriveKind::Removable | DriveKind::Optical);
            if (all || new || changes) && self.waiting.insert(letter) {
                let (send, ctx, made_up) = (self.send.clone(), ctx.clone(), self.made_up.is_some());
                std::thread::spawn(move || {
                    let volume = if made_up { made_up::volume(letter) } else { real::volume(letter) };
                    let store = Store::new().filter(|_| !made_up);
                    let about = store.zip(volume.as_ref()).and_then(|(store, volume)| store.about(volume));
                    let _ = send.send((letter, volume, about));
                    ctx.request_repaint();
                });
            }
        }
        // Network drives last, as they are rarely the reason to look for space.
        self.known.sort_by_key(|k| (k.kind == DriveKind::Network, k.letter));
    }

    #[cfg(not(target_os = "macos"))]
    fn target(&self, known: &Known) -> Target {
        let letter = known.letter;
        match self.made_up {
            Some(files) if letter == 'C' => Target::MadeUp(files),
            Some(_) => Target::MadeUp(60_000 + u32::from(letter)),
            None => Target::Drive(letter),
        }
    }

    #[cfg(target_os = "macos")]
    fn target(&self, known: &Known) -> Target {
        match self.made_up {
            Some(files) if known.letter == Path::new(made_up::FIRST) => Target::MadeUp(files),
            Some(_) => Target::MadeUp(60_000 + known.letter.as_os_str().len() as u32),
            None => {
                let name = known.volume.iter().flatten().map(|v| v.label.clone()).next();
                Target::Volume { at: known.letter.to_owned(), name: name.unwrap_or_default() }
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, windows: &[Window], job: Option<&Job>) -> Option<Choice> {
        self.update(ui.ctx());
        let palette = theme::palette(ui.visuals().dark_mode);
        let mut choice = None;
        page(ui, |ui| {
            ui.label(RichText::new("Where do you want to look for space?").font(theme::strong(20.0)));
            ui.add_space(14.0);
            let sizes = self.known.iter().filter_map(|k| Some(k.volume.as_ref()?.as_ref()?.capacity));
            let largest = sizes.max().unwrap_or(1);
            for known in &self.known {
                let target = self.target(known);
                let window = windows.iter().find(|w| w.target == target);
                let job = job.filter(|j| j.target == target);
                if drive_row(ui, known, largest, window, job, palette).clicked() {
                    choice = Some(Choice::Open(target));
                }
            }
            let mut folders = windows.iter().filter(|w| matches!(w.target, Target::Folder(_))).peekable();
            if folders.peek().is_some() {
                ui.add_space(16.0);
                ui.label(RichText::new("Folders you looked at").font(theme::strong(14.0)));
                ui.add_space(4.0);
                for window in folders {
                    let job = job.filter(|j| j.target == window.target);
                    if folder_row(ui, window, job, palette).clicked() {
                        choice = Some(Choice::Open(window.target.clone()));
                    }
                }
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if CAN_CHOOSE && ui.button("Choose a folder").clicked() {
                    choice = Some(Choice::PickFolder);
                }
                let hint = if CAN_CHOOSE { "or drop one here" } else { "Drop a folder here to look at it" };
                ui.label(RichText::new(hint).color(palette.quiet));
            });
        });
        choice
    }
}

/// A column in the middle of the window, starting at the upper third.
pub fn page(ui: &mut Ui, contents: impl FnOnce(&mut Ui)) {
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        let width = WIDTH.min(ui.available_width() - 48.0);
        let left = ((ui.available_width() - width) / 2.0).max(24.0);
        ui.add_space((ui.available_height() * 0.12).max(16.0));
        ui.horizontal(|ui| {
            ui.add_space(left);
            ui.vertical(|ui| {
                ui.set_width(width);
                contents(ui);
            });
        });
        ui.add_space(24.0);
    });
}

/// A wide clickable row, with its background.
fn row(ui: &mut Ui, height: f32, enabled: bool, label: &str, palette: &Palette) -> (Rect, egui::Response) {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (inner, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    // The background sticks out, so that the text lines up with everything else.
    let rect = inner.expand2(vec2(12.0, 0.0));
    let response = ui.interact(rect, ui.scope_id().with(label), sense);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    keys::follow(&response);
    theme::plate(ui.painter(), rect, 6, false, enabled && response.hovered(), palette);

    (inner, response)
}

fn drive_row(
    ui: &mut Ui,
    known: &Known,
    largest: u64,
    window: Option<&Window>,
    job: Option<&Job>,
    palette: &Palette,
) -> egui::Response {
    let volume = known.volume.as_ref().and_then(Option::as_ref);
    let name = match (volume.map(|v| v.label.as_str()), known.kind) {
        (Some(label), _) if !label.is_empty() => label,
        (_, DriveKind::Fixed) => here!("Local disk", "Startup disk"),
        (_, DriveKind::Removable) => here!("Removable drive", "External disk"),
        (_, DriveKind::Network) => here!("Network drive", "Network disk"),
        (_, DriveKind::Optical) => "Disc drive",
        (_, DriveKind::Memory) => "RAM disk",
    };
    #[cfg(not(target_os = "macos"))]
    let label = format!("{name} ({}:)", known.letter);
    // Two disks can have the same name.
    #[cfg(target_os = "macos")]
    let label = format!("{name}, {}", known.letter.display());
    let (rect, response) = row(ui, ROW, volume.is_some(), &label, palette);
    let painter = ui.painter();
    let left = rect.left() + 48.0;
    let (first, bar, second) = (rect.top() + 20.0, rect.top() + 42.0, rect.top() + 63.0);
    let ink = if volume.is_some() { palette.text } else { palette.quiet };
    let write = |x: f32, y: f32, align, text: &str, font, color| {
        text_at(painter, pos2(x, y), align, painter.layout_no_wrap(text.to_owned(), font, color), color);
    };
    #[cfg(not(target_os = "macos"))]
    write(rect.left(), first, Align2::LEFT_CENTER, &format!("{}:", known.letter), theme::strong(18.0), ink);
    #[cfg(target_os = "macos")]
    disk_mark(painter, pos2(rect.left() + 14.0, first), ink);
    let width = rect.width() * 0.55;
    text_at(
        painter,
        pos2(left, first),
        Align2::LEFT_CENTER,
        clipped(painter, name, theme::regular(14.0), ink, width),
        ink,
    );

    let small = theme::regular(12.0);
    let Some(volume) = volume else {
        let why = match (&known.volume, known.kind) {
            (None, _) => "Looking",
            (_, DriveKind::Network) => "Not connected",
            (_, DriveKind::Fixed | DriveKind::Memory) => "Not readable, it may be locked",
            _ => "Empty",
        };
        write(left, bar + 2.0, Align2::LEFT_CENTER, why, small, palette.quiet);
        keys::describe(&response, |n| n.set_description(why));
        return response;
    };
    let used = volume.capacity.saturating_sub(volume.free);
    let free = format!("{} free of {}", size_text(volume.free), size_text(volume.capacity));
    write(rect.right(), first, Align2::RIGHT_CENTER, &free, theme::regular(14.0), palette.text);

    // As long as the drive is large, compared to the others.
    let full = rect.right() - left;
    let length = (full * (volume.capacity as f64 / largest.max(1) as f64) as f32).clamp(32.0, full);
    let track = Rect::from_min_size(pos2(left, bar - 5.0), vec2(length, 10.0));
    painter.rect_filled(track, 3.0, palette.track());
    let share = (used as f64 / volume.capacity.max(1) as f64).min(1.0) as f32;
    let filled = track.with_max_x(track.left() + track.width() * share);
    let by_kind =
        window.map(|w| w.disk.by_kind(w.disk.tree.root)).or(known.about.as_ref().map(|a| a.by_kind));
    match &by_kind {
        Some(bytes) => types(painter, filled, bytes, palette),
        None => {
            painter.rect_filled(filled, 3.0, palette.bar);
        }
    }
    let state = if let Some(job) = job {
        reading(job)
    } else if let Some(w) = window {
        let when = match w.state() {
            Some(State::Live) => "Up to date".to_owned(),
            _ => format!("Scanned {}", ago(w.as_of.elapsed().unwrap_or_default())),
        };
        format!("{when}. {}", mostly(&by_kind.unwrap_or_default()))
    } else if let Some(about) = &known.about {
        let when = ago(about.as_of.elapsed().unwrap_or_default());
        format!("Last looked at {when}. {}", mostly(&about.by_kind))
    } else {
        "Not scanned yet".to_owned()
    };
    keys::describe(&response, |n| n.set_description(format!("{free}. {state}")));
    write(left, second, Align2::LEFT_CENTER, &state, small.clone(), palette.quiet);
    write(rect.right(), second, Align2::RIGHT_CENTER, &volume.file_system, small, palette.quiet);
    response
}

/// A small picture of a disk, in place of a letter.
#[cfg(target_os = "macos")]
fn disk_mark(painter: &egui::Painter, middle: egui::Pos2, ink: Color32) {
    let line = egui::Stroke::new(1.4, ink);
    let case = Rect::from_center_size(middle, vec2(24.0, 17.0));
    painter.rect_stroke(case, 3.5, line, egui::StrokeKind::Inside);
    painter.hline(case.x_range().shrink(1.0), case.bottom() - 6.5, line);
    painter.circle_filled(pos2(case.right() - 5.0, case.bottom() - 3.4), 1.2, ink);
}

/// The two types that take up most, in words. Nothing if they are less than half of it.
fn mostly(bytes: &[u64; COUNT]) -> String {
    let mut kinds: Vec<Kind> = ALL.into_iter().filter(|&k| k != Kind::Other).collect();
    kinds.sort_by_key(|&k| std::cmp::Reverse(bytes[k as usize]));
    let [first, second] = [kinds[0], kinds[1]];
    let both = bytes[first as usize].saturating_add(bytes[second as usize]);
    if both == 0 || both < bytes.iter().sum::<u64>() / 2 {
        return String::new();
    }
    format!("Mostly {}, then {}.", first.label().to_lowercase(), second.label().to_lowercase())
}

/// What the drive holds, in the colours of the treemap.
fn types(painter: &egui::Painter, bar: Rect, bytes: &[u64; COUNT], palette: &Palette) {
    let total = bytes.iter().sum::<u64>().max(1) as f64;
    painter.rect_filled(bar, 3.0, palette.kinds[ALL.len() - 1]);
    let mut kinds: Vec<_> = ALL.iter().map(|&k| (bytes[k as usize], palette.kinds[k as usize])).collect();
    kinds.pop();
    kinds.sort_unstable_by_key(|k| std::cmp::Reverse(k.0));
    let mut x = bar.left();
    for (bytes, color) in kinds {
        let next = x + bar.width() * (bytes as f64 / total) as f32;
        if next - x >= 1.5 {
            let part = Rect::from_x_y_ranges(x..=next - 1.0, bar.y_range());
            painter.rect_filled(part, if x == bar.left() { 3.0 } else { 0.0 }, color);
        }
        x = next;
    }
}

fn folder_row(ui: &mut Ui, window: &Window, job: Option<&Job>, palette: &Palette) -> egui::Response {
    let name = window.target.name();
    let (rect, response) = row(ui, 34.0, true, &name, palette);
    let painter = ui.painter();
    let y = rect.center().y;
    let text = clipped(painter, &name, theme::regular(14.0), palette.text, rect.width() - 240.0);
    text_at(painter, pos2(rect.left(), y), Align2::LEFT_CENTER, text, palette.text);
    let size = size_text(window.disk.bytes(window.disk.tree.root));
    let when = match job {
        Some(job) => reading(job),
        None => format!("{size}, scanned {}", ago(window.as_of.elapsed().unwrap_or_default())),
    };
    keys::describe(&response, |n| n.set_description(&*when));
    let when = painter.layout_no_wrap(when, theme::regular(12.0), palette.quiet);
    text_at(painter, pos2(rect.right(), y), Align2::RIGHT_CENTER, when, palette.quiet);
    response
}

pub fn ago(time: Duration) -> String {
    let minutes = time.as_secs() / 60;
    let count = |n: u64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match minutes {
        0 => "just now".to_owned(),
        1..60 => count(minutes, "minute"),
        60..1440 => count(minutes / 60, "hour"),
        _ => count(minutes / 1440, "day"),
    }
}

fn reading(job: &Job) -> String {
    format!("Reading, {} files and folders so far", count_text(job.status().files))
}

/// How far a scan is, in one line.
pub fn so_far(job: &Job) -> String {
    let s = job.status();
    match s.step {
        Step::Starting => "Starting".to_owned(),
        Step::Asking => "Windows is asking for administrator rights".to_owned(),
        Step::Reading | Step::Arranging => {
            format!("{} files and folders, {}", count_text(s.files), size_text(s.bytes))
        }
    }
}

pub fn progress_bar(ui: &mut Ui, width: f32, fraction: f32) {
    let palette = theme::palette(ui.visuals().dark_mode);
    let (rect, response) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    let percent = f64::from(fraction * 100.0).round();
    response.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::ProgressIndicator, true, "Progress");
        info.value = Some(percent);
        info
    });
    keys::describe(&response, |n| {
        n.set_min_numeric_value(0.0);
        n.set_max_numeric_value(100.0);
    });
    let track: Color32 = palette.track();
    ui.painter().rect_filled(rect, 3.0, track);
    let done = rect.with_max_x(rect.left() + rect.width() * fraction.clamp(0.0, 1.0));
    ui.painter().rect_filled(done, 3.0, palette.accent);
}

/// While there is nothing to show yet. Returns true if the user cancels.
pub fn waiting(ui: &mut Ui, job: &Job) -> bool {
    let palette = theme::palette(ui.visuals().dark_mode);
    let quiet = |text: &str| RichText::new(text).font(theme::regular(14.0)).color(palette.quiet);
    let status = job.status();
    let mut cancel = false;
    page(ui, |ui| {
        let name = job.target.name();
        if status.step == Step::Asking {
            let title = format!("May {name} be read as a whole?");
            keys::announce(&ui.label(RichText::new(title).font(theme::strong(20.0))));
            ui.add_space(8.0);
            let text = "Windows is asking for administrator rights. With them, reading the whole drive takes \
                        seconds. Without, it goes folder by folder, which takes longer and leaves out \
                        protected folders.\n\nNothing on the drive is changed either way.";
            ui.label(quiet(text));
        } else {
            keys::announce(&ui.label(RichText::new(format!("Reading {name}")).font(theme::strong(20.0))));
            ui.add_space(12.0);
            // Without a way to tell how much is left, the numbers have to do.
            if let Some(fraction) = status.fraction {
                progress_bar(ui, ui.available_width(), fraction);
                ui.add_space(6.0);
            }
            ui.horizontal(|ui| {
                ui.label(quiet(&so_far(job)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(quiet(&format!("{:.0} s", job.started.elapsed().as_secs_f32().floor())));
                });
            });
        }
        ui.add_space(12.0);
        cancel = ui.button("Cancel").clicked();
    });
    cancel
}

pub enum After {
    Back,
    Again,
}

/// A scan came to nothing.
pub fn failed(ui: &mut Ui, target: &Target, why: &str) -> Option<After> {
    let palette = theme::palette(ui.visuals().dark_mode);
    let mut after = None;
    page(ui, |ui| {
        let title = format!("{} could not be read", target.name());
        keys::announce(&ui.label(RichText::new(title).font(theme::strong(20.0))));
        ui.add_space(8.0);
        ui.label(RichText::new(why).font(theme::regular(14.0)).color(palette.quiet));
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if ui.button("Try again").clicked() {
                after = Some(After::Again);
            }
            if ui.button(format!("Back to all {}", DRIVES.to_lowercase())).clicked() {
                after = Some(After::Back);
            }
        });
    });
    after
}

#[cfg(windows)]
mod real {
    pub use fx_volume::drives::{letters, volume};
}

#[cfg(not(any(windows, target_os = "macos")))]
mod real {
    use super::{DriveKind, Volume};

    pub fn letters() -> Vec<(char, DriveKind)> {
        Vec::new()
    }

    pub fn volume(_: char) -> Option<Volume> {
        None
    }
}

/// For screenshots, and for working on the design without Windows.
#[cfg(not(target_os = "macos"))]
mod made_up {
    use super::{DriveKind, Volume};

    pub fn letters() -> Vec<(char, DriveKind)> {
        vec![
            ('C', DriveKind::Fixed),
            ('D', DriveKind::Fixed),
            ('E', DriveKind::Removable),
            ('N', DriveKind::Network),
        ]
    }

    pub fn volume(letter: char) -> Option<Volume> {
        let (label, file_system, capacity, free) = match letter {
            'C' => ("Windows", "NTFS", 931, 118),
            'D' => ("Projects and photos", "NTFS", 1863, 1204),
            'E' => ("", "exFAT", 119, 87),
            _ => return None,
        };
        let gb = |n: u64| n << 30;
        let (label, file_system) = (label.to_owned(), file_system.to_owned());
        let serial = u32::from(letter);
        Some(Volume { label, file_system, serial, capacity: gb(capacity), free: gb(free) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_naturally() {
        let ago = |seconds| ago(Duration::from_secs(seconds));
        assert_eq!(ago(59), "just now");
        assert_eq!(ago(60), "1 minute ago");
        assert_eq!(ago(59 * 60), "59 minutes ago");
        assert_eq!(ago(2 * 3600 + 5), "2 hours ago");
        assert_eq!(ago(24 * 3600), "1 day ago");
    }

    #[test]
    fn mostly_is_not_claimed_without_reason() {
        let mut bytes = [0; COUNT];
        assert_eq!(mostly(&bytes), "");
        bytes[Kind::Video as usize] = 30;
        bytes[Kind::Game as usize] = 40;
        bytes[Kind::Other as usize] = 60;
        assert_eq!(mostly(&bytes), "Mostly game data, then video.");
        bytes[Kind::Other as usize] = 90;
        assert_eq!(mostly(&bytes), "");
    }
}
