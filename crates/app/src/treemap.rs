//! The treemap pane: colours, labels, zoom animation and pointer handling.

use crate::disk::{self, Disk, News, count_text, size_text};
use crate::gpu::{self, Instance, Mesh, Placement};
use crate::kinds::Kind;
use crate::layout::{Block, Contents, Layout, Metrics, Rect, What, follow};
use crate::pace::Pace;
use crate::settings;
use crate::theme::{self, Palette, mix};
use crate::{Action, ColorBy, View};
use eframe::egui::{
    self, Align2, Color32, FontId, Pos2, Role, Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2, vec2,
};
use fx_index::NONE;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const ZOOM_TIME: f32 = 0.26;
/// How often blocks change their size while the drive is in use.
const EVERY: Duration = Duration::from_millis(400);

/// How many of the location's folders get a colour of their own.
pub const BRANCHES: usize = 6;

#[derive(Default)]
pub struct Treemap {
    current: Option<Scene>,
    zoom: Option<Zoom>,
    contents: Contents,
    /// Which disk all this is about.
    disk: u64,
    /// The sizes in the current picture are from before.
    outdated: bool,
    pace: Pace,
    wheel: f32,
    /// How long the last layout took.
    pub layout_time: Duration,
    pub blocks: usize,
}

struct Scene {
    layout: Layout,
    scale: f32,
    look: Look,
    mesh: Arc<Mesh>,
    labels: Vec<Label>,
    places: Option<Places>,
    /// The blocks of what is selected, and which selection that was.
    marks: Vec<usize>,
    marked: Option<u32>,
}

/// Everything besides the layout that changes how blocks are drawn.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    dark: bool,
    /// How sizes are written.
    step: u64,
    by: ColorBy,
    highlight: Option<usize>,
    /// Only for colours by folder.
    branches: [u32; BRANCHES],
}

struct Zoom {
    other: Scene,
    inwards: bool,
    /// Where the inner picture sits in the outer one. Without it the two just cross-fade.
    place: Option<Rect>,
    started: Instant,
}

struct Label {
    /// Pixels within the treemap.
    x: f32,
    y: f32,
    /// Points.
    width: f32,
    text: String,
    /// And whether it is crossed out.
    style: (FontId, bool),
    color: Color32,
    right: bool,
}

