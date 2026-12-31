//! Files Explorer: what takes up space on a drive.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
#[cfg(windows)]
mod check;
mod cleanup;
mod date;
mod disk;
mod export;
mod follow;
mod gpu;
mod graphics;
mod keys;
mod kinds;
mod later;
mod layout;
#[cfg(target_os = "macos")]
mod mac;
mod measure;
mod pace;
mod past;
mod query;
mod scan;
mod search;
mod settings;
mod start;
mod stored;
mod summary;
mod synthetic;
mod theme;
mod timeline;
mod tree;
mod treemap;
mod update;
mod views;
mod window;
mod words;

use actions::Actions;
use disk::{Disk, count_text, size_text};
use eframe::egui::{self, Align, CentralPanel, Frame, Key, Layout, Margin, Panel, RichText, Ui, pos2, vec2};
use eframe::wgpu;
use export::Export;
use follow::State;
use fx_shell::Contrast;
use graphics::{Launch, Step};
use measure::Measure;
use scan::{Access, Event, Found, How, Job, Target, Why};
use settings::{Change, Settings};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(not(target_os = "macos"))]
use std::sync::mpsc::channel;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime};
use stored::Store;
use update::Updates;
use views::Pane;
use window::{Action, ColorBy, View, Window, outwards};
use words::{AGAIN, BIN, DRIVES};

const NAME: &str = "Files Explorer";
/// Of the window, when the screen is large enough.
const SIZE: [f32; 2] = [1440.0, 860.0];
/// How many scanned folders to keep in memory. Drives are all kept.
const FOLDERS_KEPT: usize = 3;
/// "Changes" needs drives that are kept, and "Clean up" only knows Windows. The
/// tests of the panes are the same everywhere.
const HAS_ALL_VIEWS: bool = cfg!(any(test, not(target_os = "macos")));

/// What the command line asks for.
#[derive(Default, Clone)]
struct Arguments {
    open: Option<Target>,
    problem: Option<String>,
    /// Shows made-up drives, with so many files on the first.
    made_up: Option<u32>,
    /// Start the smoothness test by itself, write the result to a file and quit.
    test: bool,
    /// Write down where the time goes until the window shows, and quit.
    time_start: bool,
    theme: Option<egui::Theme>,
    /// Look as if Windows had a contrast theme.
    contrast: bool,
    /// An installer has just put this version in the place of an older one.
    updated: bool,
    /// Act as if there were a newer version.
    try_update: bool,
    /// Save what is found here, without opening a window.
    csv: Option<PathBuf>,
    /// Only what this finds, as in the search box.
    find: Option<String>,
}

/// The contrast theme that is called Night sky.
const NIGHT_SKY: Contrast = Contrast { window: [0; 3], text: [255; 3], selected: [0xd6, 0xb4, 0xfd] };
/// How often to ask Windows for its contrast theme. Without frames, not at all.
const LOOK_AGAIN: Duration = Duration::from_millis(250);

struct App {
    access: Arc<Access>,
    actions: Actions,
    drives: start::Drives,
    store: Option<Store>,
    settings: Settings,
    /// Light or dark, as set or as asked for with an argument.
    colours: egui::ThemePreference,
    /// Goes before them.
    contrast: Option<Contrast>,
    looked: Option<Instant>,
    try_contrast: bool,
    updates: Updates,
    /// Whether to look for updates at all. A test does not.
    can_look: bool,
    /// The page to change the settings, in front of everything else.
    settings_page: Option<settings::Page>,
    windows: Vec<Window>,
    /// What is on the screen. Nothing means the start page.
    showing: Option<Target>,
    job: Option<Job>,
    problem: Option<(Target, String)>,
    /// The dialog to choose a folder is open.
    picking: Option<Receiver<Option<PathBuf>>>,
    /// The user wants a table of what is shown.
    wants_table: bool,
    export: Option<Export>,
    /// Something typed or dropped that cannot be opened.
    complaint: Option<String>,
    title: String,
    measure: Option<Measure>,
    report: Option<measure::Report>,
    test: bool,
    time_start: bool,
    frame_times: bool,
    launch: Arc<Launch>,
    gpu: String,
}

