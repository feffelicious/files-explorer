//! What the user can do with files and folders, and what there is to say about it.

use crate::date::date_text;
use crate::disk::{Disk, count_text, fate_in_full, size_text};
use crate::follow::State;
use crate::keys;
use crate::scan::{How, Target};
use crate::start;
use crate::theme::{self, Palette};
use crate::treemap::{clipped, clipped_as};
use crate::window::{Window, tops};
use crate::words::{BIN, LINE_END, here};
use eframe::egui::{
    self, Align, Button, Key, KeyboardShortcut, Layout, Modifiers, Popup, RichText, Ui, vec2,
};
use fx_shell::protect::{self, Known};
use fx_shell::{Bin, Item, Refusal};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// How many files and folders the question lists by name.
const LISTED: usize = 6;
/// For how long to say that all went well.
const GOOD_NEWS: Duration = Duration::from_secs(20);
const SHOW: &str = here!("Show in Explorer", "Show in Finder");
const MOVE: &str = here!("Move to Recycle Bin", "Move to Trash");
const OPEN_BIN: &str = here!("Open Recycle Bin", "Open Trash");
/// The Recycle Bin of a made-up drive.
const PRETENDED: Bin = Bin { capacity: 40_000_000_000, holds: 4_000_000_000 };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Look inside a folder, or open a file with its program.
    Open,
    Reveal,
    Copy,
    Properties,
    Recycle,
}

impl Command {
    const ALL: [Command; 5] =
        [Command::Open, Command::Reveal, Command::Copy, Command::Recycle, Command::Properties];

    fn keys(self) -> KeyboardShortcut {
        let (modifiers, key) = match self {
            Command::Open => (Modifiers::NONE, Key::Enter),
            Command::Reveal => (Modifiers::COMMAND, Key::E),
            Command::Copy => (Modifiers::COMMAND, Key::C),
            Command::Properties => (Modifiers::ALT, Key::Enter),
            Command::Recycle => (Modifiers::NONE, Key::Delete),
        };
        KeyboardShortcut::new(modifiers, key)
    }

    /// As the system writes them.
    fn keys_text(self) -> &'static str {
        #[cfg(target_os = "macos")]
        return crate::mac::keys_text(self);
        #[cfg(not(target_os = "macos"))]
        match self {
            Command::Open => "Enter",
            Command::Reveal => "Ctrl+E",
            Command::Copy => "Ctrl+C",
            Command::Properties => "Alt+Enter",
            Command::Recycle => "Delete",
        }
    }
}

/// Whether this asks for one of the commands with the keyboard.
pub fn is_command(event: &egui::Event) -> bool {
    match event {
        egui::Event::Copy => true,
        egui::Event::Key { key, pressed: true, modifiers, .. } => Command::ALL.iter().any(|c| {
            let keys = c.keys();
            keys.logical_key == *key && modifiers.matches_logically(keys.modifiers)
        }),
        _ => false,
    }
}

/// Where the menu opens.
#[derive(Clone, Copy)]
pub enum At {
    Pointer,
    /// Below the row that the keyboard is at.
    Row(egui::Rect),
}

/// Whether the menu is asked for with the keyboard.
pub fn menu_key(ui: &Ui) -> bool {
    ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Menu) || i.consume_key(Modifiers::SHIFT, Key::F10))
}

/// One of the things that go to the Recycle Bin.
struct Chosen {
    node: u32,
    name: String,
    place: String,
    bytes: u64,
    is_folder: bool,
    item: Item,
}

/// What the user is asked about.
struct Plan {
    target: Target,
    /// Which scan the nodes are from.
    disk: u64,
    items: Vec<Chosen>,
    /// What stays, and why.
    stays: Vec<(String, String)>,
    bytes: u64,
    files: u64,
    /// How much is free once the Recycle Bin is empty.
    freed: u64,
    /// Files that have another name in a folder that stays.
    linked: u32,
    /// Files whose contents are in the cloud.
    online: u64,
    /// The search hides a part of what goes.
    hidden: bool,
    /// Older things in the Recycle Bin have to make way.
    full: bool,
    /// How old the numbers are, if they do not follow the drive.
    age: Option<Duration>,
}

struct Moving {
    plan: Plan,
    results: Receiver<Vec<Result<(), Refusal>>>,
}

/// What to say in the notice.
struct Outcome {
    text: String,
    /// What was not moved, with the reasons.
    failed: Vec<(Chosen, Refusal)>,
    any_moved: bool,
    /// What was moved is in the Recycle Bin of this drive, and frees so much.
    frees: Option<(Target, u64)>,
    /// It has shown up there.
    in_bin: bool,
    /// A file that was made, to show it.
    made: Option<PathBuf>,
    /// Where what was moved has been, to find out when it leaves the Trash.
    #[cfg(target_os = "macos")]
    moved: Vec<Vec<u16>>,
    since: Instant,
}

/// How much is in the Recycle Bin of a drive, if that is what the window shows.
fn bin_of(w: Option<&Window>, target: &Target) -> Option<u64> {
    w.filter(|w| w.target == *target).and_then(Window::in_bin)
}

impl Outcome {
    /// Whether the Trash was emptied since, so that the text is not true any more.
    #[cfg(target_os = "macos")]
    fn is_over(&self) -> bool {
        !self.moved.is_empty() && self.moved.iter().all(|path| fx_shell::has_left_trash(path))
    }

    /// Only the size of the Recycle Bin tells, see below.
    #[cfg(not(target_os = "macos"))]
    fn is_over(&self) -> bool {
        false
    }

