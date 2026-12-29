//! The result of one scan and how the user looks at it.

use crate::disk::Disk;
use crate::scan::{Found, How, Target};
use crate::{layout, summary, theme, tree, treemap};
use eframe::egui::{self, RichText, Ui};
use fx_index::NONE;
use std::collections::HashMap;
use std::time::{Duration, Instant};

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
    while at != NONE {
        if layout::follow(disk, at) == at || disk.tree.parent[at as usize] == NONE {
            return Some(at);
        }
        at = disk.tree.parent[at as usize];
    }
    None
}

pub struct Window {
    pub target: Target,
    pub disk: Disk,
    pub how: How,
    pub complete: bool,
    pub took: Duration,
    pub finished: Instant,
    /// The user does not want to be told how the scan went.
    pub notice_hidden: bool,
    pub view: View,
    pub tree: tree::Tree,
    pub treemap: treemap::Treemap,
    pub summary: summary::Summary,
}

impl Window {
    pub fn new(target: Target, found: Found) -> Self {
        let Found { disk, how, took, complete } = found;
        let root = disk.tree.root;
        Self {
            view: View { location: root, selected: None, color_by: ColorBy::Type, highlight: None },
            tree: tree::Tree::new(&disk),
            treemap: Default::default(),
            summary: summary::Summary::new(&disk, root),
            finished: Instant::now(),
            notice_hidden: false,
            target,
            disk,
            how,
            complete,
            took,
        }
    }

    /// Shows the same place in the same way as `old`, an earlier look at the
    /// same drive, as far as it is still there.
    pub fn continue_from(&mut self, old: &Self) {
        let location = old.disk.ancestors(old.view.location);
        let wanted = old.tree.expanded().chain(old.view.selected).chain(location.iter().copied());
        let same = find_again(&old.disk, &self.disk, wanted);
        let here = location.iter().rev().find_map(|n| same.get(n).copied());
        self.view.location = here.filter(|&n| self.disk.is_folder(n)).unwrap_or(self.disk.tree.root);
        self.view.selected = old.view.selected.and_then(|n| same.get(&n).copied());
        self.view.color_by = old.view.color_by;
        self.view.highlight = old.view.highlight;
        let open = old.tree.expanded().filter_map(|n| same.get(&n).copied());
        self.tree.continue_from(&old.tree, &self.disk, open, self.view.selected);
        self.summary = summary::Summary::new(&self.disk, self.view.location);
    }

    /// The folder with this path below the root. Upper and lower case do not matter.
    pub fn find(&self, names: &[String]) -> Option<u32> {
        let tree = &self.disk.tree;
        names.iter().try_fold(tree.root, |at, name| {
            let name = name.to_lowercase();
            let same = |&n: &u32| String::from_utf8_lossy(tree.name(n)).to_lowercase() == name;
            tree.children(at).filter(|&n| self.disk.is_folder(n)).find(same)
        })
    }

    pub fn act(&mut self, action: Action) {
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

    pub fn breadcrumbs(&mut self, ui: &mut Ui) {
        let palette = theme::palette(ui.visuals().dark_mode);
        let path = self.disk.ancestors(self.view.location);
        let mut go = None;
        for (i, &node) in path.iter().enumerate() {
            ui.label(RichText::new("›").color(palette.quiet));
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

    /// Bytes in use on the drive that belong to nothing in the tree. Negative
    /// if the tree adds up to more, which only an estimate can.
    pub fn unaccounted(&self) -> Option<i64> {
        let (_, used) = self.disk.capacity?;
        Some(used as i64 - self.disk.bytes(self.disk.tree.root) as i64)
    }
}

/// Finds files and folders of one tree in another by their paths.
fn find_again(old: &Disk, new: &Disk, wanted: impl Iterator<Item = u32>) -> HashMap<u32, u32> {
    // Everything on the way there has to be found too.
    let mut by_parent = HashMap::<u32, HashMap<&[u8], u32>>::new();
    for mut node in wanted {
        loop {
            let parent = old.tree.parent[node as usize];
            if parent == NONE {
                break;
            }
            let siblings = by_parent.entry(parent).or_default();
            if siblings.insert(old.tree.name(node), node).is_some() {
                break;
            }
            node = parent;
        }
    }
    let mut found = HashMap::from([(old.tree.root, new.tree.root)]);
    let mut todo = vec![(old.tree.root, new.tree.root)];
    while let Some((from, to)) = todo.pop() {
        let Some(names) = by_parent.get(&from) else { continue };
        for child in new.tree.children(to) {
            if let Some(&node) = names.get(new.tree.name(child)) {
                found.insert(node, child);
                todo.push((node, child));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Why;

    fn window(files: u32) -> Window {
        let disk = crate::synthetic::disk(files);
        let how = How::FolderByFolder(Why::NoOtherWay);
        Window::new(Target::MadeUp(files), Found { disk, how, took: Duration::ZERO, complete: true })
    }

    #[test]
    fn a_new_scan_keeps_the_place() {
        let mut old = window(20_000);
        let place = old.find(&["Users", "Anna", "AppData", "Local", "Packages"].map(String::from)).unwrap();
        old.act(Action::Go(place));
        old.view.color_by = ColorBy::Age;
        // The bulk differs in number, the folders are the same.
        let mut new = window(30_000);
        new.continue_from(&old);
        assert_eq!(new.disk.path(new.view.location), old.disk.path(place));
        assert_eq!(new.view.selected, Some(new.view.location));
        assert!(new.view.color_by == ColorBy::Age);
        let paths = |w: &Window| {
            let mut paths: Vec<_> = w.tree.expanded().map(|n| w.disk.path(n)).collect();
            paths.sort();
            paths
        };
        assert_eq!(paths(&new), paths(&old));
    }

    #[test]
    fn what_is_gone_leads_to_the_folder_above() {
        let mut old = window(20_000);
        let users = old.find(&["users".into()]).unwrap();
        let anna = old.find(&["Users".into(), "ANNA".into()]).unwrap();
        assert_eq!(old.disk.tree.parent[anna as usize], users);
        assert!(old.find(&["Users".into(), "Nobody".into()]).is_none());
        old.act(Action::Go(anna));
        // The same drive, but the folder has another name now.
        let mut new = window(20_000);
        let at = new.disk.tree.name_offset[anna as usize] as usize;
        new.disk.tree.names[at] = b'E';
        new.continue_from(&old);
        assert_eq!(new.view.location, users);
        assert_eq!(new.view.selected, None);
    }
}