/// What a button above the panes asks for.
#[derive(Clone, Copy)]
enum Wish {
    Stop,
    ScanAgain,
    /// Ask for administrator rights once more, and scan again.
    AskAgain,
    /// Let the user give the app Full Disk Access.
    #[cfg(target_os = "macos")]
    Settings,
    Hide,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, arguments: Arguments, launch: Arc<Launch>) -> Self {
        launch.reached(Step::SetUp);
        theme::apply(&cc.egui_ctx);
        let store = Store::new();
        let settings = Settings::load(store.as_ref().map(Store::folder));
        settings.apply_sizes();
        // The frame of the window follows by itself.
        let colours = arguments.theme.map_or(settings.colours, Into::into);
        cc.egui_ctx.set_theme(colours);
        let mut gpu = "unknown graphics".to_owned();
        if let Some(state) = &cc.wgpu_render_state {
            gpu::init(state);
            let info = state.adapter.get_info();
            gpu = format!("{} ({:?})", info.name, info.backend);
        }
        let mut updates = Updates::new(store.as_ref().map(Store::folder));
        if arguments.try_update {
            updates.pretend();
        }
        let mut actions = Actions::default();
        if arguments.updated {
            actions
                .tell(concat!("Files Explorer is now version ", env!("CARGO_PKG_VERSION"), ".").to_owned());
        }
        launch.reached(Step::Ready);
        let handle = window_handle(cc);
        graphics::set_icon(handle);
        graphics::close_when_asked(handle);
        let mut app = App {
            access: Access::new(handle),
            actions,
            drives: start::Drives::new(arguments.made_up),
            store,
            settings,
            colours,
            contrast: None,
            looked: None,
            try_contrast: arguments.contrast,
            updates,
            can_look: cfg!(windows) && !(arguments.test || arguments.time_start || arguments.try_update),
            settings_page: None,
            windows: Vec::new(),
            showing: None,
            job: None,
            problem: None,
            picking: None,
            wants_table: false,
            export: None,
            complaint: arguments.problem,
            title: String::new(),
            measure: None,
            report: None,
            test: arguments.test,
            time_start: arguments.time_start,
            frame_times: false,
            launch,
            gpu,
        };
        app.follow_theme(&cc.egui_ctx);
        app.access.may_ask(settings.ask);
        if let Some(target) = arguments.open {
            app.open(&cc.egui_ctx, target);
        }
        app
    }

    fn window(&self) -> Option<&Window> {
        self.windows.iter().find(|w| Some(&w.target) == self.showing.as_ref())
    }

    fn window_mut(&mut self) -> Option<&mut Window> {
        self.windows.iter_mut().find(|w| Some(&w.target) == self.showing.as_ref())
    }

    /// Shows a drive or folder, and scans it only if that is necessary.
    fn open(&mut self, ctx: &egui::Context, target: Target) {
        self.complaint = None;
        self.settings_page = None;
        if let Target::Folder(path) = &target
            && let Some((letter, names)) = scan::below_drive(path)
        {
            let drive = Target::Drive(letter);
            let whole = self.windows.iter_mut().find(|w| w.target == drive && w.complete);
            if let Some((w, node)) = whole.and_then(|w| w.find(&names).map(|node| (w, node))) {
                w.act(Action::Go(node));
                self.showing = Some(drive);
                return;
            }
        }
        #[cfg(target_os = "macos")]
        if let Target::Folder(path) = &target {
            let whole = |w: &&mut Window| w.complete && mac::below(&w.target, path).is_some();
            if let Some(w) = self.windows.iter_mut().find(whole)
                && let Some(node) = mac::below(&w.target, path).and_then(|names| w.find(&names))
            {
                w.act(Action::Go(node));
                self.showing = Some(w.target.clone());
                return;
            }
        }
        self.showing = Some(target.clone());
        let known = self.window().is_some() || self.job.as_ref().is_some_and(|j| j.target == target);
        if !known {
            self.scan(ctx, target, false);
        }
    }

    fn open_path(&mut self, ctx: &egui::Context, path: &Path) {
        match Target::from_path(path) {
            Ok(target) => self.open(ctx, target),
            Err(e) => {
                self.settings_page = None;
                self.complaint = Some(format!("{} cannot be opened: {e}", path.display()));
            }
        }
    }

    fn open_settings(&mut self) {
        self.measure = None;
        self.settings_page = Some(settings::Page::new(self.store.as_ref(), None));
    }

    fn change(&mut self, ctx: &egui::Context, change: Change) {
        let mut problem = None;
        match change {
            Change::To(new) => {
                let old = std::mem::replace(&mut self.settings, new);
                if old.colours != new.colours {
                    self.colours = new.colours;
                    if self.contrast.is_none() {
                        ctx.set_theme(new.colours);
                    }
                }
                if old.ask != new.ask {
                    self.access.may_ask(new.ask);
                }
                if old.decimal != new.decimal {
                    new.apply_sizes();
                    // The same words now mean something else, for example over 1 GB.
                    for w in &mut self.windows {
                        w.search_for(w.search.text().to_owned(), ctx);
                    }
                }
                if let Err(e) = new.save(self.store.as_ref().map(Store::folder)) {
                    problem = Some(format!(
                        "This lasts only until the app is closed, as it could not be kept: {e}"
                    ));
                }
            }
            Change::Remember(on) => {
                let Some(store) = &self.store else { return };
                if let Err(e) = store.turn(on) {
                    problem = Some(format!("This could not be changed: {e}"));
                }
                self.windows.iter_mut().for_each(|w| w.kept = None);
                self.drives.refresh();
            }
            Change::Look => self.updates.look(ctx),
            Change::Update => self.update_app(ctx),
            Change::WhatIsNew => self.actions.browse(ctx, self.updates.version().page()),
            Change::Source => self.actions.browse(ctx, env!("CARGO_PKG_REPOSITORY").to_owned()),
        }
        self.settings_page = Some(settings::Page::new(self.store.as_ref(), problem));
    }

    /// Changes to the newer version of the app.
    fn update_app(&mut self, ctx: &egui::Context) {
        if let Some(page) = self.updates.accept(ctx) {
            self.actions.browse(ctx, page);
        }
    }

    /// Stops the scan that is running, if any. What was kept from an earlier
    /// time will do, unless `again` is set.
    fn scan(&mut self, ctx: &egui::Context, target: Target, again: bool) {
        self.problem = None;
        let ctx = ctx.clone();
        self.job = Some(Job::start(target, again, self.access.clone(), move || ctx.request_repaint()));
    }

    /// Reads a drive again if following it is not enough.
    fn catch_up(&mut self, ctx: &egui::Context) {
        if self.job.is_none()
            && let Some(w) = self.windows.iter_mut().find_map(|w| w.has_to_be_read_again().then_some(w))
        {
            let target = w.target.clone();
            self.scan(ctx, target, true);
            if let Some(job) = &mut self.job {
                job.by_itself = true;
            }
        }
    }

    fn receive(&mut self) {
        while let Some((event, job)) = self.job.as_ref().and_then(|j| Some((j.event()?, j))) {
            let (target, by_itself) = (job.target.clone(), job.by_itself);
            if !matches!(event, Event::SoFar(_)) {
                self.job = None;
            }
            match event {
                Event::SoFar(found) => self.place(target, *found, by_itself),
                Event::Done(found) => {
                    self.place(target, *found, by_itself);
                    if self.test {
                        self.start_test();
                    }
                }
                Event::Failed(why) => self.problem = Some((target, why)),
                Event::Stopped => {
                    if self.window().is_none() {
                        self.showing = None;
                    }
                }
            }
        }
    }

    /// What is deleted stays visible until the user wants another scan, so it
    /// has to outlast one that comes `by_itself`.
    fn place(&mut self, target: Target, found: Found, by_itself: bool) {
        let old = self.windows.iter().position(|w| w.target == target);
        // Rather all of an earlier scan than a part of this one.
        if !found.complete && old.is_some_and(|i| self.windows[i].complete) {
            return;
        }
        let mut new = Window::new(target, found);
        if let Some(i) = old {
            if by_itself {
                new.carry_over(&self.windows[i]);
            }
            new.continue_from(&self.windows[i]);
            self.windows[i] = new;
            return;
        }
        self.windows.push(new);
        let folders = |w: &Window| matches!(w.target, Target::Folder(_));
        if self.windows.iter().filter(|w| folders(w)).count() > FOLDERS_KEPT
            && let Some(oldest) = self.windows.iter().position(folders)
        {
            self.windows.remove(oldest);
        }
    }

    fn start_test(&mut self) {
        if let Some(w) = self.window_mut() {
            w.tree.expand(&w.disk, scroll_test_folders(&w.disk));
            self.measure = Some(Measure::new());
        }
    }

    fn top(&mut self, ui: &mut Ui) {
        let palette = theme::palette(ui.visuals().dark_mode);
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let total = ui.available_width();
            let search = (total * 0.3).clamp(220.0, 420.0);
            if self.settings_page.is_some() {
                let text = RichText::new("Back").font(theme::regular(14.0));
                let button = egui::Button::new(text).frame_when_inactive(false);
                if ui.add(button).on_hover_text("Esc").clicked() {
                    self.settings_page = None;
                }
                return;
            }
            if self.showing.is_some() {
                let text = RichText::new(DRIVES).font(theme::regular(14.0));
                if ui.add(egui::Button::new(text).frame_when_inactive(false)).clicked() {
                    self.showing = None;
                    self.drives.refresh();
                }
                // The rest is for the buttons on the right.
                let others = if self.updates.offer().is_some() { 460.0 } else { 330.0 };
                if let Some(w) = self.window_mut() {
                    w.breadcrumbs(ui, total - search - others);
                }
            }
            keys::at_right(ui, "top", |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if let Some(m) = &self.measure {
                    ui.label(format!("{}, please wait", m.progress()));
                } else if let Some(w) = self.window_mut() {
                    let typed = w.search.ui(ui, search);
                    if let Some(text) = w.search.menu(ui).or(typed) {
                        w.search_for(text, ui.ctx());
                    }
                }
                if self.job.is_none() && self.window().is_some() {
                    let again = ui.button("Scan again").on_hover_text(AGAIN);
                    if again.clicked() {
                        self.scan_again(ui.ctx());
                    }
                }
                if let Some(offer) = self.updates.offer().filter(|_| self.measure.is_none()) {
                    // The installer closes the app, so nothing may be on its way.
                    let ready = offer.ready && !self.actions.is_moving() && self.export.is_none();
                    let fill = theme::mix(palette.window, palette.accent, 0.3);
                    let button = egui::Button::new(offer.text).fill(fill);
                    if ui.add_enabled(ready, button).on_hover_text(offer.hint).clicked() {
                        self.update_app(ui.ctx());
                    }
                }
                ui.menu_button("More", |ui| self.more(ui));
            });
        });
    }

    fn more(&mut self, ui: &mut Ui) {
        ui.set_min_width(180.0);
        if keys::menu_entry(ui, true, "Settings", words::SETTINGS).clicked() {
            self.open_settings();
            // By itself the menu closes only for the mouse.
            ui.close();
        }
        if self.window().is_some() {
            let entry = keys::menu_entry(ui, self.export.is_none(), "Save as CSV", words::SAVE);
            let hint = "The open folder with everything in it, for Excel or a script. With a search, only what \
                        it finds.";
            if entry.on_hover_text(hint).clicked() {
                self.wants_table = true;
                ui.close();
            }
        }
        ui.checkbox(&mut self.frame_times, "Show frame times");
        if self.window().is_some() && self.measure.is_none() {
            let hint = "Zooms, scrolls and resizes by itself for 16 seconds and times every frame.";
            if ui.button("Test smoothness").on_hover_text(hint).clicked() {
                self.start_test();
                ui.close();
            }
        }
    }

    fn scan_again(&mut self, ctx: &egui::Context) {
        if let Some(target) = self.showing.clone() {
            self.scan(ctx, target, true);
        }
    }

    /// What there is to say about the scan on the screen, above the panes.
    fn notice(&self, ui: &mut Ui) -> Option<Wish> {
        let palette = theme::palette(ui.visuals().dark_mode);
        let mut wish = None;
        ui.horizontal_centered(|ui| {
            let say = |ui: &mut Ui, text: &str| {
                let text = RichText::new(text).font(theme::regular(13.0)).color(palette.text);
                keys::announce(&ui.label(text));
            };
            let buttons = |ui: &mut Ui, all: &[(&str, Wish)]| {
                keys::at_right(ui, "wishes", |ui| {
                    all.iter().filter(|(text, _)| ui.button(*text).clicked()).map(|b| b.1).last()
                })
            };
            if let Some((_, why)) = self.problem.as_ref().filter(|(t, _)| Some(t) == self.showing.as_ref()) {
                say(ui, &format!("It could not be read again, so this is the earlier scan. {why}"));
                wish = buttons(ui, &[("Try again", Wish::ScanAgain), ("Hide", Wish::Hide)]);
            } else if let Some(job) = self.running() {
                let name = job.target.name();
                match self.window().and_then(|w| w.again) {
                    Some(why) => say(ui, &format!("Reading {name} again, {why}")),
                    None => say(ui, &format!("Reading {name}")),
                }
                ui.add_space(8.0);
                if let Some(fraction) = job.status().fraction {
                    start::progress_bar(ui, 200.0, fraction);
                    ui.add_space(8.0);
                }
                ui.label(RichText::new(start::so_far(job)).font(theme::regular(13.0)).color(palette.quiet));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Stop").clicked() {
                        wish = Some(Wish::Stop);
                    }
                });
            } else if let Some(w) = self.window() {
                match &w.how {
                    _ if w.state() == Some(&State::Declined) => {
                        let when = start::ago(w.as_of.elapsed().unwrap_or_default());
                        say(ui, &format!("This is how it was {when}. To see what has changed takes administrator rights."));
                        wish = buttons(ui, &[("Ask again", Wish::AskAgain), ("Hide", Wish::Hide)]);
                    }
                    #[cfg(target_os = "macos")]
                    _ if mac::is_kept_out(w) => {
                        mac::kept_out(ui, w);
                        wish = buttons(ui, &[("Open System Settings", Wish::Settings), ("Hide", Wish::Hide)]);
                    }
                    _ if !w.complete => {
                        say(ui, "The scan was stopped, so this is not everything.");
                        wish = buttons(ui, &[("Hide", Wish::Hide)]);
                    }
                    How::FolderByFolder(Why::Declined) => {
                        say(ui, "Read without administrator rights: slower, and without protected folders.");
                        wish =
                            buttons(ui, &[("Scan as administrator", Wish::AskAgain), ("Hide", Wish::Hide)]);
                    }
                    How::FolderByFolder(Why::Failed(e)) => {
                        let text =
                            "The whole drive could not be read at once, so it was read folder by folder.";
                        say(ui, text);
                        keys::label_with_hint(ui, RichText::new("Why?").color(palette.quiet), e);
                        wish = buttons(ui, &[("Try again", Wish::AskAgain), ("Hide", Wish::Hide)]);
                    }
                    _ => {}
                }
            }
        });
        wish
    }

    /// The scan of what is on the screen, if it is still going on.
    fn running(&self) -> Option<&Job> {
        self.job.as_ref().filter(|j| Some(&j.target) == self.showing.as_ref())
    }

    fn has_notice(&self) -> bool {
        let Some(w) = self.window().filter(|_| self.settings_page.is_none()) else { return false };
        let failed = self.problem.as_ref().is_some_and(|(t, _)| *t == w.target);
        let limited = !matches!(w.how, How::FolderByFolder(Why::NoOtherWay) | How::WholeDrive | How::MadeUp);
        #[cfg(target_os = "macos")]
        let limited = limited || mac::is_kept_out(w);
        let declined = w.state() == Some(&State::Declined);
        failed || self.running().is_some() || ((limited || declined || !w.complete) && !w.notice_hidden)
    }

    fn grant(&mut self, ctx: &egui::Context, wish: Wish) {
        match wish {
            Wish::Stop => {
                if let Some(job) = &self.job {
                    job.stop();
                }
            }
            Wish::ScanAgain => self.scan_again(ctx),
            Wish::AskAgain => {
                self.access.may_ask(true);
                // With the rights, there is no need to read everything again.
                let again = self.window().is_none_or(|w| w.stored.is_none());
                if let Some(target) = self.showing.clone() {
                    self.scan(ctx, target, again);
                }
            }
            #[cfg(target_os = "macos")]
            Wish::Settings => self.actions.open_storage_settings(ctx),
            Wish::Hide => {
                self.problem = None;
                if let Some(w) = self.window_mut() {
                    w.notice_hidden = true;
                }
            }
        }
    }

    fn status(&self, ui: &mut Ui, work: Option<f32>) {
        if self.settings_page.is_some() {
            return;
        }
        let quiet = theme::palette(ui.visuals().dark_mode).quiet;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            let text = |s: String| RichText::new(s).font(theme::regular(12.0)).color(quiet);
            let Some(w) = self.window() else {
                if let Some(complaint) = &self.complaint {
                    ui.label(text(complaint.clone()));
                }
                return;
            };
            if let Some(state) = w.state() {
                live(ui, state);
            }
            let root = w.disk.tree.root;
            if w.disk.is_filtered() {
                let [found, all] = [&*w.disk, w.whole()].map(|d| count_text(d.files(root).into()));
                let bytes = size_text(w.disk.bytes(root));
                keys::announce(&ui.label(text(format!("{found} of {all} files match, {bytes}"))));
            } else {
                ui.label(text(format!(
                    "{} files and folders",
                    count_text(
                        (w.disk.tree.len() - w.disk.tree.gone.len()) as u64 - u64::from(w.disk.tree.dead)
                    )
                )));
            }
            deleted(ui, &w.disk, &text);
            if w.how == How::MadeUp {
                ui.label(text(format!("Made-up {}, for trying out the design", words::DRIVE)));
            } else if w.complete {
                took(ui, w, &text);
                #[cfg(target_os = "macos")]
                mac::accuracy(ui, w, &text);
                #[cfg(not(target_os = "macos"))]
                accuracy(ui, w, &text);
            }
            if !w.disk.tree.unreadable.is_empty() {
                unreadable(ui, &w.disk, &text);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(work) = work.filter(|_| self.frame_times) {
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
                for line in &report.others {
                    ui.label(line);
                }
                ui.add_space(8.0);
                if ui.button("Copy results").clicked() {
                    ctx.copy_text(report.text());
                    close = true;
                }
            });
        if !open || close || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.report = None;
        }
    }

    /// Everything that is not about one scan's result: choosing, waiting, failing.
    fn pages(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(page) = &self.settings_page {
            #[cfg(target_os = "macos")]
            let change = mac::settings(ui, page, self.settings);
            #[cfg(not(target_os = "macos"))]
            let change = page.ui(ui, self.settings, &self.updates);
            if let Some(change) = change {
                self.change(&ctx, change);
            }
            return;
        }
        let Some(target) = self.showing.clone() else {
            match self.drives.ui(ui, &self.windows, self.job.as_ref()) {
                Some(start::Choice::Open(target)) => self.open(&ctx, target),
                Some(start::Choice::PickFolder) => self.pick_folder(&ctx, frame),
                None => {}
            }
            return;
        };
        if let Some(job) = self.running() {
            if start::waiting(ui, job) {
                self.job = None;
                self.showing = None;
            }
        } else if let Some((_, why)) = self.problem.as_ref().filter(|(t, _)| *t == target) {
            match start::failed(ui, &target, why) {
                Some(start::After::Again) => self.scan(&ctx, target, true),
                Some(start::After::Back) => self.showing = None,
                None => {}
            }
        } else {
            // Another scan took its place.
            self.showing = None;
            ctx.request_repaint();
        }
    }

    #[cfg(windows)]
    fn pick_folder(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.picking.is_some() {
            return;
        }
        let dialog = rfd::FileDialog::new().set_parent(frame).set_title("Choose a folder");
        let (send, receive) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(dialog.pick_folder());
            ctx.request_repaint();
        });
        self.picking = Some(receive);
    }

    #[cfg(target_os = "macos")]
    fn pick_folder(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.picking.is_none() {
            self.picking = Some(mac::pick_folder(ctx, frame));
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn pick_folder(&mut self, _: &egui::Context, _: &eframe::Frame) {
        let (_, receive) = channel();
        self.picking = Some(receive);
    }

    /// Asks where to save a table of what is shown, and writes it.
    fn save_table(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if std::mem::take(&mut self.wants_table)
            && self.export.is_none()
            && let Some(w) = self.window()
        {
            let today = date::date_text(date::filetime(SystemTime::now())).unwrap_or_default();
            let name = export::suggested_name(&w.disk, w.view.location, &today);
            self.export = Some(Export::Choosing(choose_file(ctx, frame, name)));
        }
        let Some(export) = &self.export else { return };
        self.actions.busy = export.progress().map(|p| format!("Saving as CSV, {:.0}%", p * 100.0));
        let Some(event) = export.event() else { return };
        (self.export, self.actions.busy) = (None, None);
        let name = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match event {
            export::Event::Chosen(path) => {
                if let Some(w) = self.window() {
                    let wake = ctx.clone();
                    let wake = move || wake.request_repaint();
                    self.export = Some(Export::write(w.disk.clone(), w.view.location, path, wake));
                    ctx.request_repaint();
                }
            }
            export::Event::Saved(path, rows) => {
                let more = if rows < export::EXCEL {
                    String::new()
                } else {
                    format!(" Excel opens only the first {} of them.", count_text(export::EXCEL - 1))
                };
                let text = format!("{} has {} files and folders.{more}", name(&path), count_text(rows));
                self.actions.made(text, path);
            }
            export::Event::Failed(path, e) => {
                self.actions.tell(format!("{} could not be saved. The reason given is: {e}.", name(&path)));
            }
            export::Event::Nothing => {}
        }
    }

    /// Folders that arrive from outside: dropped on the window, or chosen in the dialog.
    fn arrivals(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_owned()));
        let chosen = match self.picking.as_ref().map(Receiver::try_recv) {
            None | Some(Err(TryRecvError::Empty)) => None,
            Some(Ok(path)) => {
                self.picking = None;
                path
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.picking = None;
                None
            }
        };
        if let Some(path) = dropped.or(chosen) {
            self.open_path(ctx, &path);
        }
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop"));
            let painter = ctx.layer_painter(layer);
            let palette = theme::palette(ctx.global_style().visuals.dark_mode);
            let area = ctx.content_rect();
            painter.rect_filled(area, 0.0, palette.window.gamma_multiply(0.85));
            let font = theme::strong(20.0);
            painter.text(
                area.center(),
                egui::Align2::CENTER_CENTER,
                "Drop it to look inside",
                font,
                palette.text,
            );
        }
    }

    /// A contrast theme can be turned on at any time, also with keys.
    fn follow_theme(&mut self, ctx: &egui::Context) {
        if self.looked.is_some_and(|t| t.elapsed() < LOOK_AGAIN) {
            return;
        }
        self.looked = Some(Instant::now());
        let contrast = fx_shell::contrast().or(self.try_contrast.then_some(NIGHT_SKY));
        if self.contrast != contrast {
            self.contrast = contrast;
            let closest = theme::follow(ctx, contrast);
            ctx.set_theme(closest.map_or(self.colours, Into::into));
            ctx.request_repaint();
        }
    }

    fn set_title(&mut self, ctx: &egui::Context) {
        let title = match &self.showing {
            _ if self.settings_page.is_some() => format!("Settings - {NAME}"),
            Some(target) => format!("{} - {NAME}", target.name()),
            None => NAME.to_owned(),
        };
        if self.title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }
}

