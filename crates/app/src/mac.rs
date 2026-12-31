//! What is different on a Mac, as far as it fits in one place.

pub mod made_up;
pub mod volumes;

use crate::actions::Command;
use crate::disk::{Disk, count_text, size_text};
use crate::keys;
use crate::kinds::Kind;
use crate::scan::Target;
use crate::settings::{Change, Page, Settings, choices, section, setting};
use crate::start;
use crate::theme;
use crate::window::Window;
use eframe::egui::{
    self, Event, Key, Modifiers, PointerButton, RichText, ThemePreference, Ui, ViewportCommand,
};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

/// The page to change the settings. There is less to choose than on Windows.
pub fn settings(ui: &mut Ui, page: &Page, now: Settings) -> Option<Change> {
    let mut new = now;
    let mut change = None;
    start::page(ui, |ui| {
        ui.label(RichText::new("Settings").font(theme::strong(20.0)));
        if let Some(problem) = &page.problem {
            ui.add_space(8.0);
            ui.label(problem);
        }
        section(ui, "Display");
        setting(ui, "Colours", "", |ui| {
            let all = [
                (ThemePreference::System, "As in macOS"),
                (ThemePreference::Light, "Light"),
                (ThemePreference::Dark, "Dark"),
            ];
            choices(ui, "Colours", &mut new.colours, &all);
        });
        let sizes = if now.decimal {
            "1 GB is 1,000 MB. A disk sold as 1 TB shows as 1.00 TB."
        } else {
            "1 GB is 1,024 MB. A disk sold as 1 TB shows as 931 GB, but Finder calls it 1 TB."
        };
        setting(ui, "Sizes", sizes, |ui| {
            choices(ui, "Sizes", &mut new.decimal, &[(true, "As in Finder"), (false, "Binary")]);
        });
        section(ui, "About");
        let trial = "An early trial for the Mac. Unlike the one for Windows, it does not yet open disks \
                     at once the next time, compare with earlier times, look for what could go, or update \
                     itself. It never goes online.";
        setting(ui, concat!("Version ", env!("CARGO_PKG_VERSION")), trial, |_| {});
        setting(ui, "Files Explorer", "Open source, under the MIT licence.", |ui| {
            if ui.button("Open its page on GitHub").clicked() {
                change = Some(Change::Source);
            }
        });
    });
    change.or((new != now).then_some(Change::To(new)))
}

pub fn keys_text(command: Command) -> &'static str {
    match command {
        Command::Open => "⌘O",
        Command::Reveal => "⌘E",
        Command::Copy => "⌘C",
        Command::Properties => "⌘I",
        Command::Recycle => "⌘⌫",
    }
}

/// Turns what is usual on a Mac into what the rest of the app knows from Windows.
pub fn translate(ctx: &egui::Context, input: &mut egui::RawInput) {
    let typing = ctx.text_edit_focused();
    for event in &mut input.events {
        match event {
            // A click while Control is held is one with the other button.
            Event::PointerButton { button: button @ PointerButton::Primary, modifiers, .. }
                if modifiers.ctrl =>
            {
                *button = PointerButton::Secondary;
                *modifiers = Modifiers::NONE;
            }
            Event::Key { key, modifiers, .. } if modifiers.command && !modifiers.shift && !modifiers.alt => {
                let (to, with) = match key {
                    Key::R => (Key::F5, Modifiers::NONE),
                    Key::W => {
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                        continue;
                    }
                    // In a text, the others are for the text.
                    _ if typing => continue,
                    Key::O | Key::ArrowDown => (Key::Enter, Modifiers::NONE),
                    Key::ArrowUp => (Key::Backspace, Modifiers::NONE),
                    Key::I => (Key::Enter, Modifiers::ALT),
                    Key::Backspace => (Key::Delete, Modifiers::NONE),
                    _ => continue,
                };
                (*key, *modifiers) = (to, with);
            }
            _ => {}
        }
    }
}

/// The volume at a place, if one begins there.
pub fn volume_at(path: &Path) -> Option<Target> {
    let about = fx_volume::mac::describe(path)?;
    Some(Target::Volume { at: path.to_owned(), name: about.label })
}

/// The names from the start of a volume to a folder, if it is inside.
pub fn below(volume: &Target, folder: &Path) -> Option<Vec<String>> {
    let Target::Volume { at, .. } = volume else { return None };
    let rest = folder.strip_prefix(at).ok()?;
    let name = |part| match part {
        Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
        _ => None,
    };
    rest.components().map(name).collect()
}