impl Treemap {
    /// The drive has changed.
    pub fn update(&mut self, news: &News) {
        self.contents.forget(news);
        let Some(scene) = &mut self.current else { return };
        self.outdated |= news.is_about(scene.layout.location);
        let mut lost = false;
        scene.marked = None;
        for b in &mut scene.layout.blocks {
            if let Some(&mark) = news.replaced.get(&b.node) {
                // It stays where it is, only marked.
                (b.node, b.what) = (mark, What::Item);
                lost = true;
            }
            lost |= news.gone.contains(&b.node);
        }
        if lost {
            scene.places = None;
            // Nobody should click on something that is not there.
            self.pace = Pace::default();
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, disk: &Disk, view: &View, pointer: Option<Pos2>) -> Option<Action> {
        // Not a stop for the Tab key, as all of it is in the tree as well.
        let (area, response) = ui.allocate_exact_size(ui.available_size(), Sense::CLICK);
        let what =
            || format!("Map of {}. The list of folders and files has the same.", disk.name(view.location));
        response.widget_info(|| WidgetInfo::labeled(Role::Image, true, what()));
        let palette = theme::palette(ui.visuals().dark_mode);
        let painter = ui.painter_at(area);
        painter.rect_filled(area, 0.0, palette.ground);
        let branches = if view.color_by == ColorBy::Folder { view.branches } else { [NONE; BRANCHES] };
        let dark = ui.visuals().dark_mode;
        let step = settings::step();
        let look = Look { dark, step, by: view.color_by, highlight: view.highlight, branches };
        self.arrange(ui, disk, view.location, area, look);
        self.draw(ui, &painter, area);
        let scene = self.current.as_mut()?;
        if self.zoom.is_none() {
            scene.find_marks(disk, view);
        }

        let ppp = ui.pixels_per_point();
        // Match the snapping of the block picture to whole pixels.
        let origin = (area.min.to_vec2() * ppp).round() / ppp;
        let outline = |b: &Block| {
            egui::Rect::from_min_size(
                (origin + vec2(b.rect.x, b.rect.y) / ppp).to_pos2(),
                vec2(b.rect.w, b.rect.h) / ppp,
            )
        };
        let still = self.zoom.is_none();
        for &b in scene.marks.iter().filter(|_| still) {
            mark(&painter, outline(&scene.layout.blocks[b]), 2.5);
        }
        let mut action = None;
        let at = pointer.or(response.hover_pos()).filter(|_| still);
        let hovered = at.and_then(|p| {
            let p = (p.to_vec2() - origin) * ppp;
            scene.layout.at(p.x, p.y)
        });
        if let Some(b) = hovered {
            mark(&painter, outline(b), 1.5);
            let target = match b.what {
                What::Folder { inner, .. } => inner,
                What::Smaller { .. } => b.node,
                What::Item if disk.is_folder(b.node) => b.node,
                What::Item => disk.tree.parent[b.node as usize],
            };
            let several = ui.input(|i| i.modifiers.command || i.modifiers.shift);
            if response.secondary_clicked() {
                action = Some(Action::Menu(b.node));
            } else if several && response.clicked() {
                action = Some(Action::Toggle(b.node));
            } else if response.double_clicked() {
                action = Some(Action::Go(target));
            } else if response.clicked() {
                action = Some(Action::Select(b.node));
            }
            response.clone().on_hover_ui_at_pointer(|ui| tooltip(ui, disk, view.location, b));
        }
        // One step per wheel notch, towards what is under the pointer.
        let scroll = if response.hovered() { ui.input(|i| i.smooth_scroll_delta().y) } else { 0.0 };
        self.wheel = if scroll == 0.0 || scroll.signum() != self.wheel.signum() {
            scroll
        } else {
            self.wheel + scroll
        };
        if still && self.wheel.abs() > 24.0 {
            let inwards = self.wheel > 0.0;
            self.wheel = 0.0;
            action = if inwards {
                let top = hovered.map(|b| &scene.layout.blocks[b.branch as usize]);
                top.filter(|t| matches!(t.what, What::Folder { .. })).map(|t| Action::Go(t.node))
            } else {
                Some(Action::Out)
            };
        }
        action
    }

    /// Gets the picture ready.
    fn arrange(&mut self, ui: &Ui, disk: &Disk, location: u32, area: egui::Rect, look: Look) {
        let scale = ui.pixels_per_point();
        let size = ((area.width() * scale).round(), (area.height() * scale).round());
        if self.disk != disk.id {
            *self = Self { disk: disk.id, ..Self::default() };
        }
        let same = |s: &Scene| s.layout.location == location && s.layout.size == size && s.scale == scale;
        let palette = theme::palette(look.dark);
        let start = Instant::now();
        if self.outdated
            && self.zoom.is_none()
            && let Some(scene) = self.current.as_mut().filter(|s| same(s))
            && self.pace.is_due(ui.ctx())
        {
            let layout = scene.layout.again(disk, &mut self.contents, &Metrics::new(scale));
            let rearranged = layout.rearranged;
            let old = std::mem::replace(scene, Scene::new(disk, layout, scale, look, palette));
            if rearranged {
                self.zoom = Some(Zoom { other: old, inwards: true, place: None, started: start });
            }
            self.outdated = false;
            self.pace.done(start, EVERY);
            return;
        }
        if self.current.as_ref().is_some_and(|s| same(s) && s.look == look) {
            return;
        }

        if let Some(scene) = self.current.as_mut().filter(|s| same(s)) {
            // Only the colours change.
            scene.look = look;
            scene.mesh = mesh(disk, &scene.layout, scale, look, palette);
            scene.labels = labels(disk, &scene.layout, scale, look, palette);
            return;
        }
        let layout = Layout::new(disk, &mut self.contents, location, size, &Metrics::new(scale));
        self.layout_time = start.elapsed();
        self.blocks = layout.blocks.len();
        self.outdated = false;
        let old = self.current.replace(Scene::new(disk, layout, scale, look, palette));
        let new = self.current.as_ref().expect("just set");
        self.zoom = old.filter(|o| o.layout.location != location && o.layout.size == size).map(|other| {
            let inwards = disk.ancestors(location).contains(&other.layout.location);
            let (outer, inner) = if inwards { (&other, new) } else { (new, &other) };
            let related = disk.ancestors(inner.layout.location).contains(&outer.layout.location);
            let place = Places::new(&outer.layout).find(disk, &outer.layout, inner.layout.location);
            let place = place.filter(|_| related).map(|b| outer.layout.blocks[b].rect);
            Zoom { inwards: inwards || !related, place, started: Instant::now(), other }
        });
    }

    fn draw(&mut self, ui: &Ui, painter: &egui::Painter, area: egui::Rect) {
        let Some(scene) = &self.current else { return };
        let ppp = ui.pixels_per_point();
        let origin = (area.min.to_vec2() * ppp).round();
        let whole = Placement { scale: [1.0; 2], offset: origin.into(), opacity: 1.0 };
        let t = self.zoom.as_ref().map_or(1.0, |z| z.started.elapsed().as_secs_f32() / ZOOM_TIME);
        let Some(zoom) = self.zoom.as_ref().filter(|_| t < 1.0) else {
            self.zoom = None;
            painter.add(gpu::paint(area, vec![(scene.mesh.clone(), whole)]));
            draw_labels(painter, scene, whole, ppp, 1.0);
            return;
        };
        ui.ctx().request_repaint();
        let eased = 1.0 - (1.0 - t).powi(3);
        // 0 shows all of the outer picture, 1 only the inner one.
        let depth = if zoom.inwards { eased } else { 1.0 - eased };
        let (outer, inner) = if zoom.inwards { (&zoom.other, scene) } else { (scene, &zoom.other) };
        let (mut out, mut inn) = (whole, whole);
        if let Some(place) = zoom.place {
            let size = [scene.layout.size.0, scene.layout.size.1];
            let (at, extent) = ([place.x, place.y], [place.w, place.h]);
            for axis in 0..2 {
                let end = (extent[axis] / size[axis]).clamp(1e-4, 0.9999);
                // Equal zoom per unit of time, around the point that stays put.
                let shown = end.powf(depth);
                let from = at[axis] * (1.0 - shown) / (1.0 - end);
                out.scale[axis] = 1.0 / shown;
                out.offset[axis] = origin[axis] - from / shown;
                inn.scale[axis] = end / shown;
                inn.offset[axis] = at[axis] / shown + out.offset[axis];
            }
        }
        inn.opacity = (depth * 1.6 - 0.2).clamp(0.0, 1.0);
        painter.add(gpu::paint(area, vec![(outer.mesh.clone(), out), (inner.mesh.clone(), inn)]));
        let target = if zoom.inwards { inn } else { out };
        draw_labels(painter, scene, target, ppp, ((eased - 0.6) / 0.4).clamp(0.0, 1.0));
    }
}

impl Scene {
    fn new(disk: &Disk, layout: Layout, scale: f32, look: Look, palette: &Palette) -> Self {
        let mesh = mesh(disk, &layout, scale, look, palette);
        let labels = labels(disk, &layout, scale, look, palette);
        Self { layout, scale, look, mesh, labels, places: None, marks: Vec::new(), marked: None }
    }