/// Opens the dialog of Windows to save a file.
#[cfg(windows)]
fn choose_file(ctx: &egui::Context, frame: &eframe::Frame, name: String) -> Receiver<Option<PathBuf>> {
    let dialog = rfd::FileDialog::new().set_parent(frame).set_title("Save as CSV").set_file_name(name);
    let dialog = dialog.add_filter("CSV", &["csv"]);
    let (send, receive) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = send.send(dialog.save_file());
        ctx.request_repaint();
    });
    receive
}

#[cfg(target_os = "macos")]
use mac::choose_file;

/// For trying it out, without a question.
#[cfg(not(any(windows, target_os = "macos")))]
fn choose_file(ctx: &egui::Context, _: &eframe::Frame, name: String) -> Receiver<Option<PathBuf>> {
    let (send, receive) = channel();
    let _ = send.send(Some(std::env::temp_dir().join(name)));
    ctx.request_repaint();
    receive
}

/// Whether changes on the drive show up by themselves.
fn live(ui: &mut Ui, state: &State) {
    let palette = theme::palette(ui.visuals().dark_mode);
    let (label, on, hint) = match state {
        State::CatchingUp => ("Catching up", false, "What has changed in the meantime is still to come."),
        State::Declined => ("Not live", false, "To see what changes takes administrator rights."),
        State::Live => ("Live", true, "What changes shows up by itself."),
        State::Behind => ("Not live", false, "It has to be read again."),
        State::Ended(why) => ("Not live", false, why.as_str()),
    };
    let text = RichText::new(label).font(theme::regular(12.0)).color(palette.quiet);
    ui.horizontal_centered(|ui| {
        ui.spacing_mut().item_spacing.x = 7.0;
        let (dot, _) = ui.allocate_exact_size(vec2(7.0, 7.0), egui::Sense::hover());
        if on {
            ui.painter().circle_filled(dot.center(), 3.5, palette.accent);
        } else {
            ui.painter().circle_stroke(dot.center(), 3.0, egui::Stroke::new(1.2, palette.quiet));
        }
        keys::announce(&keys::label_with_hint(ui, text, hint));
    });
}