    /// Whether what was moved was there and is not any more.
    fn has_left_bin(&mut self, w: Option<&Window>) -> bool {
        let Some((target, own)) = &self.frees else { return false };
        let Some(all) = bin_of(w, target) else { return false };
        self.in_bin |= all >= *own;
        self.in_bin && all < *own
    }

    /// With what emptying the Recycle Bin frees. That is all of it, and it can
    /// take a moment until what was moved shows up there.
    fn full_text(&self, w: Option<&Window>) -> String {
        let Some((target, own)) = self.frees.as_ref().filter(|_| self.any_moved) else {
            return self.text.clone();
        };
        let all = bin_of(w, target).filter(|all| all >= own);
        match (all, own) {
            (None | Some(0), 0) => self.text.clone(),
            (Some(all), _) => format!("{} Emptying it frees {} in all.", self.text, size_text(all)),
            (None, _) => format!("{} That frees {} once it is emptied.", self.text, size_text(*own)),
        }
    }
}

/// What a button in the notice asks for.
#[derive(Clone, Copy)]
enum Press {
    Hide,
    Details,
    Bin,
    Reveal(usize),
    RevealMade,
}

pub struct Actions {
    known: Known,
    /// First Windows has to tell about the Recycle Bin of the drive.
    preparing: Option<(Target, Receiver<Option<Bin>>)>,
    asking: Option<Plan>,
    /// The button has to be ready for the Enter key.
    first_look: bool,
    menu_at: At,
    moving: Option<Moving>,
    /// What else goes on.
    pub busy: Option<String>,
    outcome: Option<Outcome>,
    details: bool,
    /// How much is selected, and when that was added up: the disk, its version and the selection.
    together: ((u64, u32, u32), u64),
    /// Something that Windows could not do.
    complaints: (Sender<String>, Receiver<String>),
}

impl Default for Actions {
    fn default() -> Self {
        Self {
            known: Known::new(),
            preparing: None,
            asking: None,
            first_look: false,
            menu_at: At::Pointer,
            moving: None,
            busy: None,
            outcome: None,
            details: false,
            together: Default::default(),
            complaints: channel(),
        }
    }
}

fn is_made_up(target: &Target) -> bool {
    matches!(target, Target::MadeUp(_) | Target::Busy(_))
}

/// `film.mp4`, or how many there are.
fn called(items: &[Chosen]) -> String {
    match items {
        [only] => only.name.clone(),
        _ => format!("{} items", count_text(items.len() as u64)),
    }
}

