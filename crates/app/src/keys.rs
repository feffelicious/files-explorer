//! Where the keyboard is, and what it does there.
//!
//! A list takes the focus as a whole, as everywhere in Windows: Tab goes to it
//! and past it, and the arrow keys go from row to row. Screen readers are told
//! which row that is. For everything else egui does most of the work.

use crate::actions::is_command;
use crate::theme;
use eframe::egui::accesskit::{self, Node};
use eframe::egui::{
    self, Align, AsIdSalt, Context, FocusDirection, Id, Key, Layout, Modifiers, Rect, Response, RichText,
    Role, Sense, Stroke, StrokeKind, Ui, UiBuilder, WidgetInfo, vec2,
};

/// The lists, in the order that F6 goes through them.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Part {
    Tree,
    Files,
    Types,
    Changes,
    Cleanup,
    Colours,
    TopFolders,
    TopFiles,
}

const PARTS: [Part; 8] = [
    Part::Tree,
    Part::Files,
    Part::Types,
    Part::Changes,
    Part::Cleanup,
    Part::Colours,
    Part::TopFolders,
    Part::TopFiles,
];

impl Part {
    pub fn id(self) -> Id {
        Id::unique(("part", self))
    }

    pub fn name(self) -> &'static str {
        match self {
            Part::Tree => "Folders and files",
            Part::Files | Part::TopFiles => "Largest files",
            Part::Types => "File types",
            Part::Changes => "What has changed",
            Part::Cleanup => "What could go",
            Part::Colours => "Colours in the map",
            Part::TopFolders => "Largest folders",
        }
    }

    /// What of a row gets a background when it is selected.
    pub fn plate(self, row: Rect) -> Rect {
        match self {
            Part::Tree | Part::Files | Part::Types | Part::Changes | Part::Cleanup => {
                row.shrink2(vec2(4.0, 1.0))
            }
            // It sticks out, so that the text lines up with everything else.
            Part::Colours | Part::TopFolders | Part::TopFiles => row.expand2(vec2(6.0, -1.0)),
        }
    }

    /// Whether its rows are files and folders that can be selected.
    fn has_files(self) -> bool {
        !matches!(self, Part::Types | Part::Colours)
    }

    /// Makes room for the rows, which come next. With `usual`, the keys are for
    /// this list as long as nothing has the focus.
    pub fn begin(self, ui: &Ui, rect: Rect, usual: bool) -> List {
        let id = self.id();
        let response = ui.interact(rect, id, Sense::focusable_noninteractive());
        let role = if self == Part::Tree { Role::Tree } else { Role::ListBox };
        response.widget_info(|| WidgetInfo::labeled(role, true, self.name()));
        if self.has_files() {
            describe(&response, Node::set_multiselectable);
        }
        let focused = response.has_focus();
        if focused {
            // Otherwise the arrow keys go to whatever is nearby.
            stay(ui.ctx());
        }
        let nowhere = ui.memory(|m| m.focused().is_none());
        List {
            part: self,
            id,
            rect,
            focused,
            arrived: response.gained_focus(),
            has_keys: is_free(ui.ctx()) && (focused || usual && nowhere),
            row: None,
        }
    }
}

/// Keeps the focus where it is, whatever arrow key was pressed.
fn stay(ctx: &Context) {
    ctx.memory_mut(|m| m.move_focus(FocusDirection::None));
}

/// One of the lists while it is drawn.
pub struct List {
    part: Part,
    id: Id,
    rect: Rect,
    focused: bool,
    /// It has the focus since this frame.
    pub arrived: bool,
    has_keys: bool,
    /// The row that the keyboard is at, if it is in view.
    row: Option<(Id, Rect)>,
}

impl List {
    /// Which of these keys were pressed for this list, and what was held with
    /// each. After a slow frame that can be several, and Shift may be up again
    /// by now. After a key for what is selected, such as Delete, the others do
    /// not count. It would be about something else otherwise.
    pub fn presses(&self, ui: &Ui, keys: &[Key]) -> Vec<(Key, Modifiers)> {
        let mut all = Vec::new();
        if !self.has_keys {
            return all;
        }
        let mut over = false;
        ui.input_mut(|i| {
            i.events.retain(|e| match e {
                egui::Event::Key { key, pressed: true, modifiers, .. }
                    if keys.contains(key) && !modifiers.alt =>
                {
                    if !over {
                        all.push((*key, *modifiers));
                    }
                    false
                }
                _ => {
                    over |= is_command(e);
                    true
                }
            });
        });
        if !all.is_empty() {
            // So that screen readers follow.
            ui.memory_mut(|m| m.request_focus(self.id));
            stay(ui.ctx());
        }
        all
    }

