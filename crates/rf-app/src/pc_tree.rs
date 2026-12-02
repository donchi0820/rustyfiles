//! The folder tree of the PC section (this fork's own): the drives and the devices of this computer, each opened to its folders.
//!
//! It began as a copy of the upstream's `sidebar_tree.rs` (the "Klasörler" tree) and is kept apart from it on purpose: the
//! upstream's tree goes its own way, and this one is the fork's to shape. What is different here: the roots are the drives
//! (no Google Drive volume while the cloud places are shown, no profile folder) and the devices, in an order of their own
//! that a drag changes; a device's folders are listed by the shell; there is no sideways bar and no glass lens. The model is
//! still `rf_core::navtree::NavTree`.
//!
//! A child module of `workspace` (see the `#[path]` line there), as `sidebar_tree` is.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc;
use rf_core::navtree::{Change, DirItem, ListFailure, LoadRequest, NavTree, NodeId, RootKind, RootSpec, Row, RowKind, SLOW_LOAD_MS, TreeFilter, TreeKey, norm, scroll_goal, visible_range};
use rf_win::DriveKind;
use rf_win::listing::ListError;
use rf_win::watch::DirWatch;

use super::*;

/// Height of one tree row. Fixed, so that the rows on the screen can be worked out from the scroll position.
const ROW_H: f32 = 30.;
/// Pixels of indent per level: every level, however deep.
const INDENT: f32 = 16.;
/// Past this level a row's tooltip has its whole name (the deep rows are the ones whose names are cut short).
const TOOLTIP_PAST_LEVEL: u16 = 6;
/// The room a row's name keeps when the tree is moved sideways for the row.
const NAME_ROOM: f32 = 96.;
/// What stands between a row's indent and its name (the row's padding, the chevron, the icon and their gaps), and after the name.
const ROW_LEAD: f32 = 8. + 16. + 4. + 16. + 4.;
const ROW_TAIL: f32 = 8.;
/// How long the tree's move sideways takes.
const SLIDE_MS: f32 = 180.;

/// A row's indent for its depth: a folder's children stand to the right of it at every depth.
///
/// HISTORY (issue 32, with a picture beside Explorer's tree: "the indentation is just at the same level as the parent folder ...
/// usually deeper levels"). Until 0.8.1 every row past the sixth level stood at the SAME indent, so that names kept room in a
/// narrow sidebar: what was in what could not be read. 0.8.2 gave six more levels half a step each. Now every level has the whole
/// step, and a tree too deep for the sidebar's width is moved sideways instead, as Explorer's is ([`sideways_goal`]).
fn indent_of(depth: u16) -> f32 {
    INDENT * f32::from(depth)
}

/// How far the tree stands moved to the left so that a row with this indent can be read in a tree `width` wide: its name keeps
/// [`NAME_ROOM`] and its chevron is not cut off. The least movement from where the tree stands now (`cur`), as the scroll to a row
/// is; where both cannot be had (a very narrow sidebar) the row's start wins. 0: not moved. A tree that is not measured yet stays.
fn sideways_goal(cur: f32, indent: f32, width: f32) -> f32 {
    if width <= 1.0 {
        return cur.max(0.0);
    }
    let most = indent.max(0.0);
    let least = (indent + ROW_LEAD + NAME_ROOM + ROW_TAIL - width).clamp(0.0, most);
    cur.clamp(least, most)
}

/// The furthest the tree may stand moved: what its deepest row needs. A move by hand is held to it, and a tree whose deep branches
/// were closed goes back to it.
fn sideways_most(deepest: u16, width: f32) -> f32 {
    sideways_goal(0.0, indent_of(deepest), width.max(0.0)) * f32::from(u8::from(width > 1.0))
}

/// The tree's place sideways: how far it is moved to the left, and the slide that takes it there.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Slide {
    from: f32,
    to: f32,
    since: Option<Instant>,
}

impl Slide {
    const REST: Slide = Slide { from: 0.0, to: 0.0, since: None };

    /// Where the tree is now, and whether it is still on its way.
    fn at(&self, now: Instant) -> (f32, bool) {
        let Some(since) = self.since else { return (self.to, false) };
        let x = now.saturating_duration_since(since).as_secs_f32() * 1000.0 / SLIDE_MS;
        if x >= 1.0 { (self.to, false) } else { (self.from + (self.to - self.from) * rf_win::dock::spring::curve_with(x, 0.0), true) }
    }

    /// Sends it to `to`: from where it is at this moment (a slide that is turned around does not jump), or at once.
    fn go(&mut self, to: f32, now: Instant, animated: bool) {
        if (to - self.to).abs() < 0.5 {
            return;
        }
        *self = Slide { from: self.at(now).0, to, since: animated.then_some(now) };
    }
}
/// How long a slow listing's spinner pulses (three pulses), then it stands still: a listing that hangs (an offline share) must not
/// keep the window drawing.
const WAIT_PULSE_MS: u64 = 2700;
/// Rows drawn above and below the window of the screen, so that a quick scroll does not show holes.
const OVERSCAN: usize = 6;
/// Rows drawn before the scroll area has been measured (the first frame).
const FIRST_FRAME_ROWS: usize = 40;

/// What the window has to do for the tree.
pub enum PcTreeEvent {
    /// A click, Enter: show this place in the active pane. The focus stays in the tree.
    Navigate(Location),
    /// Ctrl+click, middle click: open it in a new tab.
    OpenTab(Location),
    /// Right click: the same menu a sidebar folder gets (Shift held: Windows' own menu, as on the sidebar's rows).
    Menu(PathBuf),
    /// The menu key, Shift+F10: the sidebar's folder menu next to the row (the point), never Windows' classic menu.
    KeyMenu(PathBuf, Point<Pixels>),
    /// Escape, Tab: give the focus back to the file list.
    Leave,
    /// The eject button of a USB stick's or a disc's root row: remove that drive safely.
    Eject(char),
    /// A root was dropped on another root (their keys in the saved order): it takes that root's place.
    MoveRoot(String, String),
}