impl Actions {
    /// Why something must stay, if so.
    fn protected(&self, w: &Window, node: u32) -> Option<&'static str> {
        let disk = w.whole();
        if let Some(was) = disk.was(node) {
            return Some(if was.recycled {
                here!("It is in the Recycle Bin already.", "It is in the Trash already.")
            } else {
                "It is deleted already."
            });
        }
        let Some(path) = disk.wide_path(node) else {
            return Some("This is a part of the file system itself.");
        };
        if node == disk.tree.root {
            return Some(match w.target {
                Target::Folder(_) => "This is all that was scanned. Scan the folder above to delete it.",
                _ => here!("This is the whole drive.", "This is the whole disk."),
            });
        }
        let usual;
        let known = if is_made_up(&w.target) {
            usual = Known::usual("Anna");
            &usual
        } else {
            &self.known
        };
        if let Some(why) = protect::reason(&path, known) {
            return Some(why);
        }
        if disk.separator() == '/' {
            return None;
        }
        let (_, names) = fx_shell::split(&path);
        (!names.iter().all(|n| fx_shell::is_plain(n))).then_some("Windows cannot handle its name.")
    }

    /// Why a command cannot be done now, if so.
    fn why_not(&self, w: &Window, command: Command) -> Option<&'static str> {
        let disk = w.whole();
        let lead = w.view.selected()?;
        match command {
            Command::Copy => return None,
            Command::Open if disk.is_folder(lead) => return None,
            _ => {}
        }
        if matches!(w.target, Target::Image(_)) {
            return Some("This is a copy of a drive in a file.");
        }
        if command == Command::Recycle {
            if self.moving.is_some() || self.preparing.is_some() {
                return Some("The others have to be moved first.");
            }
            if !w.complete {
                return Some("The scan has to be complete first.");
            }
            let mut first = None;
            for node in w.view.chosen() {
                let why = self.protected(w, node)?;
                first = first.or(Some(why));
            }
            return if w.view.count() == 1 { first } else { Some("All of these have to stay.") };
        }
        if let Some(was) = disk.was(lead) {
            return Some(if was.recycled {
                here!("It is in the Recycle Bin.", "It is in the Trash.")
            } else {
                "It is deleted."
            });
        }
        if is_made_up(&w.target) {
            return Some(here!("This drive is only made up.", "This disk is only made up."));
        }
        disk.wide_path(lead).is_none().then_some("This is a part of the file system itself.")
    }

    /// The command that the user asks for with the keyboard.
    pub fn keys(&self, ui: &Ui, w: &Window) -> Option<Command> {
        w.view.selected()?;
        // The keys for copying come as an event of their own.
        let copy = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
        // It would press a button that has the focus as well.
        let free = keys::for_selection(ui.ctx());
        let pressed =
            |c: &Command| (free || *c != Command::Open) && ui.input_mut(|i| i.consume_shortcut(&c.keys()));
        // The ones with more keys first, as the others would take them for theirs.
        let order = [Command::Properties, Command::Reveal, Command::Recycle, Command::Open];
        copy.then_some(Command::Copy).or_else(|| order.into_iter().find(pressed))
    }

    /// The menu for what is selected. `open` when it was asked for in this frame.
    pub fn menu(&mut self, ui: &Ui, w: &Window, open: Option<At>) -> Option<Command> {
        let id = egui::Id::unique("files menu");
        if let Some(at) = open {
            self.menu_at = at;
            // The keys are for the menu now.
            ui.memory_mut(|m| m.focused().map(|f| m.surrender_focus(f)));
            self.first_look = matches!(at, At::Row(_));
        }
        let anchor = match self.menu_at {
            At::Pointer => egui::PopupAnchor::PointerFixed,
            At::Row(row) => egui::PopupAnchor::ParentRect(row),
        };
        let popup = Popup::new(id, ui.ctx().clone(), anchor, ui.layer_id())
            .kind(egui::PopupKind::Menu)
            .layout(Layout::top_down_justified(Align::Min))
            .style(egui::containers::menu::menu_style)
            .gap(0.0)
            .open_memory(open.map(|_| egui::SetOpenCommand::Bool(true)));
        let lead = w.view.selected()?;
        let is_folder = w.whole().is_folder(lead);
        let shown = popup.show(|ui| {
            ui.set_min_width(230.0);
            let mut chosen = None;
            for command in Command::ALL {
                let label = match command {
                    Command::Open if is_folder => "Look inside",
                    Command::Open => "Open",
                    Command::Reveal => SHOW,
                    Command::Copy if w.view.count() > 1 => "Copy paths",
                    Command::Copy => "Copy path",
                    Command::Properties => here!("Properties", "Get info"),
                    Command::Recycle => MOVE,
                };
                if matches!(command, Command::Recycle | Command::Properties) {
                    ui.separator();
                }
                let why = self.why_not(w, command);
                let mut response = keys::menu_entry(ui, why.is_none(), label, command.keys_text());
                if let Some(why) = why {
                    response = response.on_disabled_hover_text(why);
                }
                if self.first_look && response.enabled() {
                    self.first_look = false;
                    response.request_focus();
                }
                if response.clicked() {
                    chosen = Some(command);
                    // By itself it closes only for the mouse.
                    ui.close();
                }
            }
            chosen
        });
        shown.and_then(|s| s.inner)
    }

    /// What is selected, with the two most useful commands.
    pub fn selection(&mut self, ui: &mut Ui, w: &Window) -> Option<Command> {
        let palette = theme::palette(ui.visuals().dark_mode);
        let disk = &w.disk;
        let lead = w.view.selected()?;
        ui.spacing_mut().item_spacing.y = 4.0;
        let width = ui.available_width();
        let quiet = |ui: &mut Ui, text: String| ui.label(RichText::new(text).color(palette.quiet));
        if w.view.count() == 1 {
            let was = disk.was(lead);
            let ink = if was.is_some() { palette.quiet } else { palette.text };
            let style = (theme::strong(14.0), was.is_some());
            let name = clipped_as(ui.painter(), &disk.name(lead), style, ink, width);
            ui.label(name).on_hover_text(disk.path(lead));
            quiet(ui, about(disk, lead));
        } else {
            let state = (disk.id, disk.version, w.view.changes());
            if self.together.0 != state {
                let all = tops(disk, w.view.chosen());
                self.together = (state, all.iter().map(|&n| disk.bytes(n)).sum());
            }
            let bytes = self.together.1;
            let name = format!("{} selected", count_text(w.view.count() as u64));
            ui.label(RichText::new(name).font(theme::strong(14.0)));
            quiet(ui, format!("{} together", size_text(bytes)));
        }
        ui.add_space(4.0);
        let mut pressed = None;
        ui.horizontal_wrapped(|ui| {
            // Both have to fit next to each other.
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.spacing_mut().button_padding.x = 7.0;
            if disk.was(lead).is_some_and(|w| w.recycled) && !is_made_up(&w.target) {
                if ui.button(OPEN_BIN).clicked() {
                    self.open_bin(ui.ctx());
                }
                return;
            }
            for (command, label) in [(Command::Reveal, SHOW), (Command::Recycle, MOVE)] {
                let why = self.why_not(w, command);
                let mut response = ui.add_enabled(why.is_none(), Button::new(label));
                response = match why {
                    Some(why) => response.on_disabled_hover_text(why),
                    None => response.on_hover_text(command.keys_text()),
                };
                if response.clicked() {
                    pressed = Some(command);
                }
            }
        });
        pressed
    }

    /// Does it, or asks first.
    pub fn begin(&mut self, ctx: &egui::Context, w: &mut Window, command: Command) {
        let Some(lead) = w.view.selected() else { return };
        let disk = w.whole();
        if let Some(why) = self.why_not(w, command) {
            let what = match w.view.count() {
                1 => disk.name(lead),
                n => format!("{} items", count_text(n as u64)),
            };
            self.say(because(&what, why), Vec::new(), false);
            return;
        }
        match command {
            Command::Open if disk.is_folder(lead) => w.act(crate::Action::Go(lead)),
            Command::Copy => {
                let paths: Vec<String> = w.view.chosen().map(|n| disk.path(n)).collect();
                ctx.copy_text(paths.join(LINE_END));
            }
            Command::Recycle => {
                let (send, bin) = channel();
                self.preparing = Some((w.target.clone(), bin));
                let path = disk.wide_path(lead).unwrap_or_default();
                let made_up = is_made_up(&w.target);
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    // The folder it is in, as another drive can be shown in a folder.
                    let end = path.iter().rposition(|&u| u == u16::from(b'\\')).map_or(0, |i| i + 1);
                    let _ =
                        send.send(if made_up { Some(PRETENDED) } else { fx_shell::bin_for(&path[..end]) });
                    ctx.request_repaint();
                });
            }
            Command::Open | Command::Reveal | Command::Properties => {
                let name = disk.name(lead);
                let paths = w.view.chosen().filter_map(|n| disk.wide_path(n)).collect();
                self.ask_windows(ctx, command, name, paths);
            }
        }
    }

    /// Shows a page of the internet in the browser.
    pub fn browse(&self, ctx: &egui::Context, address: String) {
        let (ctx, complain) = (ctx.clone(), self.complaints.0.clone());
        std::thread::spawn(move || {
            if let Err(e) = fx_shell::browse(&address) {
                let _ = complain.send(format!("{address} could not be opened. {e}"));
                ctx.request_repaint();
            }
        });
    }

    /// Lets Windows do something in the background, as it can take a while.
    fn ask_windows(&self, ctx: &egui::Context, command: Command, name: String, paths: Vec<Vec<u16>>) {
        let (ctx, complain) = (ctx.clone(), self.complaints.0.clone());
        std::thread::spawn(move || {
            let Some(first) = paths.first() else { return };
            let (result, what) = match command {
                // The root of a drive is in no folder.
                Command::Reveal if cfg!(windows) && fx_shell::split(first).1.is_empty() => (
                    fx_shell::open(&[first, &[u16::from(b'\\')][..]].concat()),
                    here!("shown in Explorer", "shown in Finder"),
                ),
                Command::Reveal => (fx_shell::reveal(&paths), here!("shown in Explorer", "shown in Finder")),
                Command::Properties => (fx_shell::properties(first), "looked up"),
                _ => (fx_shell::open(first), "opened"),
            };
            if let Err(e) = result {
                let _ = complain.send(format!("{name} could not be {what}. {e}"));
                ctx.request_repaint();
            }
        });
    }

    fn open_bin(&self, ctx: &egui::Context) {
        self.open_in_windows(ctx, here!("The Recycle Bin", "The Trash"), fx_shell::open_recycle_bin);
    }

    /// Where Windows removes what it does not need any more.
    pub fn open_storage_settings(&self, ctx: &egui::Context) {
        self.open_in_windows(
            ctx,
            here!("The storage settings of Windows", "System Settings"),
            fx_shell::open_storage_settings,
        );
    }

    fn open_in_windows(&self, ctx: &egui::Context, what: &'static str, open: fn() -> std::io::Result<()>) {
        let (ctx, complain) = (ctx.clone(), self.complaints.0.clone());
        std::thread::spawn(move || {
            if let Err(e) = open() {
                let _ = complain.send(format!("{what} could not be opened. {e}"));
                ctx.request_repaint();
            }
        });
    }

    fn plan(&self, w: &mut Window, bin: Option<Bin>) -> Plan {
        let chosen = tops(w.whole(), w.view.chosen());
        let (mut items, mut stays) = (Vec::new(), Vec::new());
        let known = w.how == How::WholeDrive;
        for node in chosen {
            let disk = w.whole();
            if let Some(why) = self.protected(w, node) {
                stays.push((disk.name(node), why.to_owned()));
                continue;
            }
            let n = node as usize;
            items.push(Chosen {
                node,
                name: disk.name(node),
                place: disk.path(disk.tree.parent[n]),
                bytes: disk.bytes(node),
                is_folder: disk.is_folder(node),
                item: Item {
                    path: disk.wide_path(node).unwrap_or_default(),
                    is_dir: disk.tree.is_dir(node),
                    record: known.then(|| (disk.tree.record[n], disk.tree.sequence[n])),
                },
            });
        }
        items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
        // Windows would delete it for good without a word.
        let mut taken = 0;
        items.retain(|i| {
            let why = match bin {
                None => "The drive has no Recycle Bin, or it is turned off.",
                Some(bin) if w.whole().size(i.node) > bin.limit() => "It is too large for the Recycle Bin.",
                Some(bin) if taken + w.whole().size(i.node) > bin.limit() => {
                    "The Recycle Bin has no room for it together with the others."
                }
                Some(_) => {
                    taken += w.whole().size(i.node);
                    return true;
                }
            };
            stays.push((i.name.clone(), why.to_owned()));
            false
        });
        let nodes: Vec<u32> = items.iter().map(|i| i.node).collect();
        let (freed, linked) = w.freed(&nodes);
        let disk = w.whole();
        let is_live = w.state() == Some(&State::Live) || is_made_up(&w.target);
        Plan {
            target: w.target.clone(),
            disk: disk.id,
            full: bin.is_some_and(|b| b.holds + taken > b.capacity),
            bytes: items.iter().map(|i| i.bytes).sum(),
            files: nodes.iter().map(|&n| u64::from(disk.files(n))).sum(),
            freed,
            linked,
            online: nodes.iter().map(|&n| disk.online_only(n)).sum(),
            hidden: w.disk.is_filtered() && nodes.iter().any(|&n| w.disk.files(n) != disk.files(n)),
            age: (!is_live).then(|| w.as_of.elapsed().unwrap_or_default()),
            items,
            stays,
        }
    }

    /// Shows the dialogs, and what has happened. `w` is the window on the screen.
    pub fn dialogs(&mut self, ctx: &egui::Context, w: Option<&Window>) {
        if self.asking.is_some() {
            let same = self.asking.as_ref().zip(w).is_some_and(|(p, w)| p.target == w.target);
            let answer = if same { self.question(ctx) } else { Some(false) };
            if let Some(yes) = answer
                && let Some(plan) = self.asking.take()
                && yes
            {
                self.start(ctx, plan);
            }
        }
        if self.details {
            self.failures(ctx);
        }
    }

    /// Gives the answer, once there is one.
    fn question(&mut self, ctx: &egui::Context) -> Option<bool> {
        let plan = self.asking.as_ref()?;
        let first_look = std::mem::take(&mut self.first_look);
        let modal = dialog(ctx, "recycle", |ui, palette| {
            let title = if plan.items.is_empty() {
                "Nothing here can be moved".to_owned()
            } else {
                format!("Move {} to the {BIN}?", called(&plan.items))
            };
            headline(ui, &title);
            for i in plan.items.iter().take(LISTED) {
                listed(ui, palette, &i.name, &i.place, &size_text(i.bytes));
            }
            if plan.items.len() > LISTED {
                let more = count_text((plan.items.len() - LISTED) as u64);
                ui.label(RichText::new(format!("and {more} more")).color(palette.quiet));
            }
            ui.add_space(8.0);
            plan.facts().into_iter().for_each(|fact| {
                ui.add(egui::Label::new(fact).wrap());
            });
            if !plan.stays.is_empty() && !plan.items.is_empty() {
                ui.add_space(4.0);
                let text = match plan.stays.len() {
                    1 => "1 item stays where it is".to_owned(),
                    n => format!("{} items stay where they are", count_text(n as u64)),
                };
                ui.label(RichText::new(text).font(theme::strong(13.0)));
            }
            for (name, why) in plan.stays.iter().take(LISTED) {
                ui.add(egui::Label::new(RichText::new(because(name, why)).color(palette.quiet)).wrap());
            }
            ui.add_space(14.0);
            keys::at_right(ui, "answers", |ui| {
                let mut moves = false;
                if !plan.items.is_empty() {
                    let ink = theme::ink_on(palette.accent);
                    let label = RichText::new(MOVE).color(ink);
                    let button = ui.add(Button::new(label).fill(palette.accent));
                    if first_look {
                        button.request_focus();
                    }
                    moves = button.clicked();
                }
                let cancel = ui.button(if plan.items.is_empty() { "Close" } else { "Cancel" });
                if first_look && plan.items.is_empty() {
                    cancel.request_focus();
                }
                moves.then_some(true).or(cancel.clicked().then_some(false))
            })
        });
        modal.inner.or(modal.should_close().then_some(false))
    }

    fn start(&mut self, ctx: &egui::Context, plan: Plan) {
        let (send, results) = channel();
        let items: Vec<Item> = plan.items.iter().map(|i| i.item.clone()).collect();
        let made_up = is_made_up(&plan.target);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let results = if made_up {
                std::thread::sleep(Duration::from_millis(300));
                vec![Ok(()); items.len()]
            } else {
                fx_shell::recycle(&items)
            };
            let _ = send.send(results);
            ctx.request_repaint();
        });
        self.outcome = None;
        self.moving = Some(Moving { plan, results });
    }

    /// Takes note of what has happened in the background. Call once per frame.
    pub fn update(&mut self, ctx: &egui::Context, windows: &mut [Window]) {
        if let Ok(complaint) = self.complaints.1.try_recv() {
            self.tell(complaint);
        }
        if let Some(bin) = self.preparing.as_ref().and_then(|(_, bin)| bin.try_recv().ok())
            && let Some((target, _)) = self.preparing.take()
            && let Some(w) = windows.iter_mut().find(|w| w.target == target)
            && w.view.selected().is_some()
        {
            self.asking = Some(self.plan(w, bin));
            self.first_look = true;
        }
        if let Some(o) = &self.outcome
            && o.failed.is_empty()
        {
            match GOOD_NEWS.checked_sub(o.since.elapsed()) {
                Some(_) if o.is_over() => self.outcome = None,
                Some(left) => ctx.request_repaint_after(left),
                None => self.outcome = None,
            }
        }
        let Some(results) = self.moving.as_ref().and_then(|m| m.results.try_recv().ok()) else { return };
        let Some(Moving { plan, .. }) = self.moving.take() else { return };
        let all = plan.items.len();
        let only = called(&plan.items);
        let mut moved = Vec::new();
        let mut failed = Vec::new();
        for (chosen, result) in plan.items.into_iter().zip(results) {
            match result {
                Ok(()) => moved.push((chosen.node, chosen.item.path)),
                Err(why) => failed.push((chosen, why)),
            }
        }
        let count = moved.len();
        #[cfg(target_os = "macos")]
        let paths = moved.iter().map(|(_, path)| path.clone()).collect();
        let mut freed = failed.is_empty().then_some(plan.freed);
        // Another scan has numbers of its own, and has seen it already.
        if let Some(w) = windows.iter_mut().find(|w| w.target == plan.target && w.whole().id == plan.disk) {
            let nodes: Vec<u32> = moved.iter().map(|(node, _)| *node).collect();
            freed = freed.or_else(|| Some(w.freed(&nodes).0));
            w.recycled(moved);
        }
        let text = match (count, &failed[..]) {
            (0, [(_, why)]) => format!("{only} was not moved. {why}"),
            (0, _) => format!("None of the {only} were moved."),
            (n, []) => {
                let are = if n == 1 { "is" } else { "are" };
                format!("{only} {are} in the {BIN}.")
            }
            (n, _) => {
                format!("{} of {} items went to the {BIN}.", count_text(n as u64), count_text(all as u64))
            }
        };
        self.say(text, failed, count > 0);
        if let (Some(outcome), Some(bytes)) = (&mut self.outcome, freed) {
            outcome.frees = Some((plan.target, bytes));
        }
        #[cfg(target_os = "macos")]
        if let Some(outcome) = &mut self.outcome {
            outcome.moved = paths;
        }
    }

    /// Shows a text in the notice, for a while.
    pub fn tell(&mut self, text: String) {
        self.say(text, Vec::new(), false);
    }

    /// Whether files are on their way to the Recycle Bin.
    pub fn is_moving(&self) -> bool {
        self.moving.is_some()
    }

    fn say(&mut self, text: String, failed: Vec<(Chosen, Refusal)>, any_moved: bool) {
        self.outcome = Some(Outcome {
            text,
            failed,
            any_moved,
            frees: None,
            in_bin: false,
            made: None,
            #[cfg(target_os = "macos")]
            moved: Vec::new(),
            since: Instant::now(),
        });
    }

    /// Says that there is a new file, with a button that shows it.
    pub fn made(&mut self, text: String, path: PathBuf) {
        self.say(text, Vec::new(), false);
        self.outcome.as_mut().expect("just said").made = Some(path);
    }

    /// What goes on or has happened, in front of the panes so that nothing in
    /// them has to move. `middle` is the one in the middle.
    pub fn notice(&mut self, ctx: &egui::Context, middle: egui::Rect, w: Option<&Window>) {
        // On a Mac, a new file can turn out to take up less once it is in the Trash.
        if !cfg!(target_os = "macos") && self.outcome.as_mut().is_some_and(|o| o.has_left_bin(w)) {
            self.outcome = None;
        }
        if self.moving.is_none() && self.busy.is_none() && self.outcome.is_none() {
            return;
        }
        let id = egui::Id::unique("notice");
        let width = egui::AreaState::load(ctx, id).and_then(|s| s.size).map_or(0.0, |s| s.x);
        // If it is too wide, the folders make room and not the buttons on the right.
        let left = (middle.center().x - width / 2.0).min(middle.right() - width - 8.0).max(8.0);
        let area = egui::Area::new(id).order(egui::Order::Middle).pivot(egui::Align2::LEFT_BOTTOM);
        area.fixed_pos(egui::pos2(left, middle.bottom() - 14.0)).show(ctx, |ui| {
            let frame = egui::Frame::popup(ui.style()).inner_margin(egui::Margin::symmetric(14, 9));
            frame.show(ui, |ui| ui.horizontal(|ui| self.say_it(ui, middle.right() - 290.0, w)));
        });
    }

    fn say_it(&mut self, ui: &mut Ui, most: f32, w: Option<&Window>) {
        let ctx = ui.ctx().clone();
        let palette = theme::palette(ui.visuals().dark_mode);
        let line = |ui: &mut Ui, text: &str, width: f32| {
            let g = clipped(ui.painter(), text, theme::regular(13.0), palette.text, width);
            let response = ui.label(g).on_hover_text(text);
            keys::describe(&response, |n| n.set_value(text));
            keys::announce(&response);
        };
        let moving = self.moving.as_ref();
        let moving = moving.map(|m| format!("Moving {} to the {BIN}", called(&m.plan.items)));
        if let Some(text) = moving.as_ref().or(self.busy.as_ref()) {
            ui.add(egui::Spinner::new().size(14.0).color(palette.quiet));
            line(ui, text, most);
            return;
        }
        let Some(outcome) = &self.outcome else { return };
        let mut buttons = Vec::new();
        if outcome.any_moved {
            buttons.push((OPEN_BIN, Press::Bin));
        }
        if outcome.made.is_some() {
            buttons.push((SHOW, Press::RevealMade));
        }
        match &outcome.failed[..] {
            [] => {}
            [_] if !outcome.any_moved => buttons.push((SHOW, Press::Reveal(0))),
            _ => buttons.push(("Why?", Press::Details)),
        }
        buttons.push(("Hide", Press::Hide));
        line(ui, &outcome.full_text(w), most);
        ui.add_space(8.0);
        let pressed = buttons.iter().filter(|(t, _)| ui.button(*t).clicked()).map(|(_, p)| *p).last();
        self.press(&ctx, pressed);
    }

    fn press(&mut self, ctx: &egui::Context, pressed: Option<Press>) {
        match pressed {
            Some(Press::Hide) => {
                self.outcome = None;
                self.details = false;
            }
            Some(Press::Details) => self.details = true,
            Some(Press::Bin) => self.open_bin(ctx),
            Some(Press::RevealMade) => {
                if let Some(path) = self.outcome.as_ref().and_then(|o| o.made.as_ref()) {
                    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let path = path.to_string_lossy().encode_utf16().collect();
                    self.ask_windows(ctx, Command::Reveal, name, vec![path]);
                }
            }
            Some(Press::Reveal(i)) => {
                if let Some((chosen, _)) = self.outcome.as_ref().and_then(|o| o.failed.get(i)) {
                    let path = vec![chosen.item.path.clone()];
                    self.ask_windows(ctx, Command::Reveal, chosen.name.clone(), path);
                }
            }
            None => {}
        }
    }

    /// Lists what was not moved.
    fn failures(&mut self, ctx: &egui::Context) {
        let Some(outcome) = &self.outcome else {
            self.details = false;
            return;
        };
        let modal = dialog(ctx, "not moved", |ui, palette| {
            let title = if outcome.failed.len() == 1 { "This was not moved" } else { "These were not moved" };
            headline(ui, title);
            let mut pressed = None;
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for (i, (chosen, why)) in outcome.failed.iter().enumerate() {
                    listed(ui, palette, &chosen.name, &chosen.place, &size_text(chosen.bytes));
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button(SHOW).clicked() {
                                pressed = Some(Press::Reveal(i));
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let why = RichText::new(why.to_string()).color(palette.quiet);
                                ui.add(egui::Label::new(why).wrap());
                            });
                        });
                    });
                    ui.add_space(8.0);
                }
            });
            ui.add_space(8.0);
            let close =
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.button("Close").clicked());
            (pressed, close.inner)
        });
        let (pressed, close) = modal.inner;
        if close || modal.should_close() {
            self.details = false;
        }
        self.press(ctx, pressed);
    }
}

