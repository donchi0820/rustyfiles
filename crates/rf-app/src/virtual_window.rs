//! The binder's window (this fork's own; a prototype): a small window that stays in front of the others and shows the current
//! binder of `virtual_folders` as a tree of headings and references. It is a window of its own, with a bar and a line that say
//! what it is, so that what is in it is not taken for the files themselves: a binder holds only where things are.
//!
//! WHAT IT DOES. Files and folders dropped on it (from a rustyfiles window, Explorer, the desktop) are referred to, under the
//! heading they were dropped on; nothing is copied or moved. A double click opens the thing itself, so what is changed is the
//! original. A reference dragged out is the thing itself, offered for copying only: dropped on a folder it is copied there and
//! the original stays. "Take out of the binder" forgets the reference and leaves the disk alone. A thing that is no longer there
//! is drawn faint.
//!
//! The binders are kept in `virtual_folders.json` beside `settings.toml`, read once and written on every change.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::fluent_menu::{Item, Menu, MenuIcon};
use crate::i18n::fork;
use crate::theme::{self, Palette};
use crate::virtual_folders::{self as vf, Node, Place, Store};

const ROW_H: f32 = 28.;
const INDENT: f32 = 16.;

fn title() -> &'static str {
    fork("Binder", "バインダー")
}

// ---------------------------------------------------------------------------------------------
// The store
// ---------------------------------------------------------------------------------------------

/// The binders, read from the file once and kept here while the app runs.
struct Binders(Store);
impl Global for Binders {}

fn file() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("virtual_folders.json"))
}

fn first_name() -> String {
    format!("{} 1", title())
}

/// Reads the file. One that is there and cannot be read is kept beside it as `.bad` (the next change writes the file anew).
fn read() -> Store {
    let Some(path) = file() else { return Store::default() };
    let Ok(text) = std::fs::read_to_string(&path) else { return Store::default() };
    match serde_json::from_str::<Store>(&text) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("binder: {} could not be read ({e}); kept as .bad", path.display());
            let _ = std::fs::copy(&path, path.with_extension("json.bad"));
            Store::default()
        }
    }
}

fn store(cx: &mut App) -> Store {
    if !cx.has_global::<Binders>() {
        cx.set_global(Binders(read().mended(&first_name())));
    }
    cx.global::<Binders>().0.clone()
}

/// Changes the binders, writes them to the file (off this thread) and draws the windows again.
fn update(cx: &mut App, f: impl FnOnce(&mut Store)) {
    let mut s = store(cx);
    f(&mut s);
    let s = s.mended(&first_name());
    cx.set_global(Binders(s.clone()));
    if let Some(path) = file() {
        std::thread::spawn(move || {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            match serde_json::to_string_pretty(&s) {
                Ok(text) => {
                    if let Err(e) = std::fs::write(&path, text) {
                        log::warn!("binder: {} could not be written: {e}", path.display());
                    }
                }
                Err(e) => log::warn!("binder: {e}"),
            }
        });
    }
    cx.refresh_windows();
}