/// What is gone since the scan.
fn deleted(ui: &mut Ui, disk: &Disk, text: &impl Fn(String) -> RichText) {
    let (mut count, mut bytes, mut recycled) = (0, 0, 0);
    for (_, was) in disk.gone_from(disk.tree.root) {
        count += 1;
        bytes += was.allocated;
        recycled += if was.recycled { was.allocated } else { 0 };
    }
    if count == 0 {
        return;
    }
    let label = text(format!("{} deleted, {}", count_text(count), size_text(bytes)));
    keys::label_with_more(ui, label, |ui| {
        ui.set_max_width(320.0);
        ui.label(format!(
            "Everything deleted since the scan stays visible, crossed out, until you scan again ({AGAIN})."
        ));
        if recycled > 0 {
            ui.label(format!("{} of it is in the {BIN} and still takes up space.", size_text(recycled)));
        }
    });
}

fn took(ui: &mut Ui, w: &Window, text: &impl Fn(String) -> RichText) {
    let ago = |time: SystemTime| start::ago(time.elapsed().unwrap_or_default());
    let seconds = w.took.as_secs_f32();
    let Some(stored) = &w.stored else {
        keys::label_with_hint(ui, text(format!("Scanned in {seconds:.1} s")), &ago(w.scanned()));
        return;
    };
    let hint = format!(
        "Opened in {seconds:.2} s from what was kept the last time. All of the drive was read {}.",
        ago(stored.scanned)
    );
    let label = if w.state() == Some(&State::Live) {
        "Kept from last time".into()
    } else {
        format!("As it was {}", ago(w.as_of))
    };
    keys::label_with_hint(ui, text(label), &hint);
}

