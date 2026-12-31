//! The search box, its menu of common filters, and filtering in the background.

use crate::date::date_text;
use crate::disk::Disk;
use crate::keys;
use crate::kinds;
use crate::query::{self, Query, word_for};
use crate::theme;
use eframe::egui::text::CCursorRange;
use eframe::egui::text_edit::TextEditState;
use eframe::egui::{self, Key, Modifiers, PopupCloseBehavior, RichText, Ui, containers::menu, vec2};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, channel};

const DAY: u64 = 864_000_000_000;
const SIZES: [(&str, &str); 3] = [("Over 100 MB", ">100MB"), ("Over 1 GB", ">1GB"), ("Over 10 GB", ">10GB")];

#[derive(Default)]
pub struct Search {
    text: String,
    /// What is wrong with the text. Meanwhile the last filter stays.
    problem: Option<String>,
    job: Option<Job>,
    /// What is searched for now.
    query: Option<Arc<Query>>,
}

struct Job {
    result: Receiver<Disk>,
    stop: Arc<AtomicBool>,
    /// The same search as before, in a drive that has changed.
    again: bool,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

impl Search {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// For another scan of the same drive. Waits for the result, so that the
    /// panes do not show everything for a moment.
    pub fn take_over(&mut self, text: &str, whole: &Disk) -> Option<Disk> {
        text.clone_into(&mut self.text);
        self.query = Query::parse(text).ok().filter(|q| !q.is_empty()).map(Arc::new);
        whole.filter(self.query.as_ref()?, &AtomicBool::new(false))
    }

    /// Changes what is searched for. Gives the answer if there is nothing to look for.
    pub fn set(&mut self, text: String, whole: &Arc<Disk>, ctx: &egui::Context) -> Option<Arc<Disk>> {
        self.text = text;
        let query = match Query::parse(&self.text) {
            Ok(query) => query,
            Err(problem) => {
                self.problem = Some(problem);
                return None;
            }
        };
        self.problem = None;
        self.job = None;
        self.query = (!query.is_empty()).then(|| Arc::new(query));
        if self.query.is_none() {
            return Some(whole.clone());
        }
        self.start(whole, ctx, false);
        None
    }

    /// Searches for the same once more, unless it does so already.
    pub fn again(&mut self, whole: &Arc<Disk>, ctx: &egui::Context) {
        if self.job.is_none() {
            self.start(whole, ctx, true);
        }
    }

    fn start(&mut self, whole: &Arc<Disk>, ctx: &egui::Context, again: bool) {
        let Some(query) = self.query.clone() else { return };
        let (send, result) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (whole, ctx, stopped) = (whole.clone(), ctx.clone(), stop.clone());
        std::thread::spawn(move || {
            if let Some(part) = whole.filter(&query, &stopped) {
                let _ = send.send(part);
                ctx.request_repaint();
            }
        });
        self.job = Some(Job { result, stop, again });
    }

    /// The matches, once they are found, and whether that is the same search as before.
    pub fn found(&mut self) -> Option<(Disk, bool)> {
        let job = self.job.as_ref()?;
        let found = (job.result.try_recv().ok()?, job.again);
        self.job = None;
        Some(found)
    }

