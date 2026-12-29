//! Prototype for milestone 0: does egui look and feel good enough?
//!
//! Shows a made-up drive with three million files, or a real one.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod disk;
mod gpu;
mod kinds;
mod layout;
mod measure;
mod summary;
mod synthetic;
mod theme;
mod tree;
mod treemap;

use disk::{Disk, count_text};
use eframe::egui::{self, Align, CentralPanel, Frame, Key, Layout, Margin, Panel, RichText, Ui, pos2, vec2};
use measure::Measure;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Instant, SystemTime};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ColorBy {
    Type,
    Age,
    Folder,
}

/// What all panes share.
pub struct View {
    pub location: u32,
    pub selected: Option<u32>,
    pub color_by: ColorBy,
    pub highlight: Option<usize>,
}

#[derive(Clone, Copy)]
pub enum Action {
    Select(u32),
    Go(u32),
    Out,
}

/// The next folder up, skipping those that hold nothing but this one.
pub fn outwards(disk: &Disk, location: u32) -> Option<u32> {
    let mut at = disk.tree.parent[location as usize];
    while at != fx_index::NONE {
        if layout::follow(disk, at) == at || disk.tree.parent[at as usize] == fx_index::NONE {
            return Some(at);
        }
        at = disk.tree.parent[at as usize];
    }
    None
}

#[derive(Clone)]
enum Source {
    MadeUp(u32),
    Drive(String),
}

struct Loaded {
    disk: Disk,
    note: String,
}

struct Window {
    disk: Disk,
    note: String,
    view: View,
    tree: tree::Tree,
    treemap: treemap::Treemap,
    summary: summary::Summary,
}

struct App {
    loading: Option<(Source, Receiver<Result<Loaded, String>>)>,
    problem: Option<String>,
    window: Option<Window>,
    measure: Option<Measure>,
    report: Option<measure::Report>,
    /// Start the smoothness test by itself, write the result to a file and quit.
    test: bool,
    gpu: String,
}