enum Msg {
    Changes(PathBuf, Vec<Change>),
    Rescan(PathBuf),
}

/// What is the same for every row of one frame.
#[derive(Clone, Copy)]
struct Frame {
    /// The row that stands for the open folder, and whether it is the folder's own row.
    mark: Option<(usize, bool)>,
    focused: bool,
    now: u64,
    /// How far the tree is moved to the left in this frame (see `sideways_goal`).
    aside: f32,
}

#[derive(Clone, Copy)]
struct Goal {
    row: usize,
    /// After the open folder changed: the row goes to the upper third unless it is on the screen already.
    /// After a key: the least movement that shows it.
    centre: bool,
    tries: u8,
}

pub struct PcTree {
    model: NavTree,
    places: Entity<Places>,
    /// The window's icons: a customised folder's own icon on its row.
    images: Entity<crate::image_cache::ImageCache>,
    /// The sidebar's scroll area: the tree is part of its content and scrolls with it.
    scroll: ScrollHandle,
    focus: FocusHandle,
    /// Where the top of the tree is in the scroll area's content, in pixels (measured at every paint).
    tree_top: Rc<Cell<f32>>,
    /// The tree's width (measured with `tree_top`).
    tree_w: Rc<Cell<f32>>,
    /// How far the tree is moved to the left for a deep row (see `sideways_goal`).
    slide: Slide,
    /// What the tree was last moved for: the open folder's row and the keyboard's row (node and depth), and the width it had.
    slid_marked: Option<(NodeId, u16)>,
    slid_cursor: Option<(NodeId, u16)>,
    slid_width: f32,
    /// The deepest level among the rows, with the number of rows it was counted for.
    deepest: (usize, u16),
    epoch: Instant,
    goal: Option<Goal>,
    last_roots: Vec<(PathBuf, String, RootKind)>,
    /// Another row of the sidebar (a pinned folder, a drive) already shows the open folder as selected: the tree then draws no
    /// selection and no mark of its own, so the sidebar never has two selected rows.
    shown_elsewhere: bool,
    /// The selected row was among the rows built at the last paint (the rows are virtualised: a selected row that is scrolled far
    /// out of view is not built, carries no probe, and must not hold the lens, which would stay where it last was).
    selected_in_view: bool,
    /// The roots as drawn now, by their key in the saved order (`sidebar_item_order["pc"]`), for a root dragged onto another.
    root_keys: Vec<String>,
    /// The open folder and the follow setting the model was last told about.
    followed: Option<(Option<PathBuf>, bool)>,
    watchers: HashMap<String, DirWatch>,
    pending_watch: HashSet<String>,
    wanted: HashSet<String>,
    tx: mpsc::UnboundedSender<Msg>,
    _rx_task: gpui_kit::Task<()>,
    _subs: Vec<gpui_kit::Subscription>,
}

impl EventEmitter<PcTreeEvent> for PcTree {}

/// The section's key in the settings (its place, its fold, its name, its colour, the order of its roots).
pub(super) const SECTION: &str = "pc";

/// How a root is named in the saved order.
fn root_key(path: &Path) -> String {
    crate::sidebar_order::key_of(&path.to_string_lossy())
}

/// A place the shell lists and the file system does not (a phone, a camera and what is in them): its "path" is its shell name.
fn is_shell(path: &Path) -> bool {
    path.to_string_lossy().starts_with("::")
}

/// The folders of a shell folder. A child is named by what its shell name has after its parent's, so that the model's
/// "parent joined with the name" is the child's shell name again; one whose name does not go on from its parent's is left out.
fn list_shell_folders(path: &Path) -> Result<Vec<DirItem>, ListFailure> {
    let parent = path.to_string_lossy().into_owned();
    let lead = format!("{}\\", parent.trim_end_matches('\\'));
    let mut out = Vec::new();
    let r = rf_win::shellfolder::list(&parent, &|| false, &mut |batch| {
        for c in batch.into_iter().filter(|c| c.is_folder) {
            let has_lead = c.parsing.len() > lead.len() && c.parsing.is_char_boundary(lead.len()) && c.parsing[..lead.len()].eq_ignore_ascii_case(&lead);
            if has_lead {
                out.push(DirItem { name: c.parsing[lead.len()..].to_string(), label: Some(c.name), hidden: false, system: false, own_icon: false });
            } else {
                log::warn!("pc tree: {} is not under {parent}", c.parsing);
            }
        }
    });
    match r {
        Ok(_) => Ok(out),
        Err(e) => Err(ListFailure::Other(crate::i18n::td(&e.to_string()))),
    }
}

/// The folders of a folder, on a worker thread.
fn list_folders(path: &Path) -> Result<Vec<DirItem>, ListFailure> {
    if is_shell(path) {
        return list_shell_folders(path);
    }
    let mut out = Vec::new();
    let r = rf_win::list_dir(path, 4096, &|| false, &mut |batch| {
        out.extend(batch.iter().filter(|e| e.is_dir()).map(dir_item));
    });
    match r {
        Ok(_) => Ok(out),
        Err(ListError::NotFound) => Err(ListFailure::NotFound),
        Err(e) => Err(ListFailure::Other(crate::i18n::td(&e.to_string()))),
    }
}

/// What the watcher's names are now: a folder (with its flags) or nothing the tree shows (gone, or a file). `Err`: it can't be told
/// (the folder itself went, no access...) and the folder is listed again instead.
fn read_changes(dir: &Path, names: Vec<String>) -> Result<Vec<Change>, ListError> {
    names
        .into_iter()
        .map(|n| {
            rf_win::stat_entry(dir, &n).map(|e| match e {
                Some(e) if e.is_dir() => Change { name: e.name.to_string(), item: Some(dir_item(&e)) },
                _ => Change { name: n, item: None },
            })
        })
        .collect()
}

