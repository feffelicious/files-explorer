//! What the user has chosen, kept for the next time, and the page to change it.

use crate::disk::size_text;
use crate::keys;
use crate::start;
use crate::stored::Store;
use crate::theme;
use crate::update::Updates;
use crate::words::{SYSTEM, here};
use eframe::egui::{self, Color32, Response, RichText, Role, Sense, Stroke, StrokeKind, ThemePreference, Ui};
use eframe::egui::{WidgetInfo, pos2, vec2};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// In the same folder as what is kept about drives.
const FILE: &str = "settings.txt";
/// How wide the part with the buttons is.
const CONTROLS: f32 = 230.0;

/// Sizes are written and read in many places, and they always have to agree.
static DECIMAL: AtomicBool = AtomicBool::new(false);

/// How many bytes a KB has, how many KB a MB, and so on.
pub fn step() -> u64 {
    if DECIMAL.load(Relaxed) { 1000 } else { 1024 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub colours: ThemePreference,
    /// 1 GB is 1,000 MB, and not 1,024 as in Explorer.
    pub decimal: bool,
    /// Windows asks for administrator rights when a drive is opened.
    pub ask: bool,
    /// Asks GitHub for newer versions of the app.
    pub look: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { colours: ThemePreference::System, decimal: here!(false, true), ask: true, look: true }
    }
}

impl Settings {
    /// Whatever it cannot make sense of stays as it is by default.
    fn read(text: &str) -> Self {
        let mut all = Self::default();
        for (name, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match (name.trim(), value.trim()) {
                ("colours", "light") => all.colours = ThemePreference::Light,
                ("colours", "dark") => all.colours = ThemePreference::Dark,
                ("sizes", "decimal") => all.decimal = true,
                ("sizes", "explorer") => all.decimal = false,
                ("administrator", "never") => all.ask = false,
                ("updates", "never") => all.look = false,
                _ => {}
            }
        }
        all
    }

    fn write(self) -> String {
        let colours = match self.colours {
            ThemePreference::System => "windows",
            ThemePreference::Light => "light",
            ThemePreference::Dark => "dark",
        };
        let sizes = if self.decimal { "decimal" } else { "explorer" };
        let administrator = if self.ask { "ask" } else { "never" };
        let updates = if self.look { "look" } else { "never" };
        format!(
            "colours = {colours}\nsizes = {sizes}\nadministrator = {administrator}\nupdates = {updates}\n"
        )
    }

    pub fn load(folder: Option<&Path>) -> Self {
        let text = folder.and_then(|f| std::fs::read_to_string(f.join(FILE)).ok());
        text.map_or_else(Self::default, |text| Self::read(&text))
    }

    pub fn save(self, folder: Option<&Path>) -> io::Result<()> {
        let folder =
            folder.ok_or_else(|| io::Error::other(format!("{SYSTEM} does not say where to keep it.")))?;
        std::fs::create_dir_all(folder)?;
        std::fs::write(folder.join(FILE), self.write())
    }

    /// Makes sizes read like that everywhere.
    pub fn apply_sizes(self) {
        DECIMAL.store(self.decimal, Relaxed);
    }
}

/// What the page asks for.
pub enum Change {
    To(Settings),
    /// Whether to keep what is found on drives.
    Remember(bool),
    /// Look for a newer version of the app now.
    Look,
    /// Change to the newer version.
    Update,
    /// Show what is new in the newest version.
    WhatIsNew,
    /// Show where the source code is.
    Source,
}

/// The settings are on the screen.
pub struct Page {
    /// Whether drives are kept for the next time, and how much space that takes.
    kept: Option<(bool, u64)>,
    /// What went wrong with the last change.
    pub problem: Option<String>,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
impl Page {
    pub fn new(store: Option<&Store>, problem: Option<String>) -> Self {
        Self { kept: store.map(|s| (s.is_on(), s.bytes())), problem }
    }