    /// Finds the blocks of what is selected, if that is not done yet.
    fn find_marks(&mut self, disk: &Disk, view: &View) {
        if self.marked == Some(view.changes()) {
            return;
        }
        self.marked = Some(view.changes());
        let layout = &self.layout;
        let places = self.places.get_or_insert_with(|| Places::new(layout));
        let chosen = view.chosen().filter(|&n| n != layout.location);
        self.marks = chosen.filter_map(|n| places.find(disk, layout, n)).collect();
        self.marks.sort_unstable();
        self.marks.dedup();
    }
}

fn draw_labels(painter: &egui::Painter, scene: &Scene, place: Placement, ppp: f32, opacity: f32) {
    if opacity <= 0.0 {
        return;
    }
    for label in &scene.labels {
        let galley = clipped_as(painter, &label.text, label.style.clone(), Color32::PLACEHOLDER, label.width);
        let mut x = (label.x * place.scale[0] + place.offset[0]) / ppp;
        let y = (label.y * place.scale[1] + place.offset[1]) / ppp;
        if label.right {
            x -= galley.size().x;
        }
        painter.galley(pos2(x, y - galley.size().y / 2.0), galley, label.color.gamma_multiply(opacity));
    }
}

/// Outlines a block in white and black, so that one of them stands out from any colour.
fn mark(painter: &egui::Painter, block: egui::Rect, width: f32) {
    // Around small blocks, so that their own colour stays visible.
    let small = block.width().min(block.height()) < 8.0 * width;
    let outer = if small { block.expand(2.0 * width) } else { block };
    painter.rect_stroke(outer, 3.0, Stroke::new(width, Color32::WHITE), StrokeKind::Inside);
    painter.rect_stroke(outer.shrink(width), 2.0, Stroke::new(width, Color32::BLACK), StrokeKind::Inside);
}

/// One line of text, shortened with an ellipsis when it does not fit.
pub fn clipped(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> Arc<egui::Galley> {
    clipped_as(painter, text, (font, false), color, width)
}

/// The same, crossed out if that is asked for, which is how deleted files look.
pub fn clipped_as(
    painter: &egui::Painter,
    text: &str,
    (font, struck): (FontId, bool),
    color: Color32,
    width: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    if struck {
        job.sections[0].format.strikethrough = Stroke::new(1.0, color);
    }
    // Finished text is kept from frame to frame, but only for the same width.
    // While resizing the width changes all the time, and most text fits anyway.
    let whole = painter.layout_job(job.clone());
    if whole.size().x <= width {
        return whole;
    }
    job.wrap = egui::text::TextWrapping {
        max_width: width.max(0.0).floor(),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    painter.layout_job(job)
}

/// Where files and folders are among the blocks.
struct Places {
    blocks: HashMap<u32, usize>,
    /// The blocks for the smaller items of folders.
    rest: HashMap<u32, usize>,
}

impl Places {
    fn new(layout: &Layout) -> Self {
        let mut places = Self { blocks: HashMap::new(), rest: HashMap::new() };
        for (i, b) in layout.blocks.iter().enumerate() {
            match b.what {
                What::Folder { inner, .. } => {
                    places.blocks.insert(b.node, i);
                    places.blocks.insert(inner, i);
                }
                What::Item => _ = places.blocks.insert(b.node, i),
                What::Smaller { .. } => _ = places.rest.insert(b.node, i),
            }
        }
        places
    }

    /// The block that shows a node, or the closest one that contains it.
    fn find(&self, disk: &Disk, layout: &Layout, node: u32) -> Option<usize> {
        let path = disk.ancestors(node);
        let at = path.iter().position(|&n| n == layout.location)?;
        let best = path[at..].iter().rev().find_map(|n| self.blocks.get(n).copied());
        let shown = best.map_or(layout.location, |b| match layout.blocks[b].what {
            What::Folder { inner, .. } => inner,
            _ => layout.blocks[b].node,
        });
        if path.contains(&shown) && shown != node && disk.is_folder(shown) {
            // Drawn as part of the folder's block of smaller items.
            return self.rest.get(&follow(disk, shown)).copied().or(best);
        }
        best
    }
}

fn category(disk: &Disk, layout: &Layout, b: &Block, look: Look) -> usize {
    match (look.by, &b.what) {
        (ColorBy::Folder, _) => {
            let top = &layout.blocks[b.branch as usize];
            let own = look.branches.iter().position(|&n| n == top.node);
            own.filter(|_| !matches!(top.what, What::Smaller { .. })).unwrap_or(BRANCHES)
        }
        (ColorBy::Type, What::Smaller { by_kind, .. }) => disk::largest(by_kind),
        (ColorBy::Age, What::Smaller { by_age, .. }) => disk::largest(by_age),
        (ColorBy::Type, _) => disk::largest(&disk.by_kind(b.node)),
        (ColorBy::Age, _) => disk::largest(&disk.by_age(b.node)),
    }
}

pub fn color(palette: &Palette, by: ColorBy, category: usize) -> Color32 {
    match by {
        ColorBy::Age => palette.ages[category],
        _ => palette.kinds[category],
    }
}

fn fill(disk: &Disk, layout: &Layout, b: &Block, look: Look, palette: &Palette) -> Color32 {
    if matches!(b.what, What::Folder { .. }) {
        let d = usize::from(b.depth);
        return palette.frames[if d < 3 { d } else { 2 + d % 2 }];
    }
    if is_gone(disk, b) {
        return palette.ground;
    }
    let category = category(disk, layout, b, look);
    let color = color(palette, look.by, category);
    if look.highlight.is_some_and(|h| h != category) { mix(palette.window, color, 0.14) } else { color }
}

/// Whether nothing of what the block stands for is there any more.
fn is_gone(disk: &Disk, b: &Block) -> bool {
    match b.what {
        What::Folder { .. } => false,
        What::Item => disk.was(b.node).is_some(),
        What::Smaller { bytes, .. } => bytes == 0,
    }
}

fn mesh(disk: &Disk, layout: &Layout, scale: f32, look: Look, palette: &Palette) -> Arc<Mesh> {
    let instances = layout.blocks.iter().map(|b| {
        let side = b.rect.w.min(b.rect.h) / scale;
        let radius = if side < 10.0 { 0.0 } else { (side / 14.0).clamp(1.5, 4.0) * scale };
        let style = match b.what {
            _ if is_gone(disk, b) => gpu::EMPTY,
            What::Smaller { .. } if side >= 6.0 => gpu::STRIPES,
            _ => gpu::PLAIN,
        };
        Instance {
            rect: [b.rect.x, b.rect.y, b.rect.w, b.rect.h],
            color: fill(disk, layout, b, look, palette).to_array(),
            style: [radius, style],
        }
    });
    Arc::new(Mesh::new(instances.collect()))
}

fn labels(disk: &Disk, layout: &Layout, scale: f32, look: Look, palette: &Palette) -> Vec<Label> {
    let mut out = Vec::new();
    for b in &layout.blocks {
        let (w, h) = (b.rect.w / scale, b.rect.h / scale);
        if w < 44.0 || h < 17.0 {
            continue;
        }
        let struck = is_gone(disk, b);
        let ink = if struck { palette.quiet } else { theme::ink_on(fill(disk, layout, b, look, palette)) };
        let mut add = |dx: f32,
                       dy: f32,
                       width: f32,
                       text: String,
                       style: (FontId, bool),
                       color: Color32,
                       right: bool| {
            out.push(Label {
                x: b.rect.x + dx * scale,
                y: b.rect.y + dy * scale,
                width,
                text,
                style,
                color,
                right,
            });
        };
        if let What::Folder { inner, header } = b.what {
            if header == 0.0 {
                continue;
            }
            let height = header / scale;
            let (size, small, pad): (f32, f32, f32) = match height {
                31.0.. => (18.0, 14.0, 9.0),
                23.0.. => (13.5, 12.0, 7.0),
                _ => (11.0, 11.0, 5.0),
            };
            // About how wide the size is.
            let bytes = size_text(disk.bytes(b.node));
            let bytes_width = bytes.len() as f32 * small * 0.6;
            let room = w - 2.0 * pad;
            let mut name = if inner == b.node { disk.name(inner) } else { chain(disk, b.node, inner) };
            let smallest = if size > 14.0 { 13.5 } else { size };
            let fits = |name: &str, width: f32| width / (name.chars().count() as f32 * 0.57);
            if inner != b.node && fits(&name, room) < smallest {
                name = format!("… › {}", disk.name(inner));
            }
            // The name goes before the size, unless it has to be cut anyway.
            let beside = room - bytes_width - 8.0;
            let cut = fits(&name, room) < smallest;
            let show = room > bytes_width * 2.2 && (cut || fits(&name, beside) >= smallest);
            let width = if show { beside } else { room };
            // A long name in slightly smaller letters says more than a cut one.
            let fits = |name: &str| fits(name, width);
            let size = (size.min(fits(&name).max(smallest)) * 2.0).floor() / 2.0;
            add(pad, height / 2.0, width, name, (theme::strong(size), false), palette.text, false);
            if show {
                add(
                    w - pad,
                    height / 2.0,
                    bytes_width * 1.5,
                    bytes,
                    (theme::regular(small), false),
                    palette.quiet,
                    true,
                );
            }
            continue;
        }
        let (name, bytes) = match b.what {
            What::Smaller { count, bytes, .. } => (smaller_items(count, bytes), bytes),
            _ => (disk.name(b.node), disk.bytes_then(b.node)),
        };
        if w < if matches!(b.what, What::Smaller { .. }) { 110.0 } else { 58.0 } {
            continue;
        }
        let large = w >= 200.0 && h >= 90.0;
        let (size, pad, line): (f32, f32, f32) = if large { (15.0, 9.0, 20.0) } else { (11.5, 5.0, 15.0) };
        let font = if large { theme::strong(size) } else { theme::regular(size) };
        let top = pad.min((h - line) / 2.0) + line / 2.0;
        let was = disk.was(b.node).filter(|_| b.what == What::Item);
        add(pad, top, w - 2.0 * pad, name, (font, was.is_some()), ink, false);
        if h >= pad + 2.0 * line && (bytes > 0 || was.is_some()) {
            let below = if large { 13.0 } else { 11.0 };
            let size = size_text(bytes);
            let fits = |t: &str| t.len() as f32 * below * 0.55 <= w - 2.0 * pad;
            let fate = was.map(|w| Some(disk::fate(w)).filter(|f| fits(f)).unwrap_or(disk::fate_in_short(w)));
            let texts = match fate {
                None => vec![size],
                Some(fate) if fits(&format!("{fate}, {size}")) => vec![format!("{fate}, {size}")],
                Some(fate) => vec![fate.to_owned(), size],
            };
            let lines = ((h - pad - line) / line) as usize;
            for (i, text) in texts.into_iter().filter(|t| fits(t)).take(lines).enumerate() {
                let y = top + line * (i + 1) as f32;
                add(pad, y, w - 2.0 * pad, text, (theme::regular(below), false), ink, false);
            }
        }
    }
    out
}

/// What a block for everything that is too small on its own says.
fn smaller_items(count: u32, bytes: u64) -> String {
    let items = if count == 1 { "item" } else { "items" };
    let kind = if bytes == 0 { "deleted" } else { "smaller" };
    format!("{} {kind} {items}", count_text(count.into()))
}

/// `Users › Anna` for folders that share a frame.
fn chain(disk: &Disk, from: u32, to: u32) -> String {
    let path = disk.ancestors(to);
    let start = path.iter().position(|&n| n == from).unwrap_or(0);
    path[start..].iter().map(|&n| disk.name(n)).collect::<Vec<_>>().join(" › ")
}

pub fn percent(part: u64, whole: u64) -> String {
    let p = part as f64 * 100.0 / whole.max(1) as f64;
    match p {
        0.0 => "0%".into(),
        ..0.1 => "under 0.1%".into(),
        ..9.95 => format!("{p:.1}%"),
        _ => format!("{p:.0}%"),
    }
}

fn tooltip(ui: &mut Ui, disk: &Disk, location: u32, b: &Block) {
    let palette = theme::palette(ui.visuals().dark_mode);
    let line = |ui: &mut Ui, text: String, quiet: bool| {
        let color = if quiet { palette.quiet } else { palette.text };
        ui.label(egui::RichText::new(text).color(color));
    };
    ui.set_max_width(420.0);
    ui.spacing_mut().item_spacing.y = 3.0;
    let place = disk.name(location);
    if let What::Smaller { count, bytes, .. } = b.what {
        ui.label(egui::RichText::new(smaller_items(count, bytes)).font(theme::strong(13.0)));
        if bytes > 0 {
            let share = percent(bytes, disk.bytes(location));
            line(ui, format!("{} together, {share} of {place}", size_text(bytes)), false);
        }
        line(ui, format!("In {}. Double-click to look closer.", disk.path(b.node)), true);
        return;
    }
    let node = if let What::Folder { inner, .. } = b.what { inner } else { b.node };
    let bytes = disk.bytes(node);
    if let Some(was) = disk.was(node) {
        let name = egui::RichText::new(disk.name(node)).font(theme::strong(13.0));
        ui.label(name.color(palette.quiet).strikethrough());
        line(ui, disk::fate_in_full(was), false);
        if was.folder {
            line(ui, format!("It had {} files", count_text(was.files.into())), false);
        }
        line(ui, disk.path(node), true);
        return;
    }
    ui.label(egui::RichText::new(disk.name(node)).font(theme::strong(13.0)));
    line(ui, format!("{}, {} of {place}", size_text(bytes), percent(bytes, disk.bytes(location))), false);
    if disk.bytes_gone(node) > 0 {
        line(ui, format!("Deleted from it: {}", size_text(disk.bytes_gone(node))), false);
    }
    if disk.is_folder(node) {
        let files = u64::from(disk.files(node));
        line(
            ui,
            format!(
                "{} files, mostly {}",
                count_text(files),
                Kind::from_index(disk::largest(&disk.by_kind(node)) as u8).label().to_lowercase()
            ),
            false,
        );
    } else if let Some(date) = disk::date_text(disk.tree.modified[node as usize]) {
        line(ui, format!("Changed {date}"), false);
    }
    line(ui, disk.path(node), true);
}

/// Text aligned within a box, used by the lists.
pub fn text_at(painter: &egui::Painter, pos: Pos2, align: Align2, galley: Arc<egui::Galley>, color: Color32) {
    let rect = align.anchor_size(pos, galley.size());
    painter.galley(rect.min, galley, color);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cargo test --release -p files-explorer -- --ignored --nocapture resizing`
    #[test]
    #[ignore = "prints how long a frame takes while resizing with three million files"]
    fn resizing() {
        let disk = crate::synthetic::disk(3_000_000);
        let view = View::new(disk.tree.root);
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut map = Treemap::default();
        let mut frame = |width: f32| {
            let area = egui::Rect::from_min_size(Pos2::ZERO, vec2(width, 2160.0) / 1.5);
            let mut input = egui::RawInput { screen_rect: Some(area), ..Default::default() };
            input.viewports.entry(input.viewport_id).or_default().native_pixels_per_point = Some(1.5);
            let start = Instant::now();
            let out = ctx.run_ui(input, |ui| {
                map.ui(ui, &disk, &view, None);
            });
            ctx.tessellate(out.shapes, out.pixels_per_point);
            start.elapsed().as_secs_f32() * 1000.0
        };
        frame(2800.0);
        println!("first frame {:.1} ms", frame(2800.0 - 1.0));
        let mut times: Vec<f32> = (0..300).map(|i| frame(2450.0 + 350.0 * (i as f32 / 20.0).cos())).collect();
        times.sort_by(f32::total_cmp);
        println!("typical {:.1} ms, 99% within {:.1} ms, {} blocks", times[150], times[297], map.blocks);
    }
}