/// Changes the current binder's tree.
fn update_tree(cx: &mut App, f: impl FnOnce(&mut Vec<Node>)) {
    update(cx, |s| {
        if let Some(top) = s.top_mut() {
            f(top);
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Out of the window
// ---------------------------------------------------------------------------------------------

/// An OLE drag of the things themselves, for copying only (as `ops::drag_paths_out`, which lets the target move them): what a
/// binder refers to stays where it is.
fn drag_copy_out(items: Vec<PathBuf>) {
    if items.is_empty() {
        return;
    }
    let ui_thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    unsafe {
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
    }
    rf_win::sta::run_drag(move |owner| {
        if let Err(e) = rf_win::dnd::drag_out_copy_only(owner, ui_thread, &items) {
            log::warn!("binder: drag: {e:#}");
        }
    });
}

fn open_path(path: &Path) {
    if let Err(e) = rf_win::shell::open(path) {
        log::warn!("binder: open {}: {e:#}", path.display());
    }
}

/// Asks for a name; `done` gets it once it is one.
fn ask_name(heading: &'static str, initial: String, window: &mut Window, cx: &mut App, done: impl Fn(String, &mut App) + 'static) {
    crate::prompt::show(
        heading,
        None,
        Some((initial, String::new())),
        vec![
            crate::prompt::Button::new(crate::t!("Kaydet"), crate::prompt::Kind::Primary, move |text, _, cx| match vf::clean_name(&text.unwrap_or_default()) {
                Some(name) => {
                    done(name, cx);
                    Ok(())
                }
                None => Err(fork("Enter a name.", "名前を入力してください。").to_string()),
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}

// ---------------------------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------------------------

/// What was found out about the things the binder refers to, off the UI thread.
#[derive(Default)]
struct Seen {
    /// Paths that are not there (now).
    missing: HashSet<String>,
    /// Paths that are folders.
    dirs: HashSet<String>,
    cloud: Vec<char>,
    network: Vec<char>,
}

pub struct BinderView {
    selected: Option<Vec<usize>>,
    /// A reference pressed with the left button, and where: moved far enough, it is dragged out.
    press: Option<(PathBuf, Point<Pixels>)>,
    /// The row a drag is over (set by that row, cleared by it when the drag leaves it).
    drop_row: Option<Vec<usize>>,
    seen: Seen,
    /// The paths `seen` was made for.
    seen_for: Vec<String>,
    topmost: bool,
    _look: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl BinderView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hwnd = crate::look::window::hwnd_of(window);
        // (after this turn: the window answers the change with messages of its own)
        cx.spawn(async move |_, _| {
            if let Err(e) = rf_win::window::set_topmost(hwnd, true) {
                log::warn!("binder: always on top: {e}");
            }
        })
        .detach();
        // back in front: the things may have come or gone meanwhile
        let subs = vec![cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if window.is_window_active() {
                this.look(true, cx);
            }
        })];
        let mut this = Self { selected: None, press: None, drop_row: None, seen: Seen::default(), seen_for: Vec::new(), topmost: true, _look: None, _subs: subs };
        this.look(true, cx);
        this
    }

    /// Looks, off this thread, which of the things are there and which are folders, and which drives are cloud or network ones.
    /// Without `again` only when the binder refers to other paths than at the last look.
    fn look(&mut self, again: bool, cx: &mut Context<Self>) {
        let paths = store(cx).current().map(|p| vf::all_paths(&p.children)).unwrap_or_default();
        if !again && paths == self.seen_for {
            return;
        }
        self.seen_for = paths.clone();
        let work = cx.background_spawn(async move {
            let mut seen = Seen::default();
            for d in rf_win::drives::list_drives() {
                if d.kind == rf_win::DriveKind::Network {
                    seen.network.push(d.letter);
                } else if crate::places::is_google_drive(&d) {
                    seen.cloud.push(d.letter);
                }
            }
            for p in paths {
                match std::fs::metadata(&p) {
                    Ok(m) if m.is_dir() => {
                        seen.dirs.insert(p);
                    }
                    Ok(_) => {}
                    Err(_) => {
                        seen.missing.insert(p);
                    }
                }
            }
            seen
        });
        self._look = Some(cx.spawn(async move |this, cx| {
            let seen = work.await;
            let _ = this.update(cx, |v, cx| {
                v.seen = seen;
                cx.notify();
            });
        }));
    }

    fn toggle_topmost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hwnd = crate::look::window::hwnd_of(window);
        let on = !self.topmost;
        self.topmost = on;
        cx.spawn(async move |_, _| {
            if let Err(e) = rf_win::window::set_topmost(hwnd, on) {
                log::warn!("binder: always on top: {e}");
            }
        })
        .detach();
        cx.notify();
    }

    /// The menu of the binders: the one to show, a new one, the current one's name, throwing it away.
    fn pattern_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = store(cx);
        let mut items: Vec<Item> = s
            .patterns
            .iter()
            .enumerate()
            .map(|(i, p)| Item::action(p.name.clone(), MenuIcon::Lucide(L::Library), move |_, cx| update(cx, |s| s.select(i))).checked(i == s.current))
            .collect();
        let now = s.current().map(|p| p.name.clone()).unwrap_or_default();
        let count = s.patterns.len();
        items.push(Item::Separator);
        items.push(Item::action(fork("New binder…", "新しいバインダー…"), MenuIcon::Lucide(L::Plus), move |w, cx| {
            let suggested = format!("{} {}", title(), count + 1);
            ask_name(fork("New binder", "新しいバインダー"), suggested, w, cx, |name, cx| {
                update(cx, |s| {
                    s.add_pattern(&name);
                })
            });
        }));
        items.push(Item::action(fork("Rename this binder…", "このバインダーの名前を変更…"), MenuIcon::Lucide(L::TextCursorInput), move |w, cx| {
            ask_name(fork("Rename binder", "バインダーの名前を変更"), now.clone(), w, cx, |name, cx| {
                update(cx, |s| {
                    s.rename_pattern(&name);
                })
            });
        }));
        items.push(Item::action(fork("Delete this binder…", "このバインダーを削除…"), MenuIcon::Lucide(L::Trash), |w, cx| {
            crate::prompt::show(
                fork("Delete this binder?", "このバインダーを削除しますか？"),
                Some(fork("Only the binder is deleted. The files and folders it refers to stay where they are.", "削除されるのはバインダーだけです。中で参照しているファイルやフォルダーは元の場所に残ります。").to_string()),
                None,
                vec![
                    crate::prompt::Button::new(fork("Delete", "削除"), crate::prompt::Kind::Danger, |_, _, cx| {
                        update(cx, |s| s.remove_pattern());
                        Ok(())
                    }),
                    crate::prompt::Button::cancel(),
                ],
                w,
                cx,
            );
        }));
        self.selected = None;
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    fn new_heading(into: Vec<usize>, window: &mut Window, cx: &mut App) {
        ask_name(fork("New heading", "新しい見出し"), fork("Heading", "見出し").to_string(), window, cx, move |name, cx| {
            let into = into.clone();
            update_tree(cx, move |top| {
                vf::add_folder(top, &into, &name);
            })
        });
    }

    /// The menu of a row (`at`), or of the empty part of the window (`None`).
    fn row_menu(&mut self, at: Option<Vec<usize>>, window: &mut Window, cx: &mut Context<Self>) {
        let s = store(cx);
        let top: &[Node] = s.current().map(|p| p.children.as_slice()).unwrap_or(&[]);
        let node = at.as_deref().and_then(|a| vf::node_at(top, a)).cloned();
        let mut items: Vec<Item> = Vec::new();
        if let (Some(at), Some(Node::Link { name, path })) = (at.clone(), node.clone()) {
            let (open, parent) = (PathBuf::from(&path), PathBuf::from(&path));
            items.push(Item::action(fork("Open", "開く"), MenuIcon::Lucide(L::ExternalLink), move |_, _| open_path(&open)));
            items.push(Item::action(fork("Open its folder", "元の場所を開く"), MenuIcon::Lucide(L::FolderOpen), move |_, _| {
                if let Some(dir) = parent.parent() {
                    open_path(dir);
                }
            }));
            items.push(Item::Separator);
            let rename_at = at.clone();
            items.push(Item::action(fork("Rename here…", "ここでの名前を変更…"), MenuIcon::Lucide(L::TextCursorInput), move |w, cx| {
                let at = rename_at.clone();
                ask_name(fork("Name in the binder (the file keeps its own)", "バインダー内での名前（ファイル名は変わりません）"), name.clone(), w, cx, move |new, cx| {
                    let at = at.clone();
                    update_tree(cx, move |top| {
                        vf::rename(top, &at, &new);
                    })
                });
            }));
            items.push(Item::action(fork("Take out of the binder", "バインダーから外す"), MenuIcon::Lucide(L::X), move |_, cx| {
                let at = at.clone();
                update_tree(cx, move |top| {
                    vf::remove(top, &at);
                })
            }));
        } else if let (Some(at), Some(Node::Folder { name, .. })) = (at.clone(), node) {
            let into = at.clone();
            items.push(Item::action(fork("New heading inside…", "この中に見出しを作成…"), MenuIcon::Lucide(L::FolderPlus), move |w, cx| Self::new_heading(into.clone(), w, cx)));
            let rename_at = at.clone();
            items.push(Item::action(fork("Rename…", "名前を変更…"), MenuIcon::Lucide(L::TextCursorInput), move |w, cx| {
                let at = rename_at.clone();
                ask_name(fork("Rename heading", "見出しの名前を変更"), name.clone(), w, cx, move |new, cx| {
                    let at = at.clone();
                    update_tree(cx, move |top| {
                        vf::rename(top, &at, &new);
                    })
                });
            }));
            items.push(Item::Separator);
            items.push(Item::action(fork("Take out of the binder", "バインダーから外す"), MenuIcon::Lucide(L::X), move |_, cx| {
                let at = at.clone();
                update_tree(cx, move |top| {
                    vf::remove(top, &at);
                })
            }));
        } else {
            items.push(Item::action(fork("New heading…", "見出しを作成…"), MenuIcon::Lucide(L::FolderPlus), |w, cx| Self::new_heading(Vec::new(), w, cx)));
        }
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, window.mouse_position(), window, cx);
    }

    /// What was dropped is referred to under the heading of the row the drag was over (the binder's top elsewhere).
    fn dropped(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let over = self.drop_row.take();
        let list: Vec<String> = paths.paths().iter().map(|p| p.to_string_lossy().into_owned()).collect();
        update_tree(cx, move |top| {
            let into = over.map(|at| vf::heading_for(top, &at)).unwrap_or_default();
            vf::add_links(top, &into, &list);
        });
        self.look(false, cx);
    }

    fn row(&self, ix: usize, row: vf::Row, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.selected.as_deref() == Some(row.at.as_slice());
        let missing = row.path.as_ref().is_some_and(|x| self.seen.missing.contains(x));
        let is_dir = row.path.as_ref().is_some_and(|x| self.seen.dirs.contains(x));
        let heading = row.path.is_none();
        let place = row.path.as_deref().map(|x| vf::place_of(x, &self.seen.cloud, &self.seen.network));
        let (place_icon, place_color, place_tip): (L, Hsla, &'static str) = match place {
            Some(Place::Cloud) => (L::Cloud, rgb(0x34a853).into(), fork("Cloud drive", "クラウド")),
            Some(Place::Network) => (L::Network, rgb(0x4a90d9).into(), fork("Network", "ネットワーク")),
            _ => (L::HardDrive, p.text_tertiary, fork("This PC", "ローカル")),
        };
        let icon = if heading {
            Icon::new(if row.open { L::ChevronDown } else { L::ChevronRight }).size(px(12.)).text_color(p.text_tertiary)
        } else {
            Icon::new(if is_dir { L::Folder } else { L::File }).size(px(15.)).text_color(if is_dir { p.accent } else { p.text_secondary })
        };
        let drop_bg = p.accent.opacity(0.18);
        let (click_at, menu_at, over_at) = (row.at.clone(), row.at.clone(), row.at.clone());
        let (click_path, down_path) = (row.path.clone(), row.path.clone());
        h_flex()
            .id(("vf-row", ix))
            .h(px(ROW_H))
            .flex_shrink_0()
            .w_full()
            .gap_1p5()
            .items_center()
            .pl(px(8. + row.depth as f32 * INDENT))
            .pr_2()
            .rounded(theme::RADIUS_SM)
            .cursor_pointer()
            .when(selected, |d| d.bg(p.selection))
            .when(!selected, |d| d.hover(|s| s.bg(p.hover)))
            .when(missing, |d| d.opacity(0.45))
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .when(heading, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(crate::rtl::display_text(&row.name)),
            )
            .when(heading, |d| d.child(div().text_xs().text_color(p.text_tertiary).child(format!("{}", row.count))))
            .when(missing, |d| d.child(div().text_xs().text_color(p.danger).child(fork("not found", "見つかりません"))))
            .when(!heading, |d| {
                d.child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .flex_shrink_0()
                        .child(div().text_xs().text_color(p.text_tertiary).child(place_tip))
                        .child(Icon::new(place_icon).size(px(12.)).text_color(place_color)),
                )
            })
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                this.selected = Some(click_at.clone());
                match &click_path {
                    None => {
                        let at = click_at.clone();
                        update_tree(cx, move |top| vf::toggle(top, &at));
                    }
                    Some(path) if ev.click_count() >= 2 => open_path(Path::new(path)),
                    Some(_) => {}
                }
                cx.notify();
            }))
            // a reference is dragged out like a row of the file list
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, _| {
                    this.press = down_path.as_ref().map(|x| (PathBuf::from(x), ev.position));
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, _| {
                let Some((path, at)) = this.press.as_ref() else { return };
                if ev.pressed_button != Some(MouseButton::Left) {
                    this.press = None;
                    return;
                }
                let (dx, dy) = (f32::from(ev.position.x - at.x), f32::from(ev.position.y - at.y));
                if dx * dx + dy * dy > 36.0 {
                    let path = path.clone();
                    this.press = None;
                    drag_copy_out(vec![path]);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.selected = Some(menu_at.clone());
                    cx.notify();
                    this.row_menu(Some(menu_at.clone()), window, cx);
                }),
            )
            .drag_over::<ExternalPaths>(move |s, _, _, _| s.bg(drop_bg))
            // (each row changes only its own place: the row the drag is over sets it, the one it left clears it)
            .on_drag_move::<ExternalPaths>(cx.listener(move |this, ev: &DragMoveEvent<ExternalPaths>, _, _| {
                if ev.bounds.contains(&ev.event.position) {
                    this.drop_row = Some(over_at.clone());
                } else if this.drop_row.as_deref() == Some(over_at.as_slice()) {
                    this.drop_row = None;
                }
            }))
            .into_any_element()
    }

    fn tool(id: &'static str, icon: L, label: Option<&'static str>, on: bool, p: &Palette) -> Stateful<Div> {
        h_flex()
            .id(id)
            .h(px(24.))
            .gap_1()
            .items_center()
            .px_1p5()
            .rounded(theme::RADIUS_SM)
            .text_xs()
            .cursor_pointer()
            .when(on, |d| d.bg(p.selection))
            .hover(|s| s.bg(p.hover))
            .child(Icon::new(icon).size(px(13.)))
            .when_some(label, |d, l| d.child(l))
    }
}

