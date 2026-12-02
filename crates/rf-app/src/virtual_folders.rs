//! Binders (this fork's own; "virtual folders" in the code): files and folders of different places gathered under headings, without
//! moving or copying them. A binder holds only where each thing is, so the thing itself stays where it was and what is seen here
//! is always the thing as it is now. Several binders ("patterns") are kept and one of them is the current one.
//!
//! What is here is the reckoning: the tree, its changes and the rows to draw. It asks nothing of the disk or of the interface and
//! is tested on its own. The window is `virtual_window`; the file is `virtual_folders.json` beside `settings.toml`.
//!
//! THE FILE. `{ "current": 0, "patterns": [ { "name": "…", "children": [ node… ] } ] }`, a node being
//! `{ "type": "folder", "name": "…", "open": true, "children": [ … ] }` or `{ "type": "file", "name": "…", "path": "C:\\…" }`
//! (a "file" is a reference to a file or to a real folder). The names are the ones BillsLauncher's virtual tree uses.

use serde::{Deserialize, Serialize};

/// A heading (a folder that exists only here) or a reference to a file or folder of the disk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Node {
    Folder {
        name: String,
        #[serde(default)]
        open: bool,
        #[serde(default)]
        children: Vec<Node>,
    },
    #[serde(rename = "file")]
    Link { name: String, path: String },
}

impl Node {
    #[cfg(test)]
    pub fn name(&self) -> &str {
        match self {
            Node::Folder { name, .. } | Node::Link { name, .. } => name,
        }
    }
}

/// One binder: a name and what is in it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Pattern {
    pub name: String,
    #[serde(default)]
    pub children: Vec<Node>,
}

/// All the binders and which one is shown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub current: usize,
    #[serde(default)]
    pub patterns: Vec<Pattern>,
}

/// Where a referenced thing is kept, as far as its path tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Local,
    Cloud,
    Network,
}

/// A row to draw: the node at `at` (the indexes from the binder's top down), `depth` headings deep.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub at: Vec<usize>,
    pub depth: usize,
    pub name: String,
    /// `None`: a heading.
    pub path: Option<String>,
    pub open: bool,
    /// A heading's own children (not the ones below them).
    pub count: usize,
}

/// A name as it is kept: trimmed, one line, not endless. `None`: nothing is left of it.
pub fn clean_name(name: &str) -> Option<String> {
    let one_line: String = name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let t = one_line.trim();
    if t.is_empty() { None } else { Some(t.chars().take(80).collect()) }
}

/// The last part of a path, as the name of its reference ("C:\" stays "C:\").
pub fn name_of(path: &str) -> String {
    let t = path.trim_end_matches(['\\', '/']);
    match t.rsplit(['\\', '/']).next() {
        Some(last) if !last.is_empty() && !last.ends_with(':') => last.to_string(),
        _ => path.to_string(),
    }
}

/// Two paths that are the same place to Windows (case and a trailing separator do not count).
fn same_path(a: &str, b: &str) -> bool {
    let n = |s: &str| s.trim_end_matches(['\\', '/']).replace('/', "\\").to_lowercase();
    n(a) == n(b)
}

/// Where the thing at `path` is kept: a share (`\\server\…`) or a letter in `network` is the network, a letter in `cloud` a
/// cloud drive, the rest this computer.
pub fn place_of(path: &str, cloud: &[char], network: &[char]) -> Place {
    if path.starts_with("\\\\") || path.starts_with("//") {
        return Place::Network;
    }
    let mut chars = path.chars();
    match (chars.next(), chars.next()) {
        (Some(l), Some(':')) if l.is_ascii_alphabetic() => {
            let l = l.to_ascii_uppercase();
            if network.iter().any(|n| n.to_ascii_uppercase() == l) {
                Place::Network
            } else if cloud.iter().any(|c| c.to_ascii_uppercase() == l) {
                Place::Cloud
            } else {
                Place::Local
            }
        }
        _ => Place::Local,
    }
}