/// How far to trust the numbers.
#[cfg(not(target_os = "macos"))]
fn accuracy(ui: &mut Ui, w: &Window, text: &impl Fn(String) -> RichText) {
    let Some(rest) = w.unaccounted() else { return };
    let amount = size_text(rest.unsigned_abs());
    if w.how == How::WholeDrive {
        let hint = "In use according to Windows, but not by any file found. Files change during a scan, so a \
                    little is normal.";
        keys::label_with_hint(ui, text(format!("{amount} not accounted for")), hint);
        return;
    }
    let compared = if rest >= 0 {
        format!("They add up to {amount} less than what is in use on the drive.")
    } else {
        format!("They add up to {amount} more than what is in use on the drive.")
    };
    let hint = format!("Folder listings do not tell everything about a file. {compared}");
    keys::label_with_hint(ui, text("Sizes are estimates".into()), &hint);
}

fn unreadable(ui: &mut Ui, disk: &Disk, text: &impl Fn(String) -> RichText) {
    const LISTED: usize = 12;
    let all = &disk.tree.unreadable;
    let count = all.len();
    let label = if count == 1 {
        "1 folder could not be read".to_owned()
    } else {
        format!("{} folders could not be read", count_text(count as u64))
    };
    keys::label_with_more(ui, text(label), |ui| {
        for &folder in all.iter().take(LISTED) {
            ui.label(disk.path(folder));
        }
        if count > LISTED {
            ui.label(format!("and {} more", count_text((count - LISTED) as u64)));
        }
    });
}