impl Plan {
    /// What to know before saying yes.
    fn facts(&self) -> Vec<String> {
        if self.items.is_empty() {
            return Vec::new();
        }
        let mut facts = Vec::new();
        let files =
            if self.files == 1 { "1 file".into() } else { format!("{} files", count_text(self.files)) };
        if self.items.len() > 1 || self.items[0].is_folder {
            facts.push(format!("{} in {files}", size_text(self.bytes)));
        }
        if self.linked > 0 {
            let which = if self.linked == 1 {
                "1 file is also in a folder that stays, so its space is not freed.".to_owned()
            } else {
                let count = count_text(self.linked.into());
                format!("{count} files are also in a folder that stays, so their space is not freed.")
            };
            facts.push(which);
        }
        facts.push(match self.freed {
            0 => format!("This frees no space, even once the {BIN} is emptied."),
            bytes => format!("This frees {} once the {BIN} is emptied.", size_text(bytes)),
        });
        if self.full {
            facts.push(
                "The Recycle Bin is almost full. To make room, Windows deletes the oldest things in it for good."
                    .into(),
            );
        }
        if self.hidden {
            facts.push("The search shows only a part of it. Everything inside goes.".into());
        }
        if self.online > 0 {
            let (files, they) =
                if self.online == 1 { ("file is", "It is") } else { ("files are", "They are") };
            let count = count_text(self.online);
            facts.push(format!("{count} {files} kept in the cloud only. {they} deleted there as well."));
        }
        if let Some(age) = self.age {
            facts.push(format!("The sizes are from {}.", start::ago(age)));
        }
        facts
    }
}