fn dir_item(e: &rf_core::Entry) -> DirItem {
    DirItem {
        name: e.name.to_string(),
        label: e.label.as_deref().map(str::to_string),
        hidden: e.is_hidden(),
        system: e.is_system(),
        own_icon: rf_win::thumbs::folder_has_own_icon(e.attrs),
    }
}

fn root_kind(k: DriveKind) -> RootKind {
    match k {
        DriveKind::Removable => RootKind::Removable,
        DriveKind::Network => RootKind::Network,
        DriveKind::Optical => RootKind::Optical,
        _ => RootKind::Fixed,
    }
}

/// Freedesktop names for tree roots, so a drive row is a disk or a CD rather than a folder.
fn root_icon_names(kind: RootKind) -> &'static [&'static str] {
    match kind {
        RootKind::Profile => &["user-home", "folder-home"],
        RootKind::Fixed => &["drive-harddisk", "drive-harddisk-system"],
        RootKind::Removable => &["drive-removable-media", "drive-harddisk-usb", "drive-harddisk"],
        RootKind::External => &["drive-harddisk-usb", "drive-harddisk"],
        RootKind::Network => &["network-server", "folder-remote"],
        RootKind::Optical => &["drive-optical", "drive-cdrom"],
    }
}

impl PcTree {
    fn new(places: Entity<Places>, images: Entity<crate::image_cache::ImageCache>, scroll: ScrollHandle, cx: &mut Context<Self>) -> Self {
        let (tx, mut rx) = mpsc::unbounded::<Msg>();
        let task = cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                if this.update(cx, |t, cx| t.on_msg(msg, cx)).is_err() {
                    break;
                }
            }
        });
        // drives come and go: the roots follow the sidebar's own list of places
        let sub = cx.observe(&places, |t, _, cx| t.refresh_roots(cx));
        let tags_sub = cx.observe_global::<crate::tags::Tags>(|_, cx| cx.notify());
        // (the settings keep the order of the roots, and say whether a Google Drive volume stands with the cloud places)
        let theme_sub = cx.observe_global::<crate::settings::Settings>(|t, cx| {
            t.refresh_roots(cx);
            cx.notify();
        });
        let mut this = Self {
            model: NavTree::new(),
            places,
            images,
            scroll,
            focus: cx.focus_handle(),
            tree_top: Rc::new(Cell::new(0.)),
            tree_w: Rc::new(Cell::new(0.)),
            slide: Slide::REST,
            slid_marked: None,
            slid_cursor: None,
            slid_width: 0.,
            deepest: (0, 0),
            epoch: Instant::now(),
            goal: None,
            last_roots: Vec::new(),
            shown_elsewhere: false,
            selected_in_view: true,
            root_keys: Vec::new(),
            followed: None,
            watchers: HashMap::new(),
            pending_watch: HashSet::new(),
            wanted: HashSet::new(),
            tx,
            _rx_task: task,
            _subs: vec![sub, tags_sub, theme_sub],
        };
        this.refresh_roots(cx);
        this
    }

    fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// The drives and the devices of this computer, in the order their user gave them. A Google Drive volume is none of them
    /// while the cloud places are shown (it stands there), and neither is the profile folder.
    fn refresh_roots(&mut self, cx: &mut Context<Self>) {
        let places = self.places.read(cx);
        if !places.loaded {
            return;
        }
        let (cloud_shown, order) = {
            let s = cx.global::<crate::settings::Settings>();
            (!s.sidebar_hidden.iter().any(|h| h == "cloud"), s.sidebar_item_order.get(SECTION).cloned().unwrap_or_default())
        };
        let mut specs = Vec::new();
        for d in places.drives.iter().filter(|d| !(cloud_shown && crate::places::is_google_drive(d))) {
            // (an external hard disk is a fixed disk to Windows; it gets the eject button all the same, discussion 762)
            let kind = if d.external { RootKind::External } else { root_kind(d.kind) };
            specs.push(RootSpec { path: d.root.clone(), label: crate::places::drive_name(d), kind });
        }
        // a phone or a camera is a root as a drive is: its place is its shell name, listed by the shell (see `list_folders`)
        for d in &places.devices {
            specs.push(RootSpec { path: PathBuf::from(&d.parsing), label: d.name.clone(), kind: RootKind::Removable });
        }
        let specs = crate::sidebar_order::ordered(specs, &order, |s| root_key(&s.path));
        let key: Vec<(PathBuf, String, RootKind)> = specs.iter().map(|s| (s.path.clone(), s.label.clone(), s.kind)).collect();
        if key == self.last_roots {
            return;
        }
        self.last_roots = key;
        self.root_keys = specs.iter().map(|s| root_key(&s.path)).collect();
        let reqs = self.model.set_roots(specs, self.now());
        self.start_loads(reqs, cx);
        self.after_change(cx);
    }

    /// Called by the window at every frame the section is drawn: the settings that shape the tree and the open folder.
    pub fn sync(&mut self, cur: Option<&Path>, shown_elsewhere: bool, cx: &mut Context<Self>) {
        if self.shown_elsewhere != shown_elsewhere {
            self.shown_elsewhere = shown_elsewhere;
            cx.notify();
        }
        let s = cx.global::<crate::settings::Settings>();
        let filter = TreeFilter { show_hidden: s.show_hidden, show_system: s.show_system_files, dot_hidden: !s.show_dot_files };
        // (a place the sidebar already shows selected, a pinned Desktop, is not opened in the tree as well: Discord, 2026-11-29, a click
        // on the pinned Desktop unfolded the whole user folder below)
        let follow = s.sidebar_tree_follow && !shown_elsewhere;
        let mut changed = self.model.set_filter(filter);
        let key = (cur.map(Path::to_path_buf), follow);
        if self.followed.as_ref() != Some(&key) {
            self.followed = Some(key);
            let reqs = self.model.follow(cur, self.now(), follow);
            self.start_loads(reqs, cx);
            changed = true;
        }
        if changed {
            self.after_change(cx);
        }
    }

    fn after_change(&mut self, cx: &mut Context<Self>) {
        self.sync_watchers(cx);
        cx.notify();
    }

    fn start_loads(&mut self, reqs: Vec<LoadRequest>, cx: &mut Context<Self>) {
        for req in reqs {
            let path = req.path.clone();
            let work = cx.background_spawn(async move { list_folders(&path) });
            cx.spawn(async move |this, cx| {
                let result = work.await;
                let _ = this.update(cx, |t, cx| t.finish_load(req, result, cx));
            })
            .detach();
        }
        if self.model.any_loading() {
            // wake up once the first listing has taken long enough to show the spinner
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(SLOW_LOAD_MS + 30)).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
    }

    fn finish_load(&mut self, req: LoadRequest, result: Result<Vec<DirItem>, ListFailure>, cx: &mut Context<Self>) {
        let more = self.model.apply_listing(&req, result, self.now());
        self.start_loads(more, cx);
        self.after_change(cx);
    }

    fn on_msg(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Changes(dir, changes) => {
                if self.model.apply_changes(&dir, changes) {
                    self.after_change(cx);
                }
            }
            Msg::Rescan(dir) => {
                let reqs = self.model.rescan(&dir);
                self.start_loads(reqs, cx);
            }
        }
    }

    /// These folders changed and their watchers may not have said so: the ones the tree has listed are listed again.
    pub(super) fn reread(&mut self, dirs: &[PathBuf], cx: &mut Context<Self>) {
        for dir in dirs {
            let reqs = self.model.rescan(dir);
            self.start_loads(reqs, cx);
        }
    }

    /// One watcher per open folder (never more than the model allows), none for closed ones.
    fn sync_watchers(&mut self, cx: &mut Context<Self>) {
        // (the shell's places can't be watched: a phone's folders are read again when they are opened again)
        let want: HashMap<String, PathBuf> = self.model.watch_set().into_iter().filter(|p| !is_shell(p)).map(|p| (norm(&p), p)).collect();
        self.watchers.retain(|k, _| want.contains_key(k));
        self.pending_watch.retain(|k| want.contains_key(k));
        self.wanted = want.keys().cloned().collect();
        for (key, path) in want {
            if self.watchers.contains_key(&key) || !self.pending_watch.insert(key.clone()) {
                continue;
            }
            let tx = self.tx.clone();
            // Opening the directory handle can block (an offline share): not on the UI thread.
            let setup = cx.background_spawn(async move {
                let dir = path.clone();
                rf_win::watch::watch_dir_changes(&path, Duration::from_millis(250), move |ch| {
                    // read on the watcher's own thread: which names are folders now
                    let msg = if ch.rescan || ch.names.is_empty() {
                        Msg::Rescan(dir.clone())
                    } else {
                        match read_changes(&dir, ch.names) {
                            Ok(c) => Msg::Changes(dir.clone(), c),
                            Err(_) => Msg::Rescan(dir.clone()),
                        }
                    };
                    let _ = tx.unbounded_send(msg);
                })
                .map_err(|e| log::warn!("tree watch {path:?}: {e}"))
                .ok()
            });
            cx.spawn(async move |this, cx| {
                let w = setup.await;
                let _ = this.update(cx, |t, _| {
                    t.pending_watch.remove(&key);
                    if let Some(w) = w
                        && t.wanted.contains(&key)
                    {
                        t.watchers.insert(key, w);
                    }
                });
            })
            .detach();
        }
    }

    // ---- the user ----------------------------------------------------------------------------

    fn follow_setting(&self, cx: &App) -> bool {
        cx.global::<crate::settings::Settings>().sidebar_tree_follow
    }

    /// The place of a row for the window: a folder by its path, a device's by its shell name and the name it is shown with.
    fn place_of(&self, id: NodeId) -> Option<Location> {
        let path = self.model.path_of(id)?;
        if !is_shell(path) {
            return Some(Location::Path(path.to_path_buf()));
        }
        let parsing = path.to_string_lossy().into_owned();
        let name = self
            .model
            .row_index(id)
            .and_then(|i| self.model.rows().get(i))
            .map(|row| self.model.info(row, self.now()).label.to_string())
            .unwrap_or_else(|| rf_win::shellfolder::last_segment(&parsing).to_string());
        Some(Location::Shell { parsing, name })
    }

    fn click_row(&mut self, id: NodeId, ctrl: bool, cx: &mut Context<Self>) {
        let Some(path) = self.model.path_of(id).map(Path::to_path_buf) else { return };
        if ctrl {
            self.model.set_cursor(id);
            if let Some(place) = self.place_of(id) {
                cx.emit(PcTreeEvent::OpenTab(place));
            }
        } else {
            self.select(id, path, cx);
        }
        cx.notify();
    }

    /// The row is the selected one; the window navigates, and the follow step that comes with the new place finds it done.
    fn select(&mut self, id: NodeId, path: PathBuf, cx: &mut Context<Self>) {
        self.model.select_node(id);
        let follow = self.follow_setting(cx);
        self.followed = Some((Some(path), follow));
        if let Some(place) = self.place_of(id) {
            cx.emit(PcTreeEvent::Navigate(place));
        }
    }

    fn toggle(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let reqs = self.model.toggle(id, self.now());
        self.model.set_cursor(id);
        self.start_loads(reqs, cx);
        self.after_change(cx);
    }

    fn retry(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let reqs = self.model.retry(id, self.now());
        self.start_loads(reqs, cx);
        self.after_change(cx);
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let key = ev.keystroke.key.as_str();
        if m.control || m.alt || m.platform {
            return;
        }
        if key == "menu" || (key == "f10" && m.shift) {
            if let Some(row) = self.model.cursor_row()
                && let Some(path) = self.model.rows().get(row).and_then(|r| self.model.path_of(r.id)).map(Path::to_path_buf)
                && !is_shell(&path)
            {
                cx.stop_propagation();
                cx.emit(PcTreeEvent::KeyMenu(path, self.row_anchor(row)));
            }
            return;
        }
        // Plus and minus open and close the folder the cursor is on, as in Explorer's tree (issue 38). With or without Shift: "+" is a
        // shifted key on most layouts. (Tab and Escape hand the keyboard to the file list, below.)
        let typed = ev.keystroke.key_char.as_deref();
        let plus_minus = match (key, typed) {
            ("+", _) | ("add", _) | (_, Some("+")) => Some(TreeKey::Open),
            ("-", _) | ("subtract", _) | (_, Some("-")) => Some(TreeKey::Close),
            // (the star opens everything below, a few levels deep: `TreeKey::OpenAll`)
            ("*", _) | ("multiply", _) | (_, Some("*")) => Some(TreeKey::OpenAll),
            _ => None,
        };
        if let Some(k) = plus_minus {
            cx.stop_propagation();
            self.apply_key(k, cx);
            return;
        }
        if m.shift {
            return;
        }
        let k = match key {
            "up" => TreeKey::Up,
            "down" => TreeKey::Down,
            "left" => TreeKey::Left,
            "right" => TreeKey::Right,
            "home" => TreeKey::Home,
            "end" => TreeKey::End,
            "enter" => TreeKey::Enter,
            "escape" | "tab" => {
                cx.stop_propagation();
                cx.emit(PcTreeEvent::Leave);
                return;
            }
            _ => return,
        };
        cx.stop_propagation();
        self.apply_key(k, cx);
    }

    fn apply_key(&mut self, k: TreeKey, cx: &mut Context<Self>) {
        let r = self.model.key(k, self.now());
        self.start_loads(r.loads, cx);
        if let Some(row) = r.cursor_row {
            self.goal = Some(Goal { row, centre: false, tries: 2 });
        }
        if let Some((id, path)) = r.navigate {
            self.select(id, path, cx);
        }
        if r.changed {
            self.after_change(cx);
        }
    }

    /// A sideways turn of the wheel (Shift and the wheel, a touchpad): the tree moves by hand, as far as its deepest row needs.
    /// Says whether the turn was the tree's to take: false where no row is deep enough for the tree to move at all, and the turn
    /// goes on to the sidebar (which takes a sideways turn as one up or down, as it always did).
    fn slide_by(&mut self, dx: f32, cx: &mut Context<Self>) -> bool {
        let most = sideways_most(self.deepest.1, self.tree_w.get());
        let to = (self.slide.to + dx).clamp(0.0, most);
        if (to - self.slide.to).abs() > 0.01 {
            self.slide = Slide { from: to, to, since: None };
            cx.notify();
        }
        most > 0.0
    }

    /// Where the tree stands sideways in this frame. It is moved when the open folder's row or the keyboard's row becomes another
    /// one (or the sidebar another width), by the least that shows that row; never for a row that only came into view by scrolling.
    fn sideways(&mut self, mark: Option<(usize, bool)>, focused: bool, window: &mut Window) -> f32 {
        let width = self.tree_w.get();
        if width <= 1.0 {
            return 0.0; // not measured yet: the rows it would be moved for are looked at again when it is
        }
        let rows = self.model.rows();
        let at_row = |i: usize| rows.get(i).map(|r| (r.id, r.depth));
        let marked = mark.and_then(|(i, _)| at_row(i));
        let cursor = if focused { self.model.cursor_row().and_then(at_row) } else { None };
        if rows.len() != self.deepest.0 {
            self.deepest = (rows.len(), rows.iter().map(|r| r.depth).max().unwrap_or(0));
        }
        let mut moved_for = None;
        if (width - self.slid_width).abs() > 0.5 {
            self.slid_width = width;
            moved_for = cursor.or(marked);
        }
        if marked != self.slid_marked {
            self.slid_marked = marked;
            moved_for = marked.or(moved_for);
        }
        if cursor != self.slid_cursor {
            self.slid_cursor = cursor;
            moved_for = cursor.or(moved_for);
        }
        let (now, animated) = (Instant::now(), crate::settings::animations());
        let most = sideways_most(self.deepest.1, width);
        let to = match moved_for {
            Some((_, depth)) => sideways_goal(self.slide.to, indent_of(depth), width).min(most),
            None => self.slide.to.min(most),
        };
        self.slide.go(to, now, animated);
        let (x, sliding) = self.slide.at(now);
        if sliding {
            window.request_animation_frame();
        }
        x
    }

    // ---- drawing -----------------------------------------------------------------------------

    /// Where a menu for a row opens when it comes from the keyboard: under the row, kept inside the sidebar's visible part.
    fn row_anchor(&self, row: usize) -> Point<Pixels> {
        let b = self.scroll.bounds();
        let top = f32::from(b.origin.y) + f32::from(self.scroll.offset().y) + self.tree_top.get() + row as f32 * ROW_H;
        let y = (top + ROW_H).clamp(f32::from(b.origin.y) + ROW_H, f32::from(b.origin.y + b.size.height).max(f32::from(b.origin.y) + ROW_H));
        point(b.origin.x + px(40.), px(y))
    }

    /// Moves the sidebar's scroll position to a wanted row. The content height is known by the time this runs (the rows are
    /// in the model and the tree's box is sized from them), so one try is enough; a second covers the first frame.
    fn apply_goal(&mut self, cx: &mut Context<Self>) {
        let Some(goal) = self.goal else { return };
        let view_h = f32::from(self.scroll.bounds().size.height);
        if view_h <= 1. {
            return; // the scroll area has not been measured yet: keep the goal
        }
        let cur = -f32::from(self.scroll.offset().y);
        let row_top = self.tree_top.get() + goal.row as f32 * ROW_H;
        let want = scroll_goal(cur, view_h, row_top, ROW_H, goal.centre);
        if (want - cur).abs() > 0.5 {
            self.scroll.set_offset(point(self.scroll.offset().x, px(-want)));
        }
        self.goal = (goal.tries > 1).then_some(Goal { tries: goal.tries - 1, ..goal });
        if self.goal.is_some() {
            cx.notify();
        }
    }

    fn row_icon(root: Option<RootKind>, expanded: bool) -> L {
        match root {
            Some(RootKind::Profile) => L::House,
            Some(RootKind::Removable) => L::Usb,
            Some(RootKind::Network) => L::Network,
            Some(RootKind::Optical) => L::Disc3,
            Some(RootKind::Fixed | RootKind::External) => L::HardDrive,
            None if expanded => L::FolderOpen,
            None => L::Folder,
        }
    }

    fn render_row(&self, ix: usize, row: Row, frame: &Frame, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Frame { mark, focused, now, aside } = *frame;
        let mut info = self.model.info(&row, now);
        // (one selected row in the whole sidebar: see `shown_elsewhere`)
        info.selected &= !self.shown_elsewhere;
        let id = row.id;
        // Moved sideways, a row keeps its box (its fill, its accent pill and its glass lens stay where they are): what is IN it starts
        // further left, and past the row's own left edge it is cut off (`lead` below zero).
        let lead = 8. + indent_of(row.depth) - aside;
        let pad = lead.max(0.);
        let cut = lead.min(0.);
        let deep = row.depth > TOOLTIP_PAST_LEVEL;
        if row.kind == RowKind::Error {
            let text = if info.not_found { t!("Klasör bulunamadı").to_string() } else { format!("{}: {}", t!("Açılamadı"), info.error.unwrap_or_default()) };
            return h_flex()
                .id(("pc-err", id as usize))
                .h(px(ROW_H))
                .w_full()
                .pl(px((lead + 16. + 4.).max(0.)))
                .pr_2()
                .gap_1()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .text_xs()
                .text_color(p.text_tertiary)
                .hover(|s| s.bg(p.hover))
                .child(Icon::new(L::TriangleAlert).size(px(12.)).flex_shrink_0())
                .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(text))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.retry(id, cx)))
                .into_any_element();
        }
        let selected = info.selected;
        // the open folder's branch is closed (or it is not listed): the closest open folder above it carries a quieter mark
        let covers = !selected && mark == Some((ix, false));
        let cursor = info.cursor && focused;
        let (expanded, can_expand, root, hidden, slow) = (info.expanded, info.can_expand, info.root, info.hidden, info.slow);
        let freedesktop = matches!(crate::settings::icon_theme(), crate::settings::IconThemePref::Freedesktop);
        let req_px = crate::image_cache::ICON_PX;
        let (dir, name) = (info.path.parent().unwrap_or_else(|| std::path::Path::new("")), info.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let e = rf_core::Entry::new(&name, rf_core::EntryKind::Dir, 0, 0, 0, 0x10 | 0x1);
        // Pack lookup (including `desktop.ini`) runs on a worker. The shell call stays the native path when no pack is active.
        let folder_picture = if freedesktop {
            let mut names: Vec<&'static str> = match root {
                Some(kind) => root_icon_names(kind).to_vec(),
                None => crate::icon_theme::special_folder_names(info.path).to_vec(),
            };
            if root.is_none() {
                names.extend_from_slice(crate::icon_theme::FOLDER_NAMES);
            }
            match self.images.update(cx, |c, cx| c.themed_or_native_picture(dir, &e, &names, req_px, false, cx)) {
                crate::image_cache::PackPicture::Ready(im) => Some(im),
                _ => None,
            }
        } else if (info.own_icon || crate::image_cache::folder_icon_given(info.path)) && root.is_none() {
            // (only a folder whose desktop.ini names a picture: issue 225; one given its first icon since it was listed: issue 349)
            self.images.update(cx, |c, cx| if c.folder_names_icon(info.path, cx) { c.icon(dir, &e, cx) } else { None })
        } else {
            None
        };
        let shell = is_shell(info.path);
        let tag_dot = info.path.parent().filter(|_| !shell).and_then(|_| crate::tags::first_color(info.path, cx));
        // a root is dragged onto another root to take its place (this fork)
        let root_drag = root.and_then(|_| {
            let key = root_key(info.path);
            let at = self.root_keys.iter().position(|k| *k == key)?;
            Some((OrderDrag { section: SECTION, ix: at, key: key.clone(), title: SharedString::from(info.label.to_string()) }, at, key))
        });
        let accent = p.accent;
        let root_drive_icon = (cx.global::<crate::settings::Settings>().windows_file_explorer_theme
            && matches!(root, Some(RootKind::Fixed | RootKind::Removable | RootKind::Network | RootKind::Optical)))
        .then(|| {
            self.images.update(cx, |images, cx| {
                images.shell_icon_ui(&info.path.to_string_lossy(), 16, cx)
            })
        })
        .flatten();
        let windows_home = cx.global::<crate::settings::Settings>().windows_file_explorer_theme && root == Some(RootKind::Profile);
        let icon_color = match root {
            Some(RootKind::Profile) => p.accent,
            Some(_) => p.text_secondary,
            None => theme::kind_color(crate::icons::Category::Folder, p.dark),
        };
        let icon_color = if hidden { icon_color.opacity(0.55) } else { icon_color };
        let chevron: AnyElement = if slow {
            // the first listing is taking long: a quiet pulse where the chevron goes
            div()
                .child(Icon::new(L::LoaderCircle).size(px(12.)).text_color(p.text_tertiary))
                .with_animation(("pc-wait", id as usize), Animation::new(Duration::from_millis(WAIT_PULSE_MS)), |el, t| {
                    let t = (t * 3.).fract();
                    el.opacity(0.35 + 0.65 * (1. - (2. * t - 1.).abs()))
                })
                .into_any_element()
        } else if can_expand {
            Icon::new(if expanded { L::ChevronDown } else { L::ChevronRight }).size(px(12.)).text_color(p.text_tertiary).into_any_element()
        } else {
            div().into_any_element()
        };
        let drop_dir = info.path.to_path_buf();
        let (drop_bg, drop_border) = (p.selection, p.accent);
        let full_name = deep.then(|| SharedString::from(crate::rtl::display_text(&info.label)));
        // a USB stick's or a disc's root: "Güvenle çıkar" at the row's end, as in Explorer's navigation pane
        let eject_letter = matches!(root, Some(RootKind::Removable | RootKind::Optical | RootKind::External))
            .then(|| info.path.to_str().and_then(|s| s.chars().next()).filter(|c| c.is_ascii_alphabetic()))
            .flatten();
        let eject_hover = p.pressed;
        h_flex()
            .id(("pc-row", id as usize))
            .h(px(ROW_H))
            .w_full()
            .pl(px(pad))
            .pr_2()
            .gap_1()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .relative()
            .when(cut < 0., |d| d.overflow_hidden())
            .when(selected, |d| d.bg(p.selection).child(theme::selection_pill(p)))
            .when(covers, |d| d.bg(p.hover))
            .when(cursor && !selected, |d| d.bg(p.pressed))
            .when(!selected && !covers && !cursor, |d| d.hover(|s| s.bg(p.hover)))
            .when_some(full_name, |d, name| d.tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(w, cx)))
            .child(
                div()
                    .id(("pc-chev", id as usize))
                    .w(px(16.))
                    .h(px(ROW_H))
                    .flex_shrink_0()
                    .when(cut < 0., |d| d.ml(px(cut)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .when(can_expand, |d| d.hover(|s| s.bg(p.pressed)))
                    .child(chevron)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        // opening a branch is not navigating
                        cx.stop_propagation();
                        window.focus(&this.focus, cx);
                        this.toggle(id, cx);
                    })),
            )
            .child(
                div()
                    .relative()
                    .size(px(16.))
                    .flex_shrink_0()
                    .child(match folder_picture.or(root_drive_icon) {
                        Some(picture) => img(picture).size(px(16.)).into_any_element(),
                        None if windows_home => crate::icons::windows_home_icon(px(16.)),
                        None => Icon::new(Self::row_icon(root, expanded))
                            .size(px(16.))
                            .text_color(icon_color)
                            .into_any_element(),
                    })
                    .when_some(tag_dot, |d, c| d.child(crate::tags::corner_dot(c, p.card_bg))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .when(hidden, |d| d.opacity(0.7))
                    .child(crate::rtl::display_text(&info.label)),
            )
            .when_some(eject_letter, |d, letter| {
                d.child(
                    div()
                        .id(("pc-eject", id as usize))
                        .flex_shrink_0()
                        .size(px(22.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover(move |s| s.bg(eject_hover))
                        .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(crate::i18n::t("Güvenle çıkar")).build(w, cx))
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            cx.emit(PcTreeEvent::Eject(letter));
                        }))
                        .child(Icon::new(L::Eject).size(px(14.)).text_color(p.text_tertiary)),
                )
            })
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                this.click_row(id, ev.modifiers().control, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus, cx);
                    this.model.set_cursor(id);
                    if let Some(path) = this.model.path_of(id).map(Path::to_path_buf).filter(|p| !is_shell(p)) {
                        cx.emit(PcTreeEvent::Menu(path));
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    if let Some(place) = this.place_of(id) {
                        cx.emit(PcTreeEvent::OpenTab(place));
                    }
                }),
            )
            // files and folders dropped here go into this folder, exactly as on any other sidebar row (not into a device's: the
            // shell's places take no drop of ours)
            .when(!shell, |d| {
                d.drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg).border_1().border_color(drop_border))
                    .on_drag_move::<ExternalPaths>(crate::folder_view::drop_effect_over(drop_dir.clone()))
                    .on_drop(move |paths: &ExternalPaths, _, cx| drop_files(paths, drop_dir.clone(), cx))
            })
            .when_some(root_drag, |d, (drag, at, key)| {
                d.on_drag(drag, |d: &OrderDrag, _, _, cx| cx.new(|_| d.clone()))
                    .drag_over::<OrderDrag>(move |s, d: &OrderDrag, _, _| {
                        // moving down inserts after the target, moving up before it
                        if d.section != SECTION || d.ix == at {
                            s
                        } else if d.ix < at {
                            s.border_b_2().border_color(accent)
                        } else {
                            s.border_t_2().border_color(accent)
                        }
                    })
                    .on_drop(cx.listener(move |_, d: &OrderDrag, _, cx| {
                        if d.section == SECTION {
                            cx.emit(PcTreeEvent::MoveRoot(d.key.clone(), key.clone()));
                        }
                    }))
            })
            .into_any_element()
    }
}