    /// Gives a key back that was not for the list after all.
    pub fn give_back(&self, ui: &Ui, key: Key, modifiers: Modifiers) {
        let event = egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        ui.input_mut(|i| i.events.push(event));
    }

    /// Draws the rows. `clip` is what can be seen of them, and `count` how many
    /// there are in all.
    pub fn show<T>(
        mut self,
        ui: &mut Ui,
        clip: Rect,
        count: Option<usize>,
        contents: impl FnOnce(&mut Ui, &mut Self) -> T,
    ) -> T {
        let inside = UiBuilder::new().accessibility_parent(self.id);
        let shown = ui.scope_builder(inside, |ui| contents(ui, &mut self)).inner;
        self.end(ui, clip, count);
        shown
    }

    /// Makes room for the next row. `key` tells it apart from the others, and
    /// `current` is whether the keyboard is there.
    pub fn row(&mut self, ui: &mut Ui, key: impl AsIdSalt, height: f32, current: bool) -> (Rect, Response) {
        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), height));
        // Not a stop for the Tab key.
        let response = ui.interact(rect, self.id.with(key), Sense::CLICK);
        if response.clicked() || response.secondary_clicked() {
            ui.memory_mut(|m| m.request_focus(self.id));
        }
        if current {
            self.row = Some((response.id, rect));
        }
        (rect, response)
    }

    fn end(self, ui: &Ui, clip: Rect, count: Option<usize>) {
        ui.ctx().accesskit_node_builder(self.id, |n| {
            if let Some((row, _)) = self.row {
                n.set_active_descendant(row.accesskit_id());
            }
            if let Some(count) = count {
                n.set_size_of_set(count);
            }
        });
        if self.has_keys {
            let row = self.row.map(|(_, rect)| rect.intersect(clip)).filter(Rect::is_positive);
            ui.data_mut(|d| d.insert_temp(row_id(), row));
        }
        if self.focused && in_use(ui.ctx()) {
            match self.row {
                Some((_, rect)) => outline(&ui.painter_at(clip), self.part.plate(rect)),
                None => outline(&ui.painter_at(self.rect), self.rect.shrink(2.0)),
            }
        }
    }
}

fn row_id() -> Id {
    Id::unique("row with the keyboard")
}

/// The row that the keyboard was at in the last frame, if it is in view.
pub fn row(ctx: &Context) -> Option<Rect> {
    ctx.data(|d| d.get_temp::<Option<Rect>>(row_id())).flatten()
}

/// Two lines, as in Windows. The thin one keeps the other apart from what is inside,
/// which may have the same colour.
fn outline(painter: &egui::Painter, rect: Rect) {
    let palette = theme::palette(painter.ctx().global_style().visuals.dark_mode);
    painter.rect_stroke(rect.shrink(2.0), 3.0, Stroke::new(1.0, palette.window), StrokeKind::Inside);
    painter.rect_stroke(rect, 4.0, Stroke::new(2.0, palette.focus()), StrokeKind::Inside);
}

/// Something is open in front of everything: a menu or a dialog.
fn is_covered(ctx: &Context) -> bool {
    egui::Popup::is_any_open(ctx) || ctx.memory(|m| m.top_modal_layer().is_some())
}

/// Whether keys are for the panes, and not for a text, a menu or a dialog.
pub fn is_free(ctx: &Context) -> bool {
    !ctx.text_edit_focused() && !is_covered(ctx)
}

/// Whether Enter and the menu key are for what is selected. Anything else that
/// has the focus takes them for itself.
pub fn for_selection(ctx: &Context) -> bool {
    let with_files = |id| PARTS.iter().any(|p| p.id() == id && p.has_files());
    is_free(ctx) && ctx.memory(|m| m.focused().is_none_or(with_files))
}