/// The children of the heading at `at` (`[]`: the binder's top). `None`: no heading is there.
pub fn children_of<'a>(top: &'a [Node], at: &[usize]) -> Option<&'a [Node]> {
    let mut list = top;
    for &i in at {
        match list.get(i)? {
            Node::Folder { children, .. } => list = children,
            Node::Link { .. } => return None,
        }
    }
    Some(list)
}

fn children_mut<'a>(top: &'a mut Vec<Node>, at: &[usize]) -> Option<&'a mut Vec<Node>> {
    let mut list = top;
    for &i in at {
        match list.get_mut(i)? {
            Node::Folder { children, .. } => list = children,
            Node::Link { .. } => return None,
        }
    }
    Some(list)
}

/// The node at `at`.
pub fn node_at<'a>(top: &'a [Node], at: &[usize]) -> Option<&'a Node> {
    let (last, parent) = at.split_last()?;
    children_of(top, parent)?.get(*last)
}

fn node_mut<'a>(top: &'a mut Vec<Node>, at: &[usize]) -> Option<&'a mut Node> {
    let (last, parent) = at.split_last()?;
    children_mut(top, parent)?.get_mut(*last)
}

/// The heading a thing dropped on the row `at` goes into: the heading itself, or the heading a reference is in.
pub fn heading_for(top: &[Node], at: &[usize]) -> Vec<usize> {
    match node_at(top, at) {
        Some(Node::Folder { .. }) => at.to_vec(),
        Some(Node::Link { .. }) => at[..at.len() - 1].to_vec(),
        None => Vec::new(),
    }
}

/// References to `paths` are put at the end of the heading at `into`, which is opened; a path the heading already has is passed
/// over. Returns how many were added (0 too when no heading is there).
pub fn add_links(top: &mut Vec<Node>, into: &[usize], paths: &[String]) -> usize {
    let mut added = 0;
    {
        let Some(list) = children_mut(top, into) else { return 0 };
        for p in paths {
            if p.trim().is_empty() || list.iter().any(|n| matches!(n, Node::Link { path, .. } if same_path(path, p))) {
                continue;
            }
            list.push(Node::Link { name: name_of(p), path: p.clone() });
            added += 1;
        }
    }
    if added > 0 {
        set_open(top, into, true);
    }
    added
}

/// A new heading at the end of the heading at `into` (which is opened). Returns where it is.
pub fn add_folder(top: &mut Vec<Node>, into: &[usize], name: &str) -> Option<Vec<usize>> {
    let name = clean_name(name)?;
    let at = {
        let list = children_mut(top, into)?;
        list.push(Node::Folder { name, open: true, children: Vec::new() });
        let mut at = into.to_vec();
        at.push(list.len() - 1);
        at
    };
    set_open(top, into, true);
    Some(at)
}

/// Another name for the node at `at`. The thing a reference leads to keeps its own name.
pub fn rename(top: &mut Vec<Node>, at: &[usize], name: &str) -> bool {
    let Some(new) = clean_name(name) else { return false };
    match node_mut(top, at) {
        Some(Node::Folder { name, .. }) | Some(Node::Link { name, .. }) => {
            *name = new;
            true
        }
        None => false,
    }
}

/// Takes the node at `at` out of the binder (a heading with all that is under it). Nothing on the disk is touched.
pub fn remove(top: &mut Vec<Node>, at: &[usize]) -> Option<Node> {
    let (last, parent) = at.split_last()?;
    let list = children_mut(top, parent)?;
    (*last < list.len()).then(|| list.remove(*last))
}

fn set_open(top: &mut Vec<Node>, at: &[usize], on: bool) {
    if let Some(Node::Folder { open, .. }) = node_mut(top, at) {
        *open = on;
    }
}

/// Opens or closes the heading at `at`.
pub fn toggle(top: &mut Vec<Node>, at: &[usize]) {
    if let Some(Node::Folder { open, .. }) = node_mut(top, at) {
        *open = !*open;
    }
}