/// `34.2 GB, changed 2024-05-01`, or the like.
fn about(disk: &Disk, node: u32) -> String {
    if let Some(was) = disk.was(node) {
        return fate_in_full(was);
    }
    let size = size_text(disk.bytes(node));
    if disk.is_folder(node) {
        return format!("{size} in {} files", count_text(disk.files(node).into()));
    }
    match date_text(disk.tree.modified[node as usize]) {
        Some(date) => format!("{size}, changed {date}"),
        None => size,
    }
}

fn dialog<T>(
    ctx: &egui::Context,
    id: &str,
    contents: impl FnOnce(&mut Ui, &Palette) -> T,
) -> egui::ModalResponse<T> {
    egui::Modal::new(egui::Id::unique(id)).show(ctx, |ui| {
        ui.set_width(460.0_f32.min(ui.ctx().content_rect().width() - 80.0));
        egui::Frame::new()
            .inner_margin(14.0)
            .show(ui, |ui| {
                let palette = theme::palette(ui.visuals().dark_mode);
                contents(ui, palette)
            })
            .inner
    })
}

/// Why nothing happens to something. The names of drives end with a colon already.
fn because(name: &str, why: &str) -> String {
    format!("{}: {why}", name.trim_end_matches(':'))
}

/// What a dialog is about, also for screen readers.
fn headline(ui: &mut Ui, text: &str) {
    ui.ctx().accesskit_node_builder(ui.unique_id(), |n| {
        n.set_role(egui::Role::Dialog);
        n.set_label(text);
    });
    ui.add(egui::Label::new(RichText::new(text).font(theme::strong(18.0))).wrap());
    ui.add_space(8.0);
}