/// Whether the keyboard was used last to get around, and not the mouse. Only
/// then does it help to see where it is.
fn in_use(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp(Id::unique("keyboard in use"))).unwrap_or(false)
}

/// To call once per frame, before anything is drawn.
pub fn begin(ctx: &Context) {
    use Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, End, F6, Home, PageDown, PageUp, Tab};
    let around = [Tab, F6, ArrowDown, ArrowUp, ArrowLeft, ArrowRight, Home, End, PageUp, PageDown];
    let used = ctx.input(|i| {
        i.events.iter().rev().find_map(|e| match e {
            egui::Event::Key { key, pressed: true, .. } if around.contains(key) => Some(true),
            egui::Event::PointerButton { pressed: true, .. } => Some(false),
            _ => None,
        })
    });
    if let Some(used) = used {
        ctx.data_mut(|d| d.insert_temp(Id::unique("keyboard in use"), used));
    }
}

/// Where the keyboard was, for when a menu or a dialog closes.
#[derive(Clone, Copy, Default)]
struct Before {
    focused: Option<Id>,
    covered: bool,
}

/// To call once per frame, after everything is drawn. Goes to the next list
/// with F6, goes back after a menu or a dialog, and shows where the keyboard is
/// if that is not in a list.
pub fn end(ctx: &Context) {
    let memory = Id::unique("keyboard before");
    let before = ctx.data(|d| d.get_temp::<Before>(memory)).unwrap_or_default();
    let mut focused = ctx.memory(|m| m.focused());
    let covered = is_covered(ctx);
    if !covered {
        let next = next_list(ctx, focused);
        let back = before
            .focused
            .filter(|&id| before.covered && focused.is_none() && ctx.read_response(id).is_some());
        if let Some(id) = next.or(back) {
            ctx.memory_mut(|m| m.request_focus(id));
            ctx.request_repaint();
            focused = Some(id);
        }
    }
    let now = Before { focused: if covered { before.focused } else { focused }, covered };
    ctx.data_mut(|d| d.insert_temp(memory, now));

    let in_list = PARTS.iter().any(|p| Some(p.id()) == focused);
    if in_list || !in_use(ctx) || ctx.text_edit_focused() {
        return;
    }
    if let Some(at) = focused.and_then(|id| ctx.read_response(id)) {
        let rect = at.rect.expand(2.0).intersect(at.interact_rect.expand(2.0));
        let rect = rect.intersect(ctx.content_rect());
        if rect.is_positive() {
            outline(&ctx.layer_painter(at.layer_id), rect);
        }
    }
}

/// The list that F6 leads to, or Shift and F6.
fn next_list(ctx: &Context, focused: Option<Id>) -> Option<Id> {
    let count = PARTS.len();
    let at = PARTS.iter().position(|p| Some(p.id()) == focused);
    let back = ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::F6));
    let step = if back {
        count - 1
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F6)) {
        1
    } else {
        return None;
    };
    let from = at.unwrap_or(if back { 0 } else { count - 1 });
    let ways = (1..=count).map(|n| PARTS[(from + n * step) % count].id());
    ways.into_iter().find(|&id| ctx.read_response(id).is_some())
}

/// Lets the arrow keys move the edge of a pane when it has the focus. To call
/// before the pane is drawn. `wider` is the key away from the edge of the window.
pub fn edge(ui: &Ui, pane: &str, wider: Key) {
    // As egui makes it.
    let id = ui.scope_id().with(pane).with("__resize");
    if !ui.memory(|m| m.has_focus(id)) {
        return;
    }
    let narrower = if wider == Key::ArrowLeft { Key::ArrowRight } else { Key::ArrowLeft };
    let moves = ui.input_mut(|i| {
        let mut moves = false;
        for (key, action) in [(wider, accesskit::Action::Increment), (narrower, accesskit::Action::Decrement)]
        {
            for _ in 0..i.count_and_consume_key(Modifiers::NONE, key) {
                // The same as when a screen reader asks for it.
                let (target_tree, target_node) = (accesskit::TreeId::ROOT, id.accesskit_id());
                let request = accesskit::ActionRequest { action, target_tree, target_node, data: None };
                i.events.push(egui::Event::AccessKitActionRequest(request));
                moves = true;
            }
        }
        moves
    });
    if moves {
        stay(ui.ctx());
    }
}