/// The rows to draw, top down: what is under a closed heading is left out.
pub fn rows(top: &[Node]) -> Vec<Row> {
    fn walk(list: &[Node], at: &mut Vec<usize>, out: &mut Vec<Row>) {
        for (i, n) in list.iter().enumerate() {
            at.push(i);
            match n {
                Node::Folder { name, open, children } => {
                    out.push(Row { at: at.clone(), depth: at.len() - 1, name: name.clone(), path: None, open: *open, count: children.len() });
                    if *open {
                        walk(children, at, out);
                    }
                }
                Node::Link { name, path } => out.push(Row { at: at.clone(), depth: at.len() - 1, name: name.clone(), path: Some(path.clone()), open: false, count: 0 }),
            }
            at.pop();
        }
    }
    let mut out = Vec::new();
    walk(top, &mut Vec::new(), &mut out);
    out
}

/// Every path the binder refers to (to look whether the things are still there).
pub fn all_paths(top: &[Node]) -> Vec<String> {
    fn walk(list: &[Node], out: &mut Vec<String>) {
        for n in list {
            match n {
                Node::Folder { children, .. } => walk(children, out),
                Node::Link { path, .. } => out.push(path.clone()),
            }
        }
    }
    let mut out = Vec::new();
    walk(top, &mut out);
    out
}

impl Store {
    /// A store is never without a binder, and `current` names one that is there.
    pub fn mended(mut self, first_name: &str) -> Self {
        if self.patterns.is_empty() {
            self.patterns.push(Pattern { name: first_name.to_string(), children: Vec::new() });
        }
        if self.current >= self.patterns.len() {
            self.current = 0;
        }
        self
    }

    pub fn current(&self) -> Option<&Pattern> {
        self.patterns.get(self.current)
    }

    /// The current binder's top, to change it.
    pub fn top_mut(&mut self) -> Option<&mut Vec<Node>> {
        self.patterns.get_mut(self.current).map(|p| &mut p.children)
    }

    /// A new, empty binder, which becomes the current one.
    pub fn add_pattern(&mut self, name: &str) -> bool {
        let Some(name) = clean_name(name) else { return false };
        self.patterns.push(Pattern { name, children: Vec::new() });
        self.current = self.patterns.len() - 1;
        true
    }

    pub fn rename_pattern(&mut self, name: &str) -> bool {
        let Some(name) = clean_name(name) else { return false };
        match self.patterns.get_mut(self.current) {
            Some(p) => {
                p.name = name;
                true
            }
            None => false,
        }
    }

    /// Throws the current binder away; the last one is kept (emptied), since a store is never without one.
    pub fn remove_pattern(&mut self) {
        if self.patterns.len() <= 1 {
            if let Some(p) = self.patterns.first_mut() {
                p.children.clear();
            }
            return;
        }
        if self.current < self.patterns.len() {
            self.patterns.remove(self.current);
        }
        self.current = self.current.min(self.patterns.len() - 1);
    }