    /// Gives the text if it changed.
    pub fn ui(&self, ui: &mut Ui, width: f32) -> Option<String> {
        let mut text = self.text.clone();
        let palette = theme::palette(ui.visuals().dark_mode);
        let id = egui::Id::unique("search");
        let edit = egui::TextEdit::singleline(&mut text)
            .id(id)
            .hint_text("Search names, or ext: type: size: modified: path:")
            .margin(vec2(10.0, 5.0))
            .desired_width(width - 20.0);
        // Before the box is added, as it may have to take text from this same frame.
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            let mut state = TextEditState::load(ui.ctx(), id).unwrap_or_default();
            state.cursor.set_char_range(Some(CCursorRange::select_all_str(&self.text)));
            state.store(ui.ctx(), id);
            ui.memory_mut(|m| m.request_focus(id));
        }
        let response = ui.add(edit);
        // The text inside is only a hint, and gone as soon as there is another.
        keys::describe(&response, |n| n.set_label("Search"));
        // The box gives up the keyboard by itself on Escape, which also clears it.
        if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
            text.clear();
        }
        if response.lost_focus() {
            // Nor does this open what is selected.
            ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        }
        if let Some(problem) = &self.problem {
            let below = response.rect.left_bottom() + vec2(0.0, 4.0);
            egui::Area::new(egui::Id::unique("search problem"))
                .order(egui::Order::Foreground)
                .fixed_pos(below)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_max_width(width);
                        let problem = RichText::new(problem).font(theme::regular(13.0)).color(palette.text);
                        keys::announce(&ui.label(problem));
                    });
                });
        }
        (text != self.text).then_some(text)
    }

    /// Common filters to click. Gives the text if it changed.
    pub fn menu(&self, ui: &mut Ui) -> Option<String> {
        let config = menu::MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside);
        let (_, inner) = menu::MenuButton::new("Filter").config(config).ui(ui, |ui| self.filters(ui));
        inner.and_then(|i| i.inner)
    }

    fn filters(&self, ui: &mut Ui) -> Option<String> {
        ui.set_min_width(220.0);
        let mut change = None;
        let title = |ui: &mut Ui, text: &str| {
            ui.add_space(4.0);
            ui.label(RichText::new(text).font(theme::strong(13.0)));
        };
        let mut single = |ui: &mut Ui, key: &str, value: &str, label: &str| {
            let on = query::value_of(&self.text, key) == Some(value);
            if ui.selectable_label(on, label).clicked() {
                change = Some(query::with(&self.text, key, (!on).then_some(value)));
            }
        };
        title(ui, "Size on disk");
        for (label, value) in SIZES {
            single(ui, "size", value, label);
        }
        title(ui, "Last changed");
        let back = |days: u64| date_text(fx_volume::now() - days * DAY).unwrap_or_default();
        for (label, value) in [
            ("In the past month", format!(">{}", back(30))),
            ("More than a year ago", format!("<{}", back(365))),
            ("More than 5 years ago", format!("<{}", back(1826))),
        ] {
            single(ui, "modified", &value, label);
        }
        title(ui, "Type");
        let types = query::value_of(&self.text, "type").unwrap_or("").to_owned();
        for kind in kinds::ALL {
            let word = word_for(kind);
            let mut on = types.split(',').any(|t| t == word);
            if ui.checkbox(&mut on, kind.label()).changed() {
                let others = types.split(',').filter(|t| !t.is_empty() && *t != word);
                let all: Vec<&str> = others.chain(on.then_some(word)).collect();
                let value = all.join(",");
                change = Some(query::with(&self.text, "type", (!all.is_empty()).then_some(value.as_str())));
            }
        }
        change
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Types into the box, with everything arriving in the same frame.
    fn type_at_once(before: &str, text: &str) -> Option<String> {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let search = Search { text: before.to_owned(), ..Search::default() };
        let mut result = None;
        let find = egui::Event::Key {
            key: Key::F,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        };
        let letters = text.chars().map(|c| egui::Event::Text(c.to_string()));
        for events in [Vec::new(), std::iter::once(find).chain(letters).collect()] {
            let input = egui::RawInput { events, ..Default::default() };
            ctx.run_ui(input, |ui| result = search.ui(ui, 300.0)).textures_delta.clear();
        }
        result
    }

    #[test]
    fn nothing_typed_after_ctrl_f_is_lost() {
        assert_eq!(type_at_once("", "git size:>1MB").as_deref(), Some("git size:>1MB"));
    }

    #[test]
    fn ctrl_f_replaces_the_last_search() {
        assert_eq!(type_at_once("ext:mp4", "holiday").as_deref(), Some("holiday"));
    }
}