impl eframe::App for App {
    /// Nothing may be left that the desktop can be seen through.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        theme::palette(visuals.dark_mode).ground.to_normalized_gamma_f32()
    }

    #[cfg(target_os = "macos")]
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        mac::translate(ctx, input);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        if ui.ctx().cumulative_frame_nr() == 0 {
            fit(ui.ctx());
        } else {
            self.launch.shown();
            if self.time_start {
                let report = format!("{}\n{}", self.launch.text(), timeline::report());
                let _ = std::fs::write(timeline::RESULT, report);
                std::process::exit(0);
            }
        }
        self.receive();
        self.follow_theme(ui.ctx());
        let work = frame.info().cpu_usage;
        let ctx = ui.ctx().clone();
        self.actions.update(&ctx, &mut self.windows);
        if let Some(complaint) = self.updates.update(&ctx, self.can_look && self.settings.look) {
            self.actions.tell(complaint);
        }
        self.windows.iter_mut().for_each(|w| w.update(&ctx));
        self.catch_up(&ctx);
        self.arrivals(&ctx);
        self.save_table(&ctx, frame);
        self.set_title(&ctx);
        keys::begin(&ctx);
        if self.job.is_some() {
            // The numbers go up.
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        let mut drive = measure::Drive::default();
        let shown = self.windows.iter_mut().find(|w| Some(&w.target) == self.showing.as_ref());
        if let (Some(m), Some(w)) = (&mut self.measure, shown) {
            match m.step(work.unwrap_or(0.0), &w.disk, w.view.location, w.tree.row_count()) {
                Some(d) => drive = d,
                None => {
                    let scan = (w.complete && w.how != How::MadeUp && w.stored.is_none()).then_some(w.took);
                    let setting = setting(&self.gpu, &w.disk, &ctx);
                    let mut report = m.report(w.whole(), setting, self.launch.text(), scan);
                    if !w.slowest.is_zero() {
                        let slowest = w.slowest.as_secs_f32() * 1000.0;
                        report
                            .others
                            .push(format!("Changes on the drive took {slowest:.1} ms of a frame at most."));
                    }
                    self.measure = None;
                    if self.test {
                        let _ = std::fs::write("files-explorer-test.txt", report.text());
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    self.report = Some(report);
                }
            }
            ctx.request_repaint();
        } else {
            self.measure = None;
        }
        if let (Some(w), Some(node)) = (self.window_mut(), drive.go) {
            w.act(Action::Go(node));
        }
        let palette = theme::palette(ui.visuals().dark_mode);
        let bare = Frame::new().fill(palette.window);
        Panel::top("top")
            .exact_size(48.0)
            .frame(bare.inner_margin(Margin::symmetric(8, 0)))
            .show(ui, |ui| self.top(ui));
        if self.has_notice() {
            let fill = theme::mix(palette.window, palette.accent, 0.12);
            let wish = Panel::top("notice")
                .exact_size(40.0)
                .frame(Frame::new().fill(fill).inner_margin(Margin::symmetric(16, 0)))
                .show(ui, |ui| self.notice(ui));
            if let Some(wish) = wish.inner {
                self.grant(&ctx, wish);
            }
        }

        Panel::bottom("status")
            .exact_size(30.0)
            .frame(bare.inner_margin(Margin::symmetric(16, 0)))
            .show(ui, |ui| self.status(ui, work));
        let free = ctx.memory(|m| m.top_modal_layer().is_none());
        if self.settings_page.is_some() {
            let back = ctx.input(|i| {
                [Key::Escape, Key::Backspace].into_iter().any(|key| i.key_pressed(key))
                    || i.pointer.button_pressed(egui::PointerButton::Extra1)
            });
            if back {
                self.settings_page = None;
                ctx.request_repaint();
            }
        } else if free && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Comma)) {
            self.open_settings();
        } else if free && ctx.input(|i| i.key_pressed(Key::F5)) && self.job.is_none() {
            if self.window().is_some() {
                self.scan_again(&ctx);
            } else {
                self.drives.refresh();
            }
        }
        if free
            && self.settings_page.is_none()
            && self.measure.is_none()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::S))
        {
            self.wants_table = true;
            ctx.request_repaint();
        }
        if self.window().is_none() || self.settings_page.is_some() {
            CentralPanel::default().frame(bare).show(ui, |ui| self.pages(ui, frame));
            self.actions.notice(&ctx, ctx.content_rect(), None);
            self.actions.dialogs(&ctx, None);
            keys::end(&ctx);
            return;
        }
        if let Some(w) = self.windows.iter_mut().find(|w| Some(&w.target) == self.showing.as_ref()) {
            let middle = panes(ui, w, &mut self.actions, &drive);
            self.actions.notice(&ctx, middle, Some(w));
            self.actions.dialogs(&ctx, Some(w));
        }
        self.results(&ctx);
        keys::end(&ctx);
    }
}

