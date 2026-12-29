//! The folder tree: only the rows on screen are laid out.

use crate::disk::{Disk, count_text, date_text, size_text};
use crate::theme::{self, Palette};
use crate::treemap::{clipped, text_at};
use crate::{Action, View};
use eframe::egui::{self, Align2, Key, Role, Sense, Stroke, Ui, WidgetInfo, pos2, vec2};
use std::collections::HashSet;

const ROW: f32 = 26.0;
const INDENT: f32 = 14.0;
const BAR: f32 = 52.0;

pub struct Tree {
    expanded: HashSet<u32>,
    rows: Vec<Row>,
    selected: Option<u32>,
    scroll_to: Option<usize>,
    offset: f32,
    /// Scroll to `offset` once.
    restore: bool,
}

struct Row {
    node: u32,
    depth: u16,
}

impl Tree {
    pub fn new(disk: &Disk) -> Self {
        let expanded = HashSet::from([disk.tree.root]);
        let mut tree =
            Self { expanded, rows: Vec::new(), selected: None, scroll_to: None, offset: 0.0, restore: false };
        tree.list(disk);
        tree
    }

    /// Rebuilds the list of rows from what is expanded.
    fn list(&mut self, disk: &Disk) {
        self.rows.clear();
        let mut todo = vec![Row { node: disk.tree.root, depth: 0 }];
        let mut children = Vec::new();
        while let Some(row) = todo.pop() {
            if self.expanded.contains(&row.node) {
                children.extend(disk.tree.children(row.node));
                // Smallest first, as the last one pushed is the next one listed.
                children.sort_unstable_by_key(|&c| (disk.bytes(c), std::cmp::Reverse(c)));
                todo.extend(children.drain(..).map(|node| Row { node, depth: row.depth + 1 }));
            }
            self.rows.push(row);
        }
    }

    pub fn expand(&mut self, disk: &Disk, nodes: impl IntoIterator<Item = u32>) {
        let before = self.expanded.len();
        self.expanded.extend(nodes.into_iter().filter(|&n| disk.is_folder(n)));
        if self.expanded.len() != before {
            self.list(disk);
        }
    }

    /// The open folders, in no particular order.
    pub fn expanded(&self) -> impl Iterator<Item = u32> {
        self.expanded.iter().copied()
    }

    /// Takes the place of `old`, which showed another scan of the same drive.
    pub fn continue_from(
        &mut self,
        old: &Self,
        disk: &Disk,
        open: impl Iterator<Item = u32>,
        selected: Option<u32>,
    ) {
        self.expand(disk, open.collect::<Vec<_>>());
        self.selected = selected;
        self.offset = old.offset;
        self.restore = true;
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    fn toggle(&mut self, disk: &Disk, node: u32) {
        if !self.expanded.remove(&node) {
            self.expanded.insert(node);
        }
        self.list(disk);
    }

    /// Opens the way to a node selected elsewhere and scrolls to it.
    fn reveal(&mut self, disk: &Disk, node: u32) {
        let mut path = disk.ancestors(node);
        path.pop();
        self.expand(disk, path);
        self.scroll_to = self.rows.iter().position(|r| r.node == node);
    }

    fn keys(&mut self, ui: &Ui, disk: &Disk, view: &View) -> Option<Action> {
        let pressed = |key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        let at = view.selected.and_then(|s| self.rows.iter().position(|r| r.node == s));
        let step = if pressed(Key::ArrowDown) {
            at.map_or(0, |i| i + 1)
        } else if pressed(Key::ArrowUp) {
            at.map_or(0, |i| i.saturating_sub(1))
        } else {
            let node = at.map(|i| self.rows[i].node)?;
            let open = self.expanded.contains(&node);
            if pressed(Key::Enter) && disk.is_folder(node) {
                return Some(Action::Go(node));
            } else if pressed(Key::ArrowRight) && disk.is_folder(node) && !open {
                self.toggle(disk, node);
            } else if pressed(Key::ArrowLeft) {
                if open {
                    self.toggle(disk, node);
                } else if node != disk.tree.root {
                    return Some(Action::Select(disk.tree.parent[node as usize]));
                }
            }
            return None;
        };
        let row = self.rows.get(step)?;
        Some(Action::Select(row.node))
    }

    pub fn ui(&mut self, ui: &mut Ui, disk: &Disk, view: &View, scroll: Option<f32>) -> Option<Action> {
        let palette = theme::palette(ui.visuals().dark_mode);
        let mut action = self.keys(ui, disk, view);
        if self.selected != view.selected {
            self.selected = view.selected;
            if let Some(node) = view.selected {
                self.reveal(disk, node);
            }
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let width = ui.available_width();
        let columns = Columns::new(width - 12.0);
        self.header(ui, &columns, palette);
        let mut list = egui::ScrollArea::vertical().auto_shrink(false);
        if std::mem::take(&mut self.restore) {
            list = list.vertical_scroll_offset(self.offset);
        } else if let Some(offset) = scroll {
            list = list.vertical_scroll_offset(offset);
        } else if let Some(row) = self.scroll_to.take() {
            // Only when it is not already in view.
            let top = row as f32 * ROW;
            let height = ui.available_height();
            if top < self.offset || top + ROW > self.offset + height {
                list = list.vertical_scroll_offset((top - height / 2.0).max(0.0));
            }
        }
        let mut toggle = None;
        let out = list.show_rows(ui, ROW, self.rows.len(), |ui, range| {
            for row in &self.rows[range] {
                let open = self.expanded.contains(&row.node);
                let (hit, wants_toggle) = draw_row(ui, disk, view, row, open, &columns, palette);
                action = hit.or(action);
                toggle = wants_toggle.then_some(row.node).or(toggle);
            }
        });
        self.offset = out.state.clamped_offset().y;
        if let Some(node) = toggle {
            self.toggle(disk, node);
        }
        action
    }

    fn header(&self, ui: &mut Ui, columns: &Columns, palette: &Palette) {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
        let painter = ui.painter_at(rect);
        let put = |x: f32, align: Align2, text: &str| {
            let g = clipped(&painter, text, theme::regular(12.0), palette.quiet, 120.0);
            text_at(&painter, pos2(rect.left() + x, rect.center().y), align, g, palette.quiet);
        };
        put(12.0, Align2::LEFT_CENTER, "Name");
        put(columns.size, Align2::RIGHT_CENTER, "Size on disk");
        if let Some(x) = columns.files {
            put(x, Align2::RIGHT_CENTER, "Files");
        }
        if let Some(x) = columns.changed {
            put(x, Align2::RIGHT_CENTER, "Changed");
        }
        painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, palette.line));
    }
}