    pub fn select(&mut self, ix: usize) {
        if ix < self.patterns.len() {
            self.current = ix;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(p: &str) -> Node {
        Node::Link { name: name_of(p), path: p.to_string() }
    }

    fn sample() -> Vec<Node> {
        vec![
            Node::Folder { name: "見積".into(), open: true, children: vec![link(r"C:\work\a.xlsx"), Node::Folder { name: "古い".into(), open: false, children: vec![link(r"Z:\old\b.pdf")] }] },
            link(r"\\server\share\c.docx"),
        ]
    }

    #[test]
    fn the_rows_leave_out_what_is_under_a_closed_heading() {
        let r = rows(&sample());
        let names: Vec<&str> = r.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["見積", "a.xlsx", "古い", "c.docx"]);
        assert_eq!(r[1].at, [0, 0]);
        assert_eq!((r[1].depth, r[2].depth, r[3].depth), (1, 1, 0));
        assert_eq!((r[0].count, r[2].count), (2, 1));
        assert!(r[0].path.is_none() && r[3].path.as_deref() == Some(r"\\server\share\c.docx"));
    }

    #[test]
    fn a_reference_is_added_once_and_its_heading_opens() {
        let mut t = sample();
        let paths = vec![r"Z:\OLD\b.pdf\".to_string(), r"D:\new\d.txt".to_string(), "  ".to_string()];
        assert_eq!(add_links(&mut t, &[0, 1], &paths), 1, "the one it has (another case, a trailing separator) is passed over");
        assert!(matches!(node_at(&t, &[0, 1]), Some(Node::Folder { open: true, .. })));
        assert_eq!(node_at(&t, &[0, 1, 1]).map(Node::name), Some("d.txt"));
        assert_eq!(add_links(&mut t, &[1], &paths), 0, "a reference is no heading");
        assert_eq!(add_links(&mut t, &[], &paths), 2, "the top takes them");
    }

    #[test]
    fn a_drop_on_a_reference_goes_into_its_heading() {
        let t = sample();
        assert_eq!(heading_for(&t, &[0, 0]), [0]);
        assert_eq!(heading_for(&t, &[0, 1]), [0, 1]);
        assert!(heading_for(&t, &[1]).is_empty());
        assert!(heading_for(&t, &[9]).is_empty());
    }

    #[test]
    fn headings_are_added_renamed_and_taken_out() {
        let mut t = sample();
        assert_eq!(add_folder(&mut t, &[0], " 請求 "), Some(vec![0, 2]));
        assert_eq!(node_at(&t, &[0, 2]).map(Node::name), Some("請求"));
        assert_eq!(add_folder(&mut t, &[0], "  "), None);
        assert!(rename(&mut t, &[0, 0], "見積書"));
        assert!(matches!(node_at(&t, &[0, 0]), Some(Node::Link { name, path }) if name == "見積書" && path == r"C:\work\a.xlsx"), "the path stays");
        assert!(!rename(&mut t, &[0, 0], ""));
        assert!(remove(&mut t, &[0, 1]).is_some());
        assert_eq!(all_paths(&t), [r"C:\work\a.xlsx", r"\\server\share\c.docx"]);
        assert!(remove(&mut t, &[5]).is_none());
        toggle(&mut t, &[0]);
        assert_eq!(rows(&t).len(), 2);
    }

    #[test]
    fn a_path_tells_where_its_thing_is_kept() {
        assert_eq!(place_of(r"C:\a", &['G', 'H'], &['Z']), Place::Local);
        assert_eq!(place_of(r"g:\My Drive\a", &['G', 'H'], &['Z']), Place::Cloud);
        assert_eq!(place_of(r"Z:\a", &['G', 'H'], &['Z']), Place::Network);
        assert_eq!(place_of(r"\\nas\share\a", &[], &[]), Place::Network);
        assert_eq!(name_of(r"C:\work\a.xlsx"), "a.xlsx");
        assert_eq!(name_of(r"C:\work\folder\"), "folder");
        assert_eq!(name_of(r"C:\"), r"C:\");
    }

    #[test]
    fn a_store_is_never_without_a_binder() {
        let mut s = Store { current: 7, patterns: Vec::new() }.mended("バインダー 1");
        assert_eq!((s.current, s.patterns.len()), (0, 1));
        assert!(s.add_pattern("案件A") && s.current == 1);
        assert!(!s.add_pattern(" "));
        s.top_mut().unwrap().push(link(r"C:\x"));
        assert!(s.rename_pattern("案件B"));
        assert_eq!(s.current().map(|p| p.name.as_str()), Some("案件B"));
        s.remove_pattern();
        assert_eq!((s.current, s.patterns.len()), (0, 1));
        s.top_mut().unwrap().push(link(r"C:\y"));
        s.remove_pattern();
        assert_eq!(s.patterns.len(), 1, "the last one stays");
        assert!(s.patterns[0].children.is_empty(), "emptied");
        s.select(3);
        assert_eq!(s.current, 0);
    }
}