/// The folder tree, the treemap and the summary.
/// Gives the place of the pane in the middle.
fn panes(ui: &mut Ui, w: &mut Window, actions: &mut Actions, drive: &measure::Drive) -> egui::Rect {
    let palette = theme::palette(ui.visuals().dark_mode);
    let bare = Frame::new().fill(palette.window);
    let (mut action, mut command) = (None, None);
    let total = ui.available_width();
    keys::edge(ui, "folders", Key::ArrowRight);
    Panel::left("folders")
        .default_size((total * 0.27).clamp(300.0, 460.0))
        .size_range(240.0..=760.0)
        .frame(bare)
        .show(ui, |ui| {
            action = w.tree.ui(
                ui,
                &w.disk,
                &w.view,
                drive.scroll,
                !matches!(w.pane, Pane::Files | Pane::Changes | Pane::Cleanup),
            )
        });
    keys::edge(ui, "summary", Key::ArrowLeft);
    Panel::right("summary").default_size(296.0).size_range(240.0..=460.0).frame(bare).show(ui, |ui| {
        if w.view.selected().is_some() {
            let frame = bare.inner_margin(Margin::symmetric(16, 12));
            Panel::bottom("selection").frame(frame).show(ui, |ui| command = actions.selection(ui, w));
        }
        let (origin, now) = (w.origin(), w.now());
        let more = w.past.more(ui.ctx(), &w.disk, w.view.location, origin, now);
        let made_up = w.how == How::MadeUp;
        let safe = w.cleanup.bytes(ui.ctx(), &w.disk, w.view.location, made_up);
        // These lead to views that a Mac does not have yet.
        let (more, safe) = if HAS_ALL_VIEWS { (more, safe) } else { (None, None) };
        let bin = w.in_bin().unwrap_or(0);
        action = w.summary.ui(ui, &w.disk, &mut w.view, more, safe, bin).or(action.take());
    });
    Panel::top("panes").exact_size(36.0).frame(bare.inner_margin(Margin::symmetric(8, 0))).show(ui, |ui| {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            // All of them are to be seen in a small window as well.
            let mut all = [
                (Pane::Map, "Map"),
                (Pane::Files, "Largest files"),
                (Pane::Types, "File types"),
                (Pane::Changes, "Changes"),
                (Pane::Cleanup, "Clean up"),
            ];
            let count = if HAS_ALL_VIEWS { all.len() } else { 3 };
            let all = &mut all[..count];
            let font = theme::strong(13.0);
            let width = |(_, label): &(Pane, &'static str)| {
                ui.painter().layout_no_wrap((*label).to_owned(), font.clone(), palette.text).size().x
            };
            let room = ui.available_width() - ui.spacing().item_spacing.x * (all.len() - 1) as f32;
            let sides = 2.0 * all.len() as f32;
            if all.iter().map(width).sum::<f32>() + sides * 5.0 > room {
                (all[1].1, all[2].1) = ("Files", "Types");
            }
            let padding = (room - all.iter().map(width).sum::<f32>()) / sides;
            let usual = ui.spacing().button_padding.x;
            ui.spacing_mut().button_padding.x = padding.floor().clamp(2.0, usual);
            for &mut (pane, label) in all {
                let on = w.pane == pane;
                let font = if on { theme::strong(13.0) } else { theme::regular(13.0) };
                let button = egui::Button::selectable(on, RichText::new(label).font(font));
                if ui.add(button.corner_radius(4.0)).clicked() {
                    w.pane = pane;
                }
            }
        });
    });
    let middle = ui.available_rect_before_wrap();
    CentralPanel::default().frame(Frame::new().fill(palette.ground)).show(ui, |ui| {
        let mut area = ui.available_rect_before_wrap();
        if let Some(width) = drive.width {
            area.set_width(area.width() * width);
        }
        let pointer =
            drive.pointer.map(|(x, y)| pos2(area.left() + area.width() * x, area.top() + area.height() * y));
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(area));
        if w.disk.is_filtered() && !w.disk.is_shown(w.view.location) {
            action = nothing(&mut ui, w).or(action.take());
        } else if w.pane == Pane::Map {
            action = w.treemap.ui(&mut ui, &w.disk, &w.view, pointer).or(action.take());
        } else if w.pane == Pane::Changes {
            let (origin, now) = (w.origin(), w.now());
            match w.past.ui(&mut ui, &w.disk, &w.view, origin, now) {
                Some(past::Wish::Do(wanted)) => action = Some(wanted),
                Some(past::Wish::ClearSearch) => w.search_for(String::new(), ui.ctx()),
                None => {}
            }
        } else if w.pane == Pane::Cleanup {
            match w.cleanup.ui(&mut ui, &w.disk, &w.view, w.how == How::MadeUp) {
                Some(cleanup::Wish::Do(wanted)) => action = Some(wanted),
                Some(cleanup::Wish::Menu(first, node)) => {
                    w.act(first);
                    action = Some(Action::Menu(node));
                }
                Some(cleanup::Wish::ClearSearch) => w.search_for(String::new(), ui.ctx()),
                Some(cleanup::Wish::Settings) => actions.open_storage_settings(ui.ctx()),
                None => {}
            }
        } else {
            match w.lists.ui(&mut ui, &w.disk, &w.view, w.pane) {
                Some(views::Wish::Do(wanted)) => action = Some(wanted),
                Some(views::Wish::Find(extension)) => {
                    let text = query::with(w.search.text(), "ext", Some(&extension));
                    w.search_for(text, ui.ctx());
                    w.pane = Pane::Map;
                }
                None => {}
            }
        }
    });
    let free = keys::is_free(ui.ctx());
    let out = ui.input(|i| {
        i.key_pressed(Key::Backspace) && free || i.pointer.button_pressed(egui::PointerButton::Extra1)
    });
    if out {
        action = Some(Action::Out);
    }
    let mut menu = matches!(action, Some(Action::Menu(_))).then_some(actions::At::Pointer);
    if let Some(action) = action {
        w.act(action);
        // The panes drew the old state.
        ui.ctx().request_repaint();
    }
    if free {
        command = command.or_else(|| actions.keys(ui, w));
        if keys::for_selection(ui.ctx()) && actions::menu_key(ui) {
            menu = Some(actions::At::Row(keys::row(ui.ctx()).unwrap_or(middle)));
        }
    }
    command = command.or(actions.menu(ui, w, menu));
    if let Some(command) = command {
        actions.begin(ui.ctx(), w, command);
    }
    middle
}