    pub fn ui(&self, ui: &mut Ui, now: Settings, updates: &Updates) -> Option<Change> {
        let mut change = None;
        let mut new = now;
        start::page(ui, |ui| {
            ui.label(RichText::new("Settings").font(theme::strong(20.0)));
            if let Some(problem) = &self.problem {
                ui.add_space(8.0);
                ui.label(problem);
            }

            section(ui, "Display");
            let contrast = "Windows has a contrast theme now, which goes before these.";
            setting(ui, "Colours", if theme::has_contrast() { contrast } else { "" }, |ui| {
                let all = [
                    (ThemePreference::System, "As in Windows"),
                    (ThemePreference::Light, "Light"),
                    (ThemePreference::Dark, "Dark"),
                ];
                choices(ui, "Colours", &mut new.colours, &all);
            });
            let sizes = if now.decimal {
                "1 GB is 1,000 MB. A drive sold as 1 TB shows as 1.00 TB, but Explorer calls it 931 GB."
            } else {
                "1 GB is 1,024 MB. A drive sold as 1 TB shows as 931 GB."
            };
            setting(ui, "Sizes", sizes, |ui| {
                choices(ui, "Sizes", &mut new.decimal, &[(false, "As in Explorer"), (true, "Decimal")]);
            });

            section(ui, "Drives");
            if let Some((mut on, bytes)) = self.kept {
                let mut text = "Drives you have looked at open at once the next time, and only what has \
                                changed is read. Once a day, it is also kept how large everything was, to \
                                show what has changed since. For that, the names of all files are kept \
                                where only your Windows account can read them. "
                    .to_owned();
                text += &match (on, bytes) {
                    (false, _) => "Nothing is kept now.".to_owned(),
                    (true, 0) => "Turning this off deletes them.".to_owned(),
                    (true, _) => {
                        format!("They take up {} now. Turning this off deletes them.", size_text(bytes))
                    }
                };
                setting(ui, "Remember drives", &text, |ui| {
                    if switch(ui, &mut on, "Remember drives", &text).clicked() {
                        change = Some(Change::Remember(on));
                    }
                });
            }
            let rights = "Windows asks once each time the app runs. With administrator rights, a whole drive \
                          is read at once and changes show up by themselves. Without them, it is read \
                          folder by folder, which is slower and leaves out protected folders.";
            setting(ui, "Ask for administrator rights", rights, |ui| {
                switch(ui, &mut new.ask, "Ask for administrator rights", rights);
            });

            section(ui, "Updates");
            let look = "When the app starts, and once a day while it stays open, it asks GitHub for the \
                        newest version. GitHub sees the address of your internet connection and which \
                        version you have. The app goes online for nothing else.";
            setting(ui, "Look for newer versions", look, |ui| {
                switch(ui, &mut new.look, "Look for newer versions", look);
            });
            let mut button = |ui: &mut Ui, label: &str, enabled: bool, wanted: Change| {
                let response = ui.add_enabled(enabled, egui::Button::new(label));
                keys::follow(&response);
                if response.clicked() {
                    change = Some(wanted);
                }
            };
            let version = concat!("Version ", env!("CARGO_PKG_VERSION"));
            setting(ui, version, &updates.text(), |ui| {
                match updates.offer() {
                    Some(offer) => button(ui, &offer.text, offer.ready, Change::Update),
                    None => button(ui, "Look now", !updates.is_looking(), Change::Look),
                }
                button(ui, "What is new", true, Change::WhatIsNew);
            });

            section(ui, "About");
            setting(ui, "Files Explorer", "Open source, under the MIT licence.", |ui| {
                button(ui, "Open its page on GitHub", true, Change::Source);
            });
        });
        change.or((new != now).then_some(Change::To(new)))
    }
}

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(24.0);
    ui.label(RichText::new(title).font(theme::strong(14.0)));
    ui.add_space(6.0);
}

/// What it is on the left, and what to change it with on the right.
pub fn setting(ui: &mut Ui, title: &str, text: &str, controls: impl FnOnce(&mut Ui)) {
    let palette = theme::palette(ui.visuals().dark_mode);
    let width = ui.available_width() - CONTROLS - 32.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.vertical(|ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 3.0;
            // As high as a button, so that the two line up.
            ui.add_space(4.0);
            ui.label(RichText::new(title).font(theme::regular(14.0)));
            if !text.is_empty() {
                ui.label(RichText::new(text).font(theme::regular(13.0)).color(palette.quiet));
            }
        });
        ui.add_space(32.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            controls(ui);
        });
    });
    ui.add_space(14.0);
}