/// Lays things out at the right end, in a row from left to right. The Tab key goes
/// through them in the order that they are made, so with a layout from right to
/// left it would go backwards.
pub fn at_right<T>(ui: &mut Ui, name: &str, contents: impl FnOnce(&mut Ui) -> T) -> T {
    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
        let id = ui.scope_id().with(name);
        let before = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
        ui.add_space((ui.available_width() - before).max(0.0));
        let shown = ui.scope(contents);
        let width = shown.response.rect.width();
        if (width - before).abs() > 0.1 {
            ui.data_mut(|d| d.insert_temp(id, width));
            // Nobody sees them in the wrong place, as this frame is done again.
            ui.ctx().request_discard("something at the right end has another width");
        }
        shown.inner
    })
    .inner
}

/// Where a key leads in a list, from the row `at`. Nothing if it is none of
/// the `STEPS`.
pub fn step(key: Key, at: Option<usize>, count: usize, page: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match (key, at) {
        (Key::Home, _) => 0,
        (Key::End, _) => last,
        (Key::ArrowDown | Key::ArrowUp | Key::PageDown | Key::PageUp, None) => 0,
        (Key::ArrowDown, Some(i)) => (i + 1).min(last),
        (Key::ArrowUp, Some(i)) => i.saturating_sub(1),
        (Key::PageDown, Some(i)) => (i + page).min(last),
        (Key::PageUp, Some(i)) => i.saturating_sub(page),
        _ => return None,
    })
}

/// How many rows the page keys go.
pub fn page(ui: &Ui, row: f32) -> usize {
    ((ui.available_height() / row) as usize).saturating_sub(1).max(1)
}

pub const STEPS: [Key; 6] = [Key::ArrowDown, Key::ArrowUp, Key::PageDown, Key::PageUp, Key::Home, Key::End];

/// Scrolls to what the Tab key has led to.
pub fn follow(response: &Response) {
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
}

/// Tells screen readers more about something than egui does.
pub fn describe(response: &Response, tell: impl FnOnce(&mut Node)) {
    response.ctx.accesskit_node_builder(response.id, tell);
}

/// An entry of a menu, with the keys that do the same.
pub fn menu_entry(ui: &mut Ui, enabled: bool, label: &str, keys: &str) -> Response {
    let response = ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(keys));
    describe(&response, |n| {
        n.set_role(accesskit::Role::MenuItem);
        // Without this, the keys are part of the name.
        n.set_label(label);
        n.set_keyboard_shortcut(keys);
    });
    response
}

/// Lets screen readers say it when it appears or changes, wherever they are.
pub fn announce(response: &Response) {
    describe(response, |n| n.set_live(accesskit::Live::Polite));
}

/// A text with more to say, to whoever points at it or goes there with Tab.
pub fn label_with_more(ui: &mut Ui, text: RichText, more: impl FnOnce(&mut Ui)) -> Response {
    let label = egui::Label::new(text).sense(Sense::focusable_noninteractive());
    let response = ui.add(label);
    if response.has_focus() && in_use(ui.ctx()) && !is_covered(ui.ctx()) {
        response.show_tooltip_ui(more);
        response
    } else {
        response.on_hover_ui(more)
    }
}