impl Render for BinderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let s = store(cx);
        let name = s.current().map(|b| b.name.clone()).unwrap_or_default();
        let rows = s.current().map(|b| vf::rows(&b.children)).unwrap_or_default();
        let empty = rows.is_empty();
        // the strip that sets this window apart from a folder's: in the accent, with what a binder is
        let strip = p.accent.opacity(0.14);

        let bar = h_flex()
            .flex_shrink_0()
            .gap_1()
            .items_center()
            .px_2()
            .py_1()
            .bg(strip)
            .child(
                h_flex()
                    .id("vf-pattern")
                    .flex_1()
                    .min_w_0()
                    .h(px(24.))
                    .gap_1p5()
                    .items_center()
                    .px_1p5()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .child(Icon::new(L::Library).size(px(14.)).text_color(p.accent))
                    .child(div().min_w_0().text_sm().font_weight(FontWeight::SEMIBOLD).overflow_hidden().text_ellipsis().whitespace_nowrap().child(crate::rtl::display_text(&name)))
                    .child(Icon::new(L::ChevronDown).size(px(12.)).text_color(p.text_tertiary))
                    .on_click(cx.listener(|this, _, window, cx| this.pattern_menu(window, cx))),
            )
            .child(Self::tool("vf-new-heading", L::FolderPlus, Some(fork("Heading", "見出し")), false, &p).on_click(|_, window, cx| Self::new_heading(Vec::new(), window, cx)))
            .child(Self::tool("vf-topmost", if self.topmost { L::Pin } else { L::PinOff }, None, self.topmost, &p).on_click(cx.listener(|this, _, window, cx| this.toggle_topmost(window, cx))));

        let body: AnyElement = if empty {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px_4()
                .text_xs()
                .text_center()
                .text_color(p.text_tertiary)
                .child(div().w_full().min_w_0().whitespace_normal().child(fork(
                    "Drop files and folders here. They stay where they are: the binder only remembers where.",
                    "ここにファイルやフォルダーをドロップしてください。原本は元の場所に残り、バインダーは場所だけを覚えます。",
                )))
                .into_any_element()
        } else {
            let mut list = v_flex().id("vf-list").flex_1().min_h_0().overflow_y_scroll().px_1().py_1();
            for (i, row) in rows.into_iter().enumerate() {
                list = list.child(self.row(i, row, &p, cx));
            }
            list.into_any_element()
        };

        v_flex()
            .id("vf-root")
            .size_full()
            .bg(p.content_bg)
            .text_color(p.text)
            .child(
                gpui_kit::component::TitleBar::new()
                    .h(theme::TITLEBAR_H)
                    .bg(p.titlebar_bg)
                    .border_color(gpui_kit::transparent_black())
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(Icon::new(L::Library).size(px(13.)).text_color(p.accent))
                            .child(title())
                            .child(div().text_color(p.text_tertiary).child(fork("references, not copies", "参照の集まり（複製ではありません）"))),
                    ),
            )
            .child(bar)
            .child(
                v_flex()
                    .id("vf-drop")
                    .flex_1()
                    .min_h_0()
                    .child(body)
                    // Windows' pointer says Link while something is dragged over the binder
                    .on_drag_move::<ExternalPaths>(|ev: &DragMoveEvent<ExternalPaths>, _, _| {
                        if ev.bounds.contains(&ev.event.position) {
                            gpui_windows::dnd_hint::set(gpui_windows::dnd_hint::LINK);
                        }
                    })
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.dropped(paths, cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| {
                            this.selected = None;
                            cx.notify();
                            this.row_menu(None, window, cx);
                        }),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(p.text_tertiary)
                    .bg(strip)
                    .child(fork("Dragging out copies. Taking out never deletes the original.", "外へドラッグするとコピー。外しても原本は消えません。")),
            )
            .children(crate::fluent_menu::current(window, cx))
            .children(crate::prompt::current(window, cx))
    }
}

// ---------------------------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------------------------

struct OpenWindow(Option<WindowHandle<BinderView>>);
impl Global for OpenWindow {}

/// The binder's window; one at a time: a second ask brings the first forward.
pub fn open(cx: &mut App) {
    if let Some(h) = cx.try_global::<OpenWindow>().and_then(|w| w.0)
        && h.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        return;
    }
    let bounds = WindowBounds::centered(size(px(380.), px(560.)), cx);
    let options = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(size(px(280.), px(240.))),
        window_background: crate::theme::cleartype_material(WindowBackgroundAppearance::MicaBackdrop),
        ..gpui_kit::component::TitleBar::window_options()
    };
    match cx.open_window(options, |window, cx| {
        window.set_window_title(title());
        cx.new(|cx| BinderView::new(window, cx))
    }) {
        Ok(h) => cx.set_global(OpenWindow(Some(h))),
        Err(e) => log::warn!("binder window: {e:#}"),
    }
}