/// Buttons of which one is always on. `about` is what they are for.
pub fn choices<T: Copy + PartialEq>(ui: &mut Ui, about: &str, value: &mut T, all: &[(T, &str)]) {
    for &(this, label) in all {
        let on = *value == this;
        let font = if on { theme::strong(13.0) } else { theme::regular(13.0) };
        let button = egui::Button::selectable(on, RichText::new(label).font(font)).corner_radius(4.0);
        let response = ui.add(button);
        keys::describe(&response, |n| n.set_label(format!("{about}, {}", label.to_lowercase())));
        keys::follow(&response);
        if response.clicked() {
            *value = this;
        }
    }
}

/// Like those in the settings of Windows, with a word for those who cannot
/// tell by the colour.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn switch(ui: &mut Ui, on: &mut bool, label: &str, text: &str) -> Response {
    let palette = theme::palette(ui.visuals().dark_mode);
    let (rect, mut response) = ui.allocate_exact_size(vec2(84.0, 26.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::selected(Role::Switch, ui.is_enabled(), *on, label));
    keys::describe(&response, |n| n.set_description(text));
    keys::follow(&response);
    let track = egui::Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), vec2(40.0, 20.0));
    let painter = ui.painter();
    let (fill, line, knob) = if *on {
        (palette.accent, palette.accent, theme::ink_on(palette.accent))
    } else {
        let fill = if response.hovered() { palette.hover } else { Color32::TRANSPARENT };
        (fill, palette.quiet, palette.quiet)
    };
    painter.rect(track, 10.0, fill, Stroke::new(1.0, line), StrokeKind::Inside);
    let x = if *on { track.right() - 10.0 } else { track.left() + 10.0 };
    let radius = if response.hovered() { 7.0 } else { 6.0 };
    painter.circle_filled(pos2(x, track.center().y), radius, knob);

    let word = if *on { "On" } else { "Off" };
    let beside = pos2(track.right() + 10.0, track.center().y);
    painter.text(beside, egui::Align2::LEFT_CENTER, word, theme::regular(13.0), palette.text);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_kept() {
        let folder = std::env::temp_dir().join(format!("fx-settings-{}", std::process::id()));
        assert_eq!(Settings::load(Some(&folder)), Settings::default());
        for colours in [ThemePreference::System, ThemePreference::Light, ThemePreference::Dark] {
            for (decimal, ask, look) in [(false, false, true), (true, true, false)] {
                let settings = Settings { colours, decimal, ask, look };
                settings.save(Some(&folder)).unwrap();
                assert_eq!(Settings::load(Some(&folder)), settings);
            }
        }
        std::fs::remove_dir_all(folder).unwrap();
        assert!(Settings::default().save(None).is_err());
    }

    #[test]
    fn what_makes_no_sense_is_left_out() {
        let text =
            "\u{feff}colours = dark\nsizes=decimal\r\n\nsizes = huge\nfont = Comic Sans\nadministrator";
        let expected = Settings { decimal: true, ..Settings::default() };
        assert_eq!(Settings::read(text), expected);
    }

    #[test]
    fn a_switch_works_from_the_keyboard() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let page = Page { kept: Some((true, 5 << 20)), problem: None };
        let updates = Updates::new(None);
        let mut last = None;
        let mut press = |key| {
            let event = egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            };
            let input = egui::RawInput { events: vec![event], focused: true, ..Default::default() };
            let mut change = None;
            ctx.run_ui(input, |ui| change = page.ui(ui, Settings::default(), &updates))
                .textures_delta
                .clear();
            last = change;
            last.take()
        };
        // Three buttons for colours, two for sizes, and then the first switch.
        for _ in 0..6 {
            assert!(press(egui::Key::Tab).is_none());
        }
        assert!(matches!(press(egui::Key::Space), Some(Change::Remember(false))));
        assert!(press(egui::Key::Tab).is_none());
        let Some(Change::To(new)) = press(egui::Key::Space) else { panic!("nothing changed") };
        assert_eq!(new, Settings { ask: false, ..Settings::default() });
    }
}