impl Render for PcTree {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let now = self.now();
        if let Some(row) = self.model.take_scroll_target() {
            // The sidebar is never scrolled under the pointer: a click on a pinned folder, a drive or a tag is a navigation too, and
            // following it by scrolling took the row just clicked away from under the pointer. The
            // branch is still opened and the folder marked; it is scrolled to when the navigation came from somewhere else.
            let sidebar = self.scroll.bounds();
            if !sidebar.contains(&window.mouse_position()) {
                self.goal = Some(Goal { row, centre: true, tries: 2 });
            }
        }
        self.apply_goal(cx);
        let n = self.model.rows().len();
        // Only the rows on the screen are built. The tree is a box as tall as all its rows, inside the sidebar's scroll area;
        // where the scroll area is now tells which rows are in view.
        let view_h = f32::from(self.scroll.bounds().size.height);
        let into_tree = -f32::from(self.scroll.offset().y) - self.tree_top.get();
        let (first, last) = visible_range(n, into_tree, view_h, ROW_H, OVERSCAN, FIRST_FRAME_ROWS);
        let in_view = self.model.marked_row().is_none_or(|(row, _)| (first..last).contains(&row));
        if in_view != self.selected_in_view {
            // (the window decides who has the lens when it builds the sidebar: it is asked again)
            self.selected_in_view = in_view;
            cx.notify();
        }
        let (mark, focused) = (self.model.marked_row().filter(|_| !self.shown_elsewhere), self.focus.is_focused(window));
        let aside = self.sideways(mark, focused, window);
        let frame = Frame { mark, focused, now, aside };
        let rows: Vec<AnyElement> = (first..last)
            .map(|ix| {
                let row = self.model.rows()[ix];
                self.render_row(ix, row, &frame, &p, cx)
            })
            .collect();
        let me = cx.entity();
        let scroll = self.scroll.clone();
        let top = self.tree_top.clone();
        let wide = self.tree_w.clone();
        let probe = canvas(
            move |b, window, cx| {
                let y = f32::from(b.origin.y - scroll.bounds().origin.y - scroll.offset().y);
                let w = f32::from(b.size.width);
                if (top.get() - y).abs() > 0.5 || (wide.get() - w).abs() > 0.5 {
                    top.set(y);
                    wide.set(w);
                    // the rows were chosen with the old place: draw again
                    me.update(cx, |_, cx| cx.notify());
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(1.));
        div()
            .id("pc-tree")
            .relative()
            .w_full()
            .h(px(n as f32 * ROW_H))
            .track_focus(&self.focus)
            .key_context(crate::actions::TREE_CTX)
            // (Tab: the keyboard goes to the file list. As an action, see `actions::TREE_CTX`.)
            .on_action(cx.listener(|_, _: &crate::actions::LeaveTree, _, cx| {
                cx.stop_propagation();
                cx.emit(PcTreeEvent::Leave);
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| this.on_key(ev, cx)))
            // (a sideways turn only: the turn up and down is the sidebar's)
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                let dx = match ev.delta {
                    ScrollDelta::Pixels(d) => f32::from(d.x),
                    // (a line of the wheel is one level: a notch, three lines here, moved the tree 144 px at 48 a line, most of its way)
                    ScrollDelta::Lines(l) => l.x * INDENT,
                };
                // (taken here, or the sidebar would scroll up or down by it as well: seen in a test copy)
                if dx.abs() > 0.01 && this.slide_by(-dx, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(probe)
            .child(v_flex().absolute().top(px(first as f32 * ROW_H)).left_0().w_full().children(rows))
    }
}

// ---- the window's side ---------------------------------------------------------------------------

impl Workspace {
    /// Makes the tree while the PC section is shown (and drops it when the section is hidden). Called once per frame before the
    /// sidebar is built.
    pub(super) fn ensure_pc_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = !cx.global::<crate::settings::Settings>().sidebar_hidden.iter().any(|h| h == SECTION);
        if !on {
            self.pc_tree = None;
            self.pc_tree_sub = None;
            return;
        }
        if self.pc_tree.is_some() {
            return;
        }
        let (places, scroll) = (self.places.clone(), self.side_tree.scroll_handle().clone());
        let images = self.images.clone();
        let view = cx.new(|cx| PcTree::new(places, images, scroll, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &PcTreeEvent, window, cx| this.on_pc_tree_event(ev, window, cx));
        self.pc_tree = Some(view);
        self.pc_tree_sub = Some(sub);
    }

    fn on_pc_tree_event(&mut self, ev: &PcTreeEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            // not `navigate`: that gives the focus to the file list, and the tree keeps it like Explorer's navigation pane does
            PcTreeEvent::Navigate(place) => {
                self.active_tab().clone().update(cx, |v, cx| v.navigate(place.clone(), cx));
                self.search.update(cx, |s, cx| s.set_value("", window, cx));
            }
            PcTreeEvent::OpenTab(place) => {
                let keep = self.active;
                self.open_tab(place.clone(), window, cx);
                self.activate(keep, window, cx);
            }
            PcTreeEvent::Menu(path) => self.sidebar_menu(path.clone(), window, cx),
            // from the keyboard: not the physical Shift key's classic menu, and next to the row, not at the mouse
            PcTreeEvent::KeyMenu(path, at) => self.sidebar_menu_at(path.clone(), false, *at, window, cx),
            PcTreeEvent::Leave => {
                self.focus_active(window, cx);
                self.active_tab().clone().update(cx, |v, cx| v.keyboard_entered(cx));
            }
            PcTreeEvent::Eject(letter) => self.eject_drive(*letter, window, cx),
            PcTreeEvent::MoveRoot(from, to) => {
                let keys = self.pc_tree.as_ref().map(|t| t.read(cx).root_keys.clone()).unwrap_or_default();
                self.move_row(SECTION, &keys, from, to, cx);
            }
        }
    }

    /// The PC section's tree for the sidebar that is being built: told the open place, and given as the section's one row.
    /// `None` on the rail and in the rail's peek (a second sidebar drawn in the same frame), which show no tree.
    pub(super) fn pc_tree_row(&mut self, cur: &Location, shown_elsewhere: bool, rail: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        if rail || self.pc_tree_in_peek {
            return None;
        }
        let view = self.pc_tree.clone()?;
        let path = match cur {
            Location::Path(p) => Some(p.clone()),
            Location::Shell { parsing, .. } => Some(PathBuf::from(parsing)),
            _ => None,
        };
        view.update(cx, |t, cx| t.sync(path.as_deref(), shown_elsewhere, cx));
        // (a box of its own that keeps its height: the tree is as tall as its rows and has nothing in the flow to hold it open)
        Some(div().w_full().flex_shrink_0().child(view).into_any_element())
    }
}