/// Right edges of the columns. The less important ones need a wider pane.
struct Columns {
    name: f32,
    bar: f32,
    size: f32,
    files: Option<f32>,
    changed: Option<f32>,
}

impl Columns {
    fn new(width: f32) -> Self {
        let changed = (width > 540.0).then_some(width);
        let files_at = if changed.is_some() { width - 88.0 } else { width };
        let files = (width > 440.0).then_some(files_at);
        let size = if files.is_some() { files_at - 78.0 } else { width };
        let bar = size - 68.0 - BAR;
        Self { name: bar - 10.0, bar, size, files, changed }
    }
}

fn draw_row(
    ui: &mut Ui,
    disk: &Disk,
    view: &View,
    row: &Row,
    open: bool,
    columns: &Columns,
    palette: &Palette,
) -> (Option<Action>, bool) {
    let node = row.node;
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let selected = view.selected == Some(node);
    let folder = disk.is_folder(node);
    let name = disk.name(node);
    let bytes = size_text(disk.bytes(node));
    response.widget_info(|| WidgetInfo::selected(Role::TreeItem, true, selected, format!("{name}, {bytes}")));
    let painter = ui.painter_at(rect);
    let plate = rect.shrink2(vec2(4.0, 1.0));
    if selected {
        painter.rect_filled(plate, 4.0, palette.selected);
        // The mark Windows 11 puts beside a selected list item.
        let mark = egui::Rect::from_center_size(pos2(plate.left() + 1.5, rect.center().y), vec2(3.0, 14.0));
        painter.rect_filled(mark, 1.5, palette.accent);
    } else if response.hovered() || response.has_focus() {
        painter.rect_filled(plate, 4.0, palette.hover);
    }
    let y = rect.center().y;
    let x = rect.left() + 12.0 + f32::from(row.depth) * INDENT;
    if folder {
        let stroke = Stroke::new(1.2, palette.quiet);
        let c = pos2(x + 4.0, y);
        let points = if open {
            [c + vec2(-3.5, -1.8), c + vec2(0.0, 1.8), c + vec2(3.5, -1.8)]
        } else {
            [c + vec2(-1.8, -3.5), c + vec2(1.8, 0.0), c + vec2(-1.8, 3.5)]
        };
        painter.add(egui::Shape::line(points.to_vec(), stroke));
    }
    let text_x = x + 14.0;
    let font = if node == view.location { theme::strong(13.0) } else { theme::regular(13.0) };
    let g = clipped(&painter, &name, font, palette.text, rect.left() + columns.name - text_x);
    text_at(&painter, pos2(text_x, y), Align2::LEFT_CENTER, g, palette.text);
    let put = |right: f32, text: &str| {
        let g = clipped(&painter, text, theme::regular(13.0), palette.text, 90.0);
        text_at(&painter, pos2(rect.left() + right, y), Align2::RIGHT_CENTER, g, palette.text);
    };
    put(columns.size, &bytes);
    if let Some(at) = columns.files.filter(|_| folder) {
        put(at, &count_text(disk.tree.files[node as usize].into()));
    }
    if let Some((at, date)) =
        columns.changed.zip(date_text(disk.tree.modified[node as usize])).filter(|_| !folder)
    {
        put(at, &date);
    }
    if node != disk.tree.root {
        let whole = disk.bytes(disk.tree.parent[node as usize]).max(1);
        let share = (disk.bytes(node) as f64 / whole as f64) as f32;
        let track = egui::Rect::from_min_size(pos2(rect.left() + columns.bar, y - 2.0), vec2(BAR, 4.0));
        painter.rect_filled(track, 2.0, palette.line);
        if share > 0.005 {
            let bar = egui::Rect::from_min_size(track.min, vec2((BAR * share).max(2.0), 4.0));
            painter.rect_filled(bar, 2.0, palette.bar);
        }
    }
    let on_chevron = response.interact_pointer_pos().is_some_and(|p| p.x < text_x && p.x > x - 6.0);
    if response.double_clicked() && folder && !on_chevron {
        return (Some(Action::Go(node)), false);
    }
    if response.clicked() {
        return if folder && on_chevron { (None, true) } else { (Some(Action::Select(node)), false) };
    }
    (None, false)
}