/// The folder with what the user has deleted, if it is part of this. Not if the
/// app may not look inside, as then nobody knows how much is in there.
pub fn trash_in(disk: &Disk) -> Option<u32> {
    let whole = PathBuf::from(disk.path(disk.tree.root));
    let home = PathBuf::from(std::env::var_os("HOME")?).join(".Trash");
    let trash = if whole.starts_with("/Volumes") { whole.join(".Trashes") } else { home };
    let found = trash.strip_prefix(&whole).ok()?.components().try_fold(disk.tree.root, |at, part| {
        let name = part.as_os_str().as_encoded_bytes();
        disk.tree.children(at).find(|&n| disk.tree.name(n) == name)
    });
    found.filter(|n| !disk.tree.unreadable.contains(n))
}

/// File types that only a Mac has. `extension` is in small letters.
pub fn kind_of(extension: &[u8]) -> Option<Kind> {
    Some(match extension {
        b"dylib" | b"so" | b"a" | b"o" | b"nib" | b"car" | b"strings" | b"metallib" | b"tbd" | b"kext"
        | b"swiftmod" | b"jar" | b"class" | b"wasm" => Kind::Program,
        b"dmg" | b"pkg" | b"xip" | b"ipa" | b"aar" | b"bz2" | b"tgz" | b"asif" | b"ipsw" => Kind::Archive,
        b"aif" | b"aiff" | b"caf" | b"heics" | b"heif" | b"cr2" | b"raf" | b"icns" => Kind::Media,
        b"pages" | b"numbers" | b"key" | b"epub" | b"swift" | b"m" | b"mm" | b"kt" | b"plist" | b"sh"
        | b"rb" | b"eml" | b"emlx" => Kind::Document,
        _ => return None,
    })
}

pub fn kind_of_place(name: &[u8], top: bool) -> Option<Kind> {
    let ends = |all: &[&[u8]]| all.iter().any(|end| name.len() > end.len() && name.ends_with(end));
    let programs: [&[u8]; 5] = [b".app", b".framework", b".bundle", b".xctoolchain", b".platform"];
    if ends(&programs) || top && [&b"System"[..], b"Applications", b"usr", b"opt", b"bin"].contains(&name) {
        return Some(Kind::Program);
    }
    let media: [&[u8]; 3] = [b".photoslibrary", b".musiclibrary", b".imovielibrary"];
    ends(&media).then_some(Kind::Media)
}

/// Shows a dialog of macOS. That has to begin here, on the first thread, but the
/// wait for the answer is on another.
fn answer(
    ctx: &egui::Context,
    dialog: impl Future<Output = Option<rfd::FileHandle>> + Send + 'static,
) -> Receiver<Option<PathBuf>> {
    let (send, receive) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = send.send(wait_for(dialog).map(|chosen| chosen.path().to_owned()));
        ctx.request_repaint();
    });
    receive
}

pub fn pick_folder(ctx: &egui::Context, frame: &eframe::Frame) -> Receiver<Option<PathBuf>> {
    let dialog = rfd::AsyncFileDialog::new().set_parent(frame).set_title("Choose a folder");
    answer(ctx, dialog.pick_folder())
}

pub fn choose_file(ctx: &egui::Context, frame: &eframe::Frame, name: String) -> Receiver<Option<PathBuf>> {
    let dialog = rfd::AsyncFileDialog::new().set_parent(frame).set_title("Save as CSV").set_file_name(name);
    answer(ctx, dialog.add_filter("CSV", &["csv"]).save_file())
}

fn wait_for<T>(work: impl Future<Output = T>) -> T {
    struct Thread(std::thread::Thread);
    impl Wake for Thread {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Thread(std::thread::current())));
    let mut work = std::pin::pin!(work);
    loop {
        if let Poll::Ready(answer) = work.as_mut().poll(&mut Context::from_waker(&waker)) {
            return answer;
        }
        std::thread::park();
    }
}

/// Whether the user has given the app Full Disk Access. macOS has no way to ask
/// for that, but this file can be opened only with it.
fn has_full_access() -> bool {
    static KNOWN: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, answer)) = known.filter(|(when, _)| when.elapsed() < Duration::from_secs(2)) {
        return answer;
    }
    // GitHub's Macs open everything, so there is a way to act as if they did not.
    let open = std::fs::File::open("/Library/Application Support/com.apple.TCC/TCC.db").is_ok();
    let answer = open && std::env::var_os("FX_NO_ACCESS").is_none();
    *known = Some((Instant::now(), answer));
    answer
}