fn load(source: &Source) -> Result<Loaded, String> {
    let start = Instant::now();
    match source {
        Source::MadeUp(files) => Ok(Loaded {
            disk: synthetic::disk(*files),
            note: "Made-up drive, for trying out the design".into(),
        }),
        Source::Drive(name) => {
            let failed = |e: std::io::Error| {
                if e.kind() == std::io::ErrorKind::PermissionDenied {
                    format!(
                        "Windows only lets administrators read {name} directly. Use 'Scan drive C:' and choose Yes."
                    )
                } else {
                    format!("Could not read {name}: {e}")
                }
            };
            let source = fx_volume::Source::new(name);
            let mft = fx_volume::mft::Mft::open(&source).map_err(failed)?;
            let cores = std::thread::available_parallelism().map_or(4, usize::from);
            let options =
                fx_volume::mft::Options { readers: 4, parsers: cores, chunk: 1 << 20, skip_unused: true };
            let scan = mft.scan(options).map_err(failed)?;
            let tree = fx_index::Tree::build(scan.batches);
            // FILETIME counts from 1601 in steps of 100 ns.
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
            let now = (now.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
            let mut disk = Disk::new(name.clone(), tree, now);
            if disk.tree.is_empty() || disk.tree.root == fx_index::NONE {
                return Err(format!("{name} has no root folder. Is it an NTFS drive?"));
            }
            disk.capacity = mft.used_bytes().ok().map(|used| (mft.geometry.volume_bytes(), used));
            Ok(Loaded { disk, note: format!("Scanned in {:.2} s", start.elapsed().as_secs_f32()) })
        }
    }
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, source: Source, test: bool) -> Self {
        theme::apply(&cc.egui_ctx);
        let mut gpu = "unknown graphics".to_owned();
        if let Some(state) = &cc.wgpu_render_state {
            gpu::init(state);
            let info = state.adapter.get_info();
            gpu = format!("{} ({:?})", info.name, info.backend);
        }
        let mut app =
            App { loading: None, problem: None, window: None, measure: None, report: None, test, gpu };
        app.start(&cc.egui_ctx, source);
        app
    }

    fn start(&mut self, ctx: &egui::Context, source: Source) {
        let (send, receive) = channel();
        let (ctx, job) = (ctx.clone(), source.clone());
        std::thread::spawn(move || {
            let _ = send.send(load(&job));
            ctx.request_repaint();
        });
        self.loading = Some((source, receive));
    }

    fn receive(&mut self) {
        let Some((_, receive)) = &self.loading else { return };
        let Ok(result) = receive.try_recv() else { return };
        self.loading = None;
        match result {
            Ok(Loaded { disk, note }) => {
                let root = disk.tree.root;
                let view = View { location: root, selected: None, color_by: ColorBy::Type, highlight: None };
                let tree = tree::Tree::new(&disk);
                let summary = summary::Summary::new(&disk, root);
                self.window = Some(Window { disk, note, view, tree, treemap: Default::default(), summary });
                if self.test {
                    self.start_test();
                }
            }
            Err(problem) => self.problem = Some(problem),
        }
    }

    fn start_test(&mut self) {
        if let Some(w) = &mut self.window {
            w.tree.expand(&w.disk, scroll_test_folders(&w.disk));
            self.measure = Some(Measure::new());
        }
    }

    fn setting(&self, ctx: &egui::Context) -> String {
        let size = ctx.content_rect().size() * ctx.pixels_per_point();
        let items = self.window.as_ref().map_or(0, |w| w.disk.tree.len() as u64);
        format!("{}, {} x {} pixels, {} files and folders", self.gpu, size.x, size.y, count_text(items))
    }

    fn top(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            if let Some(w) = &mut self.window {
                w.breadcrumbs(ui);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let dark = ui.visuals().dark_mode;
                if ui.button(if dark { "Light" } else { "Dark" }).clicked() {
                    ui.ctx().set_theme(if dark { egui::Theme::Light } else { egui::Theme::Dark });
                    let frame = if dark { egui::SystemTheme::Light } else { egui::SystemTheme::Dark };
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::SetTheme(frame));
                }
                if cfg!(windows) && ui.button("Scan drive C:").clicked() {
                    self.scan_drive(ui.ctx());
                }
            });
        });
    }

    #[cfg(windows)]
    fn scan_drive(&mut self, ctx: &egui::Context) {
        // Declining the prompt leaves everything as it was.
        if fx_volume::win::run_as_admin("C:").is_ok() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    #[cfg(not(windows))]
    fn scan_drive(&mut self, _: &egui::Context) {}

    fn status(&mut self, ui: &mut Ui, work: Option<f32>) {
        let quiet = theme::palette(ui.visuals().dark_mode).quiet;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            let text = |s: String| RichText::new(s).font(theme::regular(12.0)).color(quiet);
            if let Some(w) = &self.window {
                ui.label(text(format!("{} files and folders", count_text(w.disk.tree.len() as u64))));
                ui.label(text(w.note.clone()));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(m) = &self.measure {
                    ui.label(text(format!("{}, please wait", m.progress())));
                } else if self.window.is_some() {
                    let button =
                        egui::Button::new(RichText::new("Test smoothness").font(theme::regular(12.0)));
                    let hint = "Zooms, scrolls and resizes by itself for 16 seconds and times every frame.";
                    if ui.add(button).on_hover_text(hint).clicked() {
                        self.start_test();
                    }
                }
                if let (Some(work), Some(w)) = (work, &self.window) {
                    ui.label(text(format!("Last frame took {:.1} ms", work * 1000.0))).on_hover_text(
                        format!(
                            "{} blocks, arranged in {:.1} ms",
                            count_text(w.treemap.blocks as u64),
                            w.treemap.layout_time.as_secs_f32() * 1000.0
                        ),
                    );
                }
            });
        });
    }

    fn results(&mut self, ctx: &egui::Context) {
        let Some(report) = &self.report else { return };
        let mut open = true;
        let mut close = false;
        egui::Window::new("Milliseconds between frames")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                egui::Grid::new("results").spacing(vec2(24.0, 6.0)).show(ui, |ui| {
                    for c in measure::Report::COLUMNS {
                        ui.label(RichText::new(c).weak());
                    }
                    ui.end_row();
                    for (name, frames, values) in &report.rows {
                        ui.label(*name);
                        ui.label(frames.to_string());
                        for v in values {
                            ui.label(format!("{v:.1}"));
                        }
                        ui.end_row();
                    }
                });
                ui.add_space(8.0);
                ui.label(RichText::new("At 60 Hz the target is 99% within 16.7 ms.").weak());
                ui.add_space(8.0);
                if ui.button("Copy results").clicked() {
                    ctx.copy_text(report.text());
                    close = true;
                }
            });
        if !open || close {
            self.report = None;
        }
    }
}

impl Window {
    fn act(&mut self, action: Action) {
        match action {
            Action::Select(node) => self.view.selected = Some(node),
            Action::Go(node) if self.disk.is_folder(node) => {
                if node != self.view.location {
                    self.view.location = node;
                    if self.view.color_by == ColorBy::Folder {
                        self.view.highlight = None;
                    }
                    self.view.selected = (node != self.disk.tree.root).then_some(node);
                    self.tree.expand(&self.disk, self.disk.ancestors(node));
                }
            }
            Action::Go(_) => {}
            Action::Out => {
                if let Some(node) = outwards(&self.disk, self.view.location) {
                    let from = self.view.location;
                    self.act(Action::Go(node));
                    self.view.selected = Some(from);
                }
            }
        }
    }