/// Fills the screen if the window would not fit next to the taskbar.
fn fit(ctx: &egui::Context) {
    const TASKBAR_AND_TITLE: f32 = 90.0;
    let small = ctx.input(|i| {
        i.viewport().monitor_size.is_some_and(|m| m.x < SIZE[0] || m.y < SIZE[1] + TASKBAR_AND_TITLE)
    });
    if small {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
    }
}

fn setting(gpu: &str, disk: &Disk, ctx: &egui::Context) -> String {
    let size = (ctx.content_rect().size() * ctx.pixels_per_point()).round();
    let items = count_text(disk.tree.len() as u64);
    format!("{gpu}, {} x {} pixels, {items} files and folders", size.x, size.y)
}

/// The search finds nothing here, but perhaps elsewhere.
fn nothing(ui: &mut Ui, w: &mut Window) -> Option<Action> {
    let root = w.disk.tree.root;
    let elsewhere = w.view.location != root && w.disk.is_shown(root);
    let mut action = None;
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.35);
        let text = format!("Nothing in {} matches", w.disk.name(w.view.location));
        keys::announce(&ui.label(RichText::new(text).font(theme::strong(16.0))));
        ui.add_space(8.0);
        if elsewhere && ui.button(format!("Look in all of {}", w.disk.name(root))).clicked() {
            action = Some(Action::Go(root));
        }
        if ui.button("Clear the search").clicked() {
            w.search_for(String::new(), ui.ctx());
        }
    });
    action
}

/// Enough open folders to have tens of thousands of rows to scroll through.
fn scroll_test_folders(disk: &Disk) -> Vec<u32> {
    let big = |&n: &u32| disk.files(n) > 200;
    let mut folders = disk.tree.folders_from_root();
    folders.truncate(20_000);
    folders.retain(big);
    folders
}

#[cfg(windows)]
fn window_handle(cc: &eframe::CreationContext<'_>) -> isize {
    use egui_wgpu::wgpu::rwh::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(window)) => window.hwnd.get(),
        _ => 0,
    }
}

#[cfg(not(windows))]
fn window_handle(_: &eframe::CreationContext<'_>) -> isize {
    0
}

fn arguments(mut args: impl Iterator<Item = String>) -> Arguments {
    let mut all = Arguments::default();
    // There are no drives to list elsewhere.
    if !cfg!(any(windows, target_os = "macos")) {
        all.made_up = Some(3_000_000);
    }
    while let Some(arg) = args.next() {
        let mut number = || args.next().and_then(|n| n.parse().ok()).unwrap_or(3_000_000);
        match arg.as_str() {
            "--test" => {
                all.test = true;
                all.open.get_or_insert(Target::MadeUp(3_000_000));
            }
            "--time-start" => all.time_start = true,
            "--contrast" => all.contrast = true,
            "--updated" => all.updated = true,
            "--try-update" => all.try_update = true,
            "--csv" => all.csv = args.next().map(PathBuf::from),
            "--find" => all.find = args.next(),
            "--dark" => all.theme = Some(egui::Theme::Dark),
            "--light" => all.theme = Some(egui::Theme::Light),
            "--made-up" => all.made_up = Some(number()),
            "--files" => all.open = Some(Target::MadeUp(number())),
            "--busy" => all.open = Some(Target::Busy(number())),
            "--image" => all.open = args.next().map(|path| Target::Image(path.into())),
            path => match Target::from_path(Path::new(path)) {
                Ok(target) => all.open = Some(target),
                Err(e) => all.problem = Some(format!("{path} cannot be opened: {e}")),
            },
        }
    }
    all
}

/// Gives the exit code.
fn save_csv(arguments: &Arguments, path: &Path) -> i32 {
    let result = match (&arguments.open, &arguments.problem) {
        (_, Some(problem)) => Err(problem.clone()),
        (None, None) => Err("Say which drive or folder to scan.".to_owned()),
        (Some(target), None) => {
            let settings = Settings::load(Store::new().as_ref().map(Store::folder));
            // Sizes mean the same as in the search box.
            settings.apply_sizes();
            export::without_window(target.clone(), arguments.find.as_deref(), path, settings.ask)
        }
    };
    // Whoever starts it may not listen to either.
    use std::io::Write as _;
    match result {
        Ok(rows) => {
            let _ = writeln!(std::io::stdout(), "{} has {rows} files and folders.", path.display());
            0
        }
        Err(why) => {
            let _ = writeln!(std::io::stderr(), "{} was not saved. {why}", path.display());
            1
        }
    }
}

fn main() -> eframe::Result {
    let started = Instant::now();
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().is_some_and(|a| a == fx_ipc::HELPER) {
            // There is nobody to tell about an error but the app, which notices.
            std::process::exit(fx_ipc::helper_main(&args[1..]).is_err().into());
        }
        if let [first, drive] = &args[..]
            && first == "--test-scan"
            && let Some(letter) = drive.chars().next()
        {
            let (report, good) = check::scan(letter);
            let _ = std::fs::write(check::RESULT, report);
            std::process::exit((!good).into());
        }
    }
    let arguments = arguments(std::env::args().skip(1));
    if let Some(path) = &arguments.csv {
        std::process::exit(save_csv(&arguments, path));
    }
    if arguments.time_start {
        timeline::begin(started);
    }
    let launch = Launch::new(started);
    launch.open_cards();
    let mut result = Ok(());
    for backends in graphics::choices() {
        result = run(backends, arguments.clone(), &launch);
        if !matches!(result, Err(eframe::Error::Wgpu(_))) {
            break;
        }
    }
    result
}

fn run(backends: wgpu::Backends, arguments: Arguments, launch: &Arc<Launch>) -> eframe::Result {
    let window = Arc::clone(launch);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(NAME)
            .with_inner_size(SIZE)
            .with_min_inner_size([900.0, 520.0])
            // None, or it would be the one of eframe. See `graphics::set_icon`.
            .with_icon(egui::IconData::default())
            .with_transparent(graphics::SEE_THROUGH),
        centered: true,
        wgpu_options: graphics::setup(backends, launch),
        window_builder: Some(Box::new(move |builder| {
            window.reached(Step::Window);
            builder
        })),
        ..Default::default()
    };
    let launch = Arc::clone(launch);
    eframe::run_native(
        "files-explorer",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, arguments, launch)))),
    )
}