/// Whether macOS has kept folders closed that it would open if the user agrees.
pub fn is_kept_out(w: &Window) -> bool {
    w.complete && !w.disk.tree.unreadable.is_empty() && !has_full_access()
}

/// Space in use, but not found. Nothing for a folder, where nobody can tell.
fn missing(w: &Window) -> Option<(i64, u64)> {
    let Target::Volume { at, .. } = &w.target else { return None };
    let others = fx_volume::mac::used_by_others(at);
    Some((w.unaccounted()?.saturating_sub_unsigned(others), others))
}

/// What to do about protected folders. Tells whether the user wants to.
pub fn kept_out(ui: &mut Ui, w: &Window) {
    let palette = theme::palette(ui.visuals().dark_mode);
    let count = w.disk.tree.unreadable.len() as u64;
    let folders = if count == 1 { "1 folder".into() } else { format!("{} folders", count_text(count)) };
    let less = missing(w).filter(|(bytes, _)| *bytes > 1 << 20);
    let less = less.map(|(bytes, _)| format!(", and {} is missing", size_text(bytes.unsigned_abs())));
    let text = format!("macOS kept {folders} closed{}.", less.unwrap_or_default());
    let label = ui.label(RichText::new(text).font(theme::regular(13.0)).color(palette.text));
    keys::announce(&label);
    let how = "In System Settings, under Privacy & Security, turn on Full Disk Access for Files Explorer. \
               Then close the app, open it again and scan once more. A few folders stay closed even then, as \
               only macOS itself may read them.";
    keys::label_with_hint(ui, RichText::new("Full Disk Access helps. How?").color(palette.quiet), how);
}

/// How far to trust the numbers.
pub fn accuracy(ui: &mut Ui, w: &Window, text: &impl Fn(String) -> RichText) {
    let Some((rest, others)) = missing(w) else { return };
    let amount = size_text(rest.unsigned_abs());
    if rest < 0 {
        let hint = "The files add up to more than what is in use on the disk. Copies made in Finder share \
                    their space with the original until one of them changes, but here each counts in full.";
        keys::label_with_hint(ui, text(format!("{amount} counted twice")), hint);
        return;
    }
    let mut hint = "In use on the disk, but not by any file found. It can be in folders that macOS keeps \
                    closed, in snapshots for Time Machine, or deleted a short while ago."
        .to_owned();
    if others > 0 {
        hint += &format!(
            " Another {} is in parts that macOS keeps for itself, for memory and to start.",
            size_text(others)
        );
    }
    keys::label_with_hint(ui, text(format!("{amount} not accounted for")), &hint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_a_mac_do_what_they_should() {
        let ctx = egui::Context::default();
        let press = |key, modifiers| {
            let event = Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
            let mut input = egui::RawInput { events: vec![event], ..Default::default() };
            translate(&ctx, &mut input);
            let Event::Key { key, modifiers, .. } = input.events[0] else { panic!("no key") };
            (key, modifiers)
        };
        let command = Modifiers { command: true, mac_cmd: true, ..Modifiers::NONE };
        assert_eq!(press(Key::Backspace, command), (Key::Delete, Modifiers::NONE));
        assert_eq!(press(Key::Backspace, Modifiers::NONE), (Key::Backspace, Modifiers::NONE));
        assert_eq!(press(Key::I, command), (Key::Enter, Modifiers::ALT));
        assert_eq!(press(Key::R, command), (Key::F5, Modifiers::NONE));
        assert_eq!(press(Key::E, command), (Key::E, command));
    }

    #[test]
    fn folders_are_found_in_volumes() {
        let volume = |at: &str| Target::Volume { at: at.into(), name: "Disk".into() };
        assert_eq!(below(&volume("/"), Path::new("/Users/anna")).unwrap(), ["Users", "anna"]);
        assert_eq!(below(&volume("/Volumes/Stick"), Path::new("/Users")), None);
        assert!(matches!(volume_at(Path::new("/")), Some(Target::Volume { .. })));
        assert_eq!(volume_at(Path::new("/Users")), None);
    }

    #[test]
    fn waiting_ends() {
        assert_eq!(wait_for(async { 5 }), 5);
    }
}