/// A name, where it is, and its size.
fn listed(ui: &mut Ui, palette: &Palette, name: &str, place: &str, size: &str) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), egui::Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{name}, {size}, in {place}"))
    });
    let painter = ui.painter_at(rect);
    let y = rect.center().y;
    let right = clipped(&painter, size, theme::regular(13.0), palette.text, 100.0);
    let room = rect.width() - right.size().x - 16.0;
    let left = clipped(&painter, name, theme::regular(13.0), palette.text, room);
    let rest = room - left.size().x - 10.0;
    let after = rect.left() + left.size().x + 10.0;
    let put = |x: f32, align, galley, color| {
        crate::treemap::text_at(&painter, egui::pos2(x, y), align, galley, color);
    };
    put(rect.right(), egui::Align2::RIGHT_CENTER, right, palette.text);
    put(rect.left(), egui::Align2::LEFT_CENTER, left, palette.text);
    if rest > 60.0 {
        let place = clipped(&painter, place, theme::regular(12.0), palette.quiet, rest);
        put(after, egui::Align2::LEFT_CENTER, place, palette.quiet);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Action;
    use crate::window::made_up;

    /// Frames go by until it is so.
    fn wait(actions: &mut Actions, w: &mut Window, until: impl Fn(&Actions) -> bool) {
        let ctx = egui::Context::default();
        let start = Instant::now();
        while !until(actions) {
            assert!(start.elapsed() < Duration::from_secs(20));
            actions.update(&ctx, std::slice::from_mut(w));
            w.update(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn find(w: &Window, path: &str) -> u32 {
        let names: Vec<_> = path.split('\\').collect();
        let tree = &w.disk.tree;
        names.iter().fold(tree.root, |at, name| {
            tree.children(at)
                .find(|&n| tree.name(n) == name.as_bytes())
                .unwrap_or_else(|| panic!("no {name}"))
        })
    }

    #[test]
    fn what_can_go_to_the_recycle_bin_does() {
        let ctx = egui::Context::default();
        let mut w = made_up(20_000);
        let mut actions = Actions::default();
        let games = find(&w, r"Program Files (x86)\Game Library");
        let largest_first = |w: &Window| {
            let mut all: Vec<u32> = w.disk.children(games).collect();
            all.sort_by_key(|&n| std::cmp::Reverse(w.disk.bytes(n)));
            all
        };
        let all = largest_first(&w);
        let (large, small, inside) = (all[0], all[all.len() - 1], w.disk.children(all[all.len() - 1]).next());
        assert!(w.disk.size(large) > PRETENDED.capacity);
        let paging = find(&w, "pagefile.sys");
        for n in [large, small, paging, inside.unwrap()] {
            w.act(Action::Toggle(n));
        }
        let bytes = w.disk.bytes(small);
        let before = w.disk.bytes(w.disk.tree.root);
        actions.begin(&ctx, &mut w, Command::Recycle);
        assert!(actions.why_not(&w, Command::Recycle).is_some(), "one at a time");
        wait(&mut actions, &mut w, |a| a.asking.is_some());
        let plan = actions.asking.take().unwrap();
        // The one inside goes with its folder.
        assert_eq!(plan.items.iter().map(|i| i.node).collect::<Vec<_>>(), [small]);
        let stays: Vec<_> = plan.stays.iter().map(|(name, _)| name.clone()).collect();
        assert!(
            stays.len() == 2 && stays.contains(&w.disk.name(large)) && stays.contains(&"pagefile.sys".into())
        );
        assert_eq!((plan.bytes, plan.freed, plan.linked), (bytes, bytes, 0));
        assert_eq!(plan.items[0].item.path, w.disk.path(small).encode_utf16().collect::<Vec<_>>());

        actions.start(&ctx, plan);
        wait(&mut actions, &mut w, |a| a.outcome.is_some());
        let outcome = actions.outcome.as_ref().unwrap();
        assert!(
            outcome.any_moved
                && outcome.failed.is_empty()
                && outcome.text.contains(&format!("is in the {BIN}"))
        );
        w.update(&ctx);
        assert_eq!(w.disk.bytes(w.disk.tree.root), before - bytes);
        let marks: Vec<u32> = w.disk.gone_from(games).map(|(n, _)| n).collect();
        assert!(marks.len() == 1 && w.disk.was(marks[0]).unwrap().recycled);
        // It is still selected, and so is what stays.
        let mut chosen: Vec<u32> = w.view.chosen().collect();
        chosen.sort_unstable();
        let mut expected = vec![large, paging, marks[0]];
        expected.sort_unstable();
        assert_eq!(chosen, expected);
        w.act(Action::Select(marks[0]));
        assert!(actions.why_not(&w, Command::Recycle).unwrap().contains("already"));
        actions.begin(&ctx, &mut w, Command::Recycle);
        assert!(actions.preparing.is_none() && actions.outcome.unwrap().text.contains("already"));
    }

    #[test]
    fn emptying_the_bin_frees_all_that_is_in_it() {
        let ctx = egui::Context::default();
        let mut w = made_up(20_000);
        let before = w.in_bin().unwrap();
        let rest = w.unaccounted();
        assert!(before > 0 && rest.is_some());
        let mut all = before;
        for path in [r"Users\Anna\Videos\2022", r"Users\Anna\.nuget"] {
            let mut actions = Actions::default();
            let folder = find(&w, path);
            let own = w.disk.bytes(folder);
            all += own;
            w.act(Action::Select(folder));
            let plan = actions.plan(&mut w, Some(Bin { capacity: 1 << 50, holds: 0 }));
            let frees = format!("This frees {} once the {BIN} is emptied.", size_text(own));
            assert!(plan.facts().contains(&frees), "{:?}", plan.facts());
            actions.start(&ctx, plan);
            wait(&mut actions, &mut w, |a| a.outcome.is_some());
            w.update(&ctx);
            assert_eq!(w.in_bin(), Some(all));
            // It has only moved, so as much is in use as before.
            assert_eq!(w.unaccounted(), rest);
            let mut outcome = actions.outcome.unwrap();
            let text = outcome.full_text(Some(&w));
            assert!(text.ends_with(&format!("Emptying it frees {} in all.", size_text(all))), "{text}");
            // Nobody knows what else is in there.
            let text = outcome.full_text(None);
            assert!(text.ends_with(&format!("That frees {} once it is emptied.", size_text(own))), "{text}");
            // Emptied since, or as good as that.
            let other = made_up(20_000);
            assert!(!outcome.has_left_bin(None) && !outcome.has_left_bin(Some(&w)));
            assert_eq!(outcome.has_left_bin(Some(&other)), own > before);
            assert_eq!(own > before, path.ends_with("2022"));
        }
        assert!(all > before + (1 << 30));
    }

    #[test]
    fn without_a_recycle_bin_everything_stays() {
        let mut w = made_up(20_000);
        let actions = Actions::default();
        let film = find(&w, r"Users\Anna\Videos");
        w.act(Action::Select(film));
        let plan = actions.plan(&mut w, None);
        assert!(plan.items.is_empty() && plan.stays.len() == 1 && plan.freed == 0);
        assert!(plan.facts().is_empty());
        let full = Bin { capacity: 1 << 40, holds: (1 << 40) - 5 };
        let plan = actions.plan(&mut w, Some(full));
        assert!(plan.full && plan.items.len() == 1 && !plan.hidden);
        assert_eq!(plan.files, u64::from(w.disk.files(film)));
    }
}