    fn breadcrumbs(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.x = 2.0;
        let palette = theme::palette(ui.visuals().dark_mode);
        let path = self.disk.ancestors(self.view.location);
        let mut go = None;
        for (i, &node) in path.iter().enumerate() {
            if i > 0 {
                ui.label(RichText::new("›").color(palette.quiet));
            }
            let last = i + 1 == path.len();
            let font = if last { theme::strong(14.0) } else { theme::regular(14.0) };
            let text = RichText::new(self.disk.name(node)).font(font).color(palette.text);
            if ui.add(egui::Button::new(text).frame_when_inactive(false)).clicked() && !last {
                go = Some(node);
            }
        }
        if let Some(node) = go {
            self.act(Action::Go(node));
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.receive();
        let work = frame.info().cpu_usage;
        let ctx = ui.ctx().clone();
        let mut drive = measure::Drive::default();
        if let (Some(m), Some(w)) = (&mut self.measure, &mut self.window) {
            match m.step(work.unwrap_or(0.0), &w.disk, w.view.location, w.tree.row_count()) {
                Some(d) => drive = d,
                None => {
                    let report = self.measure.take().expect("checked").report(self.setting(&ctx));
                    if self.test {
                        let _ = std::fs::write("fxmap-test.txt", report.text());
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    self.report = Some(report);
                }
            }
            ctx.request_repaint();
        }
        if let (Some(w), Some(node)) = (&mut self.window, drive.go) {
            w.act(Action::Go(node));
        }
        let palette = theme::palette(ui.visuals().dark_mode);
        let bare = Frame::new().fill(palette.window);
        Panel::top("top")
            .exact_size(48.0)
            .frame(bare.inner_margin(Margin::symmetric(8, 0)))
            .show(ui, |ui| self.top(ui));
        Panel::bottom("status")
            .exact_size(30.0)
            .frame(bare.inner_margin(Margin::symmetric(12, 0)))
            .show(ui, |ui| self.status(ui, work));
        let Some(w) = &mut self.window else {
            CentralPanel::default().frame(bare).show(ui, |ui| {
                ui.centered_and_justified(|ui| {
                    let text = match (&self.problem, &self.loading) {
                        (Some(problem), _) => problem.clone(),
                        (_, Some((Source::Drive(name), _))) => format!("Reading {name}"),
                        _ => "Making up three million files".to_owned(),
                    };
                    ui.label(RichText::new(text).font(theme::regular(14.0)));
                });
            });
            return;
        };
        let mut action = None;
        let total = ui.available_width();
        Panel::left("folders")
            .default_size((total * 0.27).clamp(300.0, 460.0))
            .size_range(240.0..=760.0)
            .frame(bare)
            .show(ui, |ui| action = w.tree.ui(ui, &w.disk, &w.view, drive.scroll));
        Panel::right("summary").default_size(296.0).size_range(240.0..=460.0).frame(bare).show(ui, |ui| {
            action = w.summary.ui(ui, &w.disk, &mut w.view).or(action.take());
        });
        CentralPanel::default().frame(Frame::new().fill(palette.ground)).show(ui, |ui| {
            let mut area = ui.available_rect_before_wrap();
            if let Some(width) = drive.width {
                area.set_width(area.width() * width);
            }
            let pointer = drive
                .pointer
                .map(|(x, y)| pos2(area.left() + area.width() * x, area.top() + area.height() * y));
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(area));
            action = w.treemap.ui(&mut ui, &w.disk, &w.view, pointer).or(action.take());
        });
        let out = ctx.input(|i| {
            i.key_pressed(Key::Backspace) || i.pointer.button_pressed(egui::PointerButton::Extra1)
        });
        if out {
            action = Some(Action::Out);
        }
        if let Some(action) = action {
            w.act(action);
            // The panes drew the old state.
            ctx.request_repaint();
        }
        self.results(&ctx);
    }
}

/// Enough open folders to have tens of thousands of rows to scroll through.
fn scroll_test_folders(disk: &Disk) -> Vec<u32> {
    let big = |&n: &u32| disk.tree.files[n as usize] > 200;
    let mut folders = disk.tree.folders_from_root();
    folders.truncate(20_000);
    folders.retain(big);
    folders
}

fn main() -> eframe::Result {
    let mut source = Source::MadeUp(3_000_000);
    let (mut test, mut theme) = (false, None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--test" => test = true,
            "--dark" => theme = Some(egui::Theme::Dark),
            "--light" => theme = Some(egui::Theme::Light),
            "--files" => {
                source = Source::MadeUp(args.next().and_then(|n| n.parse().ok()).unwrap_or(3_000_000))
            }
            _ => source = Source::Drive(arg),
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Files Explorer prototype")
            .with_inner_size([1440.0, 860.0])
            .with_min_inner_size([900.0, 520.0]),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "fxmap",
        options,
        Box::new(move |cc| {
            if let Some(theme) = theme {
                cc.egui_ctx.set_theme(theme);
            }
            Ok(Box::new(App::new(cc, source, test)))
        }),
    )
}