/// The same with a text as what there is to say.
pub fn label_with_hint(ui: &mut Ui, text: RichText, hint: &str) -> Response {
    let response = label_with_more(ui, text, |ui| {
        ui.set_max_width(ui.spacing().tooltip_width);
        ui.label(hint);
    });
    describe(&response, |n| n.set_description(hint));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_at_the_right_end_come_in_order() {
        let ctx = Context::default();
        let frame = |events: Vec<egui::Event>| {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 200.0));
            let input = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
            let mut rects = Vec::new();
            let mut focus = None;
            let mut out = ctx.clone().run_ui(input, |ui| {
                rects.clear();
                focus = None;
                at_right(ui, "test", |ui| {
                    for (i, text) in ["A long one", "Short", "Last"].into_iter().enumerate() {
                        let button = ui.button(text);
                        rects.push(button.rect);
                        focus = focus.or(button.has_focus().then_some(i));
                    }
                });
            });
            out.textures_delta.clear();
            (rects, focus, ctx.cumulative_pass_nr())
        };
        let (first, _, passes) = frame(Vec::new());
        assert_eq!(first[2].right().round(), 600.0);
        assert!(first[0].right() < first[1].left() && first[1].right() < first[2].left());
        // Only the first time does it take a second try.
        assert_eq!(frame(Vec::new()).2, passes + 1);
        for expected in 0..3 {
            let (modifiers, key) = (Modifiers::NONE, Key::Tab);
            let tab =
                |pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
            frame(vec![tab(true)]);
            assert_eq!(frame(vec![tab(false)]).1, Some(expected));
        }
    }
    use crate::actions::Actions;
    use crate::views::Pane;
    use crate::window::{Window, made_up};
    use accesskit::{NodeId, TreeUpdate};
    use std::collections::HashMap;

    /// The panes of the app, and what a screen reader knows about them.
    struct Screen {
        ctx: Context,
        window: Window,
        actions: Actions,
        nodes: HashMap<NodeId, Node>,
        focus: NodeId,
    }

    impl Screen {
        fn new() -> Self {
            let (ctx, mut window, actions) = (Context::default(), made_up(20_000), Actions::default());
            window.how = crate::scan::How::MadeUp;
            theme::apply(&ctx);
            ctx.enable_accesskit();
            let mut screen = Self { ctx, window, actions, nodes: HashMap::new(), focus: NodeId(0) };
            screen.wait_for(" since 22 December");
            screen.wait_for(" probably safe to remove");
            screen
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let size = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
            let input = egui::RawInput { events, screen_rect: Some(size), ..Default::default() };
            let mut out = self.ctx.clone().run_ui(input, |ui| {
                begin(ui.ctx());
                let middle =
                    crate::panes(ui, &mut self.window, &mut self.actions, &crate::measure::Drive::default());
                self.actions.notice(ui.ctx(), middle, Some(&self.window));
                self.actions.dialogs(ui.ctx(), Some(&self.window));
                end(ui.ctx());
            });
            out.textures_delta.clear();
            let TreeUpdate { nodes, focus, .. } = out.platform_output.accesskit_update.unwrap();
            (self.nodes, self.focus) = (nodes.into_iter().collect(), focus);
        }

        /// Until what is worked out in the background is there.
        fn wait(&mut self) {
            for _ in 0..4 {
                self.frame(Vec::new());
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }

        /// Until something with this in its name is there.
        fn wait_for(&mut self, name: &str) {
            let started = std::time::Instant::now();
            while !self.nodes.values().any(|n| n.label().is_some_and(|l| l.contains(name))) {
                assert!(started.elapsed().as_secs() < 20, "{name} did not come");
                self.wait();
            }
        }

        fn press(&mut self, key: Key, modifiers: Modifiers) {
            let event =
                |pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
            self.frame(vec![event(true)]);
            self.frame(vec![event(false)]);
            self.frame(Vec::new());
        }

        fn keys(&mut self, keys: &[Key]) {
            keys.iter().for_each(|&key| self.press(key, Modifiers::NONE));
        }

        /// What a screen reader would say.
        fn at(&self) -> String {
            let focused = &self.nodes[&self.focus];
            let node = focused.active_descendant().map_or(focused, |n| &self.nodes[&n]);
            node.label().or(node.value()).unwrap_or_default().to_owned()
        }

        fn selected(&self) -> Vec<String> {
            let mut all: Vec<_> = self.window.view.chosen().map(|n| self.window.disk.name(n)).collect();
            all.sort();
            all
        }
    }

    #[test]
    fn every_stop_of_the_tab_key_has_a_name() {
        let mut s = Screen::new();
        let mut names = Vec::new();
        for pane in [Pane::Map, Pane::Files, Pane::Types, Pane::Changes, Pane::Cleanup] {
            s.window.pane = pane;
            s.wait();
            match pane {
                Pane::Changes => s.wait_for("Iron Valley, \u{2212}"),
                Pane::Cleanup => s.wait_for("Temporary files, "),
                _ => {}
            }
            let mut stops = Vec::new();
            // Until it starts again.
            while stops.is_empty() || !stops[1..].contains(&stops[0]) {
                s.press(Key::Tab, Modifiers::NONE);
                stops.push((s.focus, s.at()));
                assert!(stops.len() < 40, "{stops:?}");
            }
            names.extend(stops.into_iter().map(|stop| stop.1));
        }
        assert!(names.iter().all(|n| !n.is_empty()), "{names:?}");
        for part in PARTS {
            assert!(names.iter().any(|n| n == part.name()), "{part:?}: {names:?}");
        }
    }

    #[test]
    fn screen_readers_follow_the_rows() {
        let mut s = Screen::new();
        s.keys(&[Key::ArrowDown]);
        assert!(s.at().starts_with(&s.window.disk.name(s.window.disk.tree.root)), "{}", s.at());
        s.keys(&[Key::ArrowDown]);
        let first = s.at();
        let name = s.window.disk.name(s.window.view.selected().unwrap());
        assert!(first.starts_with(&name), "{first}");
        s.keys(&[Key::End]);
        assert_ne!(s.at(), first);
        s.keys(&[Key::Home, Key::ArrowDown]);
        assert_eq!(s.at(), first);

        let tree = |s: &Screen| s.nodes[&Part::Tree.id().accesskit_id()].clone();
        assert_eq!(tree(&s).role(), Role::Tree);
        let row = s.nodes[&tree(&s).active_descendant().unwrap()].clone();
        assert_eq!((row.level(), row.is_expanded(), row.is_selected()), (Some(1), Some(false), Some(true)));
        s.keys(&[Key::ArrowRight]);
        let row = s.nodes[&tree(&s).active_descendant().unwrap()].clone();
        assert_eq!(row.is_expanded(), Some(true));
    }

    #[test]
    fn f6_goes_through_the_lists() {
        let mut s = Screen::new();
        let mut round = |back, times| -> Vec<Id> {
            let held = if back { Modifiers::SHIFT } else { Modifiers::NONE };
            let mut next = || {
                s.press(Key::F6, held);
                s.ctx.memory(|m| m.focused()).unwrap()
            };
            (0..times).map(|_| next()).collect()
        };
        let all = [Part::Tree, Part::Colours, Part::TopFolders, Part::TopFiles, Part::Tree].map(Part::id);
        assert_eq!(round(false, 5), all);
        assert_eq!(round(true, 4), [all[3], all[2], all[1], all[0]]);
    }

    #[test]
    fn separate_files_can_be_selected() {
        let mut s = Screen::new();
        s.keys(&[Key::ArrowDown, Key::ArrowDown]);
        let first = s.selected();
        // Past the second one, to the third.
        s.press(Key::ArrowDown, Modifiers::COMMAND);
        s.press(Key::ArrowDown, Modifiers::COMMAND);
        assert_eq!(s.selected(), first);
        let third = s.at();
        s.press(Key::Space, Modifiers::COMMAND);
        assert_eq!(s.selected().len(), 2);
        assert!(s.selected().iter().any(|n| third.starts_with(n)));
        // Not that one, but still there with the keyboard.
        s.press(Key::Space, Modifiers::COMMAND);
        assert_eq!((s.selected(), s.at()), (first, third));
        s.keys(&[Key::ArrowUp]);
        assert_eq!(s.selected().len(), 1);
    }

    #[test]
    fn the_menu_opens_at_the_row_and_gives_the_keyboard_back() {
        let mut s = Screen::new();
        s.keys(&[Key::ArrowDown, Key::ArrowDown]);
        let row = s.at();
        for (key, held) in [(Key::Menu, Modifiers::NONE), (Key::F10, Modifiers::SHIFT)] {
            s.press(key, held);
            assert!(egui::Popup::is_any_open(&s.ctx));
            assert!(s.at().starts_with("Look inside"), "{}", s.at());
            // The one between them does not work on a made-up drive.
            s.keys(&[Key::ArrowDown]);
            assert!(s.at().starts_with("Copy path"), "{}", s.at());
            s.keys(&[Key::Escape]);
            assert!(!egui::Popup::is_any_open(&s.ctx));
            assert_eq!(s.at(), row);
        }
        s.press(Key::Menu, Modifiers::NONE);
        s.keys(&[Key::Enter]);
        assert!(!egui::Popup::is_any_open(&s.ctx));
        assert_eq!(s.window.view.location, s.window.view.selected().unwrap());
    }

    #[test]
    fn arrow_keys_move_the_edges_of_the_panes() {
        let mut s = Screen::new();
        let width = |s: &Screen| s.ctx.read_response(Part::Tree.id()).unwrap().rect.width();
        while s.at() != "Resize panel" {
            s.press(Key::Tab, Modifiers::NONE);
        }
        let before = width(&s);
        s.keys(&[Key::ArrowRight, Key::ArrowRight]);
        let wider = width(&s);
        assert!(wider > before + 20.0, "{before} {wider}");
        s.keys(&[Key::ArrowLeft]);
        assert!(width(&s) < wider && s.at() == "Resize panel");
    }

    #[test]
    fn what_is_gone_has_a_place_among_the_changes() {
        let mut s = Screen::new();
        s.window.pane = Pane::Changes;
        s.wait_for("Iron Valley, \u{2212}");
        s.keys(&[Key::ArrowDown]);
        assert!(s.at().starts_with("Iron Valley, \u{2212}62.6 GB, in "), "{}", s.at());
        assert!(s.at().ends_with("Now: Deleted.") && s.selected().is_empty());
        s.keys(&[Key::ArrowDown]);
        assert!(s.at().starts_with("Castle Keeper II, +32.8 GB"), "{}", s.at());
        assert_eq!(s.selected(), ["Castle Keeper II"]);
        s.keys(&[Key::ArrowUp]);
        assert!(s.at().starts_with("Iron Valley") && s.selected().is_empty());
        // Looks inside, where everything is new.
        s.keys(&[Key::ArrowDown, Key::Enter]);
        assert_eq!(s.at(), Part::Changes.name());
        s.wait_for("Content, +");
        assert_eq!(s.at(), Part::Changes.name());
        assert_eq!(s.window.disk.name(s.window.view.location), "Castle Keeper II");
        s.keys(&[Key::Home]);
        assert!(s.at().contains("Then: New. Now: "), "{}", s.at());
        s.window.search_for("ext:pak".into(), &s.ctx.clone());
        while !s.window.disk.is_filtered() {
            s.wait();
            s.window.update(&s.ctx.clone());
        }
        s.wait_for("Clear the search");
    }

    #[test]
    fn the_keyboard_stays_where_it_is_when_a_line_comes_or_goes() {
        let mut s = Screen::new();
        while s.at() != "Colour by age" {
            s.keys(&[Key::Tab]);
        }
        s.window.how = crate::scan::How::WholeDrive;
        s.frame(Vec::new());
        s.frame(Vec::new());
        let lines = s.nodes.values().filter_map(|n| n.label()).filter(|l| l.contains(" since ")).count();
        assert_eq!((lines, &*s.at()), (0, "Colour by age"));
    }

    #[test]
    fn the_keyboard_goes_along_to_what_a_link_opens() {
        for (link, list, first) in [
            (" since 22 December", Part::Changes, "Iron Valley, "),
            (" probably safe to remove", Part::Cleanup, "Temporary files, "),
        ] {
            let mut s = Screen::new();
            while !s.at().ends_with(link) {
                s.keys(&[Key::Tab]);
            }
            s.keys(&[Key::Enter]);
            assert_eq!(s.at(), list.name());
            s.wait_for(first);
            s.keys(&[Key::ArrowDown]);
            assert!(s.at().starts_with(first), "{}", s.at());
        }
    }

    #[test]
    fn a_group_of_what_could_go_is_selected_as_a_whole() {
        let mut s = Screen::new();
        s.window.pane = Pane::Cleanup;
        s.wait_for("Temporary files, ");
        s.keys(&[Key::ArrowDown]);
        assert!(s.at().starts_with("Temporary files, "), "{}", s.at());
        let temporary = s.selected();
        let known = |n: &String| ["tmp", "install", "extract"].iter().any(|start| n.starts_with(start));
        assert!(temporary.len() > 3 && temporary.iter().all(known), "{temporary:?}");
        s.keys(&[Key::ArrowDown]);
        assert!(s.at().starts_with("Caches of browsers and apps, "), "{}", s.at());
        let caches = s.selected();
        assert_eq!(caches, ["Cache", "Cache", "Code Cache"]);
        // What is in there, one by one, and back.
        s.keys(&[Key::ArrowRight, Key::ArrowDown]);
        assert_eq!(s.selected().len(), 1);
        assert!(s.at().contains(" in C:\\Users\\Anna\\AppData\\"), "{}", s.at());
        s.keys(&[Key::ArrowDown, Key::ArrowLeft]);
        assert_eq!(s.selected(), caches);
        s.keys(&[Key::ArrowLeft, Key::ArrowDown]);
        assert!(s.at().starts_with("Graphics caches, "), "{}", s.at());
        // Another group as well, and then not any more.
        let graphics = s.selected();
        s.press(Key::ArrowUp, Modifiers::COMMAND);
        assert!(s.at().starts_with("Caches of browsers"), "{}", s.at());
        assert_eq!(s.selected(), graphics);
        s.press(Key::Space, Modifiers::COMMAND);
        assert_eq!(s.selected().len(), graphics.len() + caches.len());
        assert!(s.at().starts_with("Caches of browsers"), "{}", s.at());
        s.press(Key::Space, Modifiers::COMMAND);
        assert_eq!(s.selected(), graphics);
    }

    /// As on a slow PC.
    #[test]
    fn groups_open_and_close_between_keys_of_one_frame() {
        let [down, up, left, right] = [Key::ArrowDown, Key::ArrowUp, Key::ArrowLeft, Key::ArrowRight];
        let keys = [
            &[down, down, right, down][..],
            &[down, left, left, down],
            &[up, Key::Enter, down, down, left, right, down, down],
            &[left, Key::Enter, down, down, up],
            &[right, Key::End, up, Key::Home, down, right, down],
            &[Key::Space, left, Key::Enter, down, up, right, down],
        ];
        let screen = || {
            let mut s = Screen::new();
            s.window.pane = Pane::Cleanup;
            s.wait_for("Temporary files, ");
            s
        };
        let (mut slow, mut fast) = (screen(), screen());
        for keys in keys {
            let event = |&key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            slow.frame(keys.iter().map(event).collect());
            slow.frame(Vec::new());
            fast.keys(keys);
            assert_eq!(slow.at(), fast.at(), "{keys:?}");
            assert_eq!(slow.selected(), fast.selected(), "{keys:?}");
        }
    }

    /// Whatever else was pressed in the same frame.
    #[test]
    fn commands_are_for_what_was_selected_then() {
        let event = |&key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let [down, right] = [Key::ArrowDown, Key::ArrowRight];
        for (pane, keys) in [
            (Pane::Map, &[down, down, Key::Enter, down][..]),
            (Pane::Cleanup, &[down, down, right, down, Key::Enter, down, right]),
        ] {
            let screen = || {
                let mut s = Screen::new();
                s.window.pane = pane;
                if pane == Pane::Cleanup {
                    s.wait_for("Temporary files, ");
                }
                s
            };
            let (mut slow, mut fast) = (screen(), screen());
            slow.frame(keys.iter().map(event).collect());
            fast.keys(&keys[..=keys.iter().position(|&k| k == Key::Enter).unwrap()]);
            assert_ne!(fast.window.view.location, fast.window.disk.tree.root);
            assert_eq!(slow.window.view.location, fast.window.view.location);
        }
    }

    #[test]
    fn enter_is_for_what_has_the_keyboard() {
        let mut s = Screen::new();
        s.window.pane = Pane::Types;
        s.wait_for(".pak, Game data, ");
        s.keys(&[Key::ArrowDown, Key::ArrowDown]);
        let before = s.window.view.location;
        s.ctx.memory_mut(|m| m.request_focus(Part::Types.id()));
        s.keys(&[Key::ArrowDown, Key::Enter]);
        // Not a look inside what is selected, but a search for the type.
        assert_eq!(s.window.view.location, before);
        assert!(s.window.search.text().starts_with("ext:"), "{}", s.window.search.text());
    }
}
