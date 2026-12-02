//! The sidebar as its user arranges it (this fork's own): the order of the sections, the order of the rows of a section, the
//! sections that are folded, and the names the user gives the drives. The settings keep what was chosen (`sidebar_order`,
//! `sidebar_item_order`, `sidebar_collapsed`, `sidebar_section_names`, `sidebar_section_colors`, `drive_labels`); what is here is the reckoning, which asks nothing of the disk
//! or of the interface and is tested on its own.
//!
//! A thing the settings do not name keeps its usual place: an empty setting is the sidebar as it always was, and a drive
//! plugged in later, or a section a newer version adds, stands after the ones that were arranged.

use std::collections::BTreeMap;
use std::sync::RwLock;

/// The sections that can be moved and folded, in their usual order. The pinned folders and the folder tree stay above them,
/// the Recycle Bin and Settings below. ("pc": this computer's drives and devices as a tree, `workspace::pc_tree`.)
pub const SECTIONS: [&str; 7] = ["pc", "drives", "devices", "cloud", "libraries", "network", "tags"];

/// The pinned folders' section: it can be folded, not moved.
pub const PINS: &str = "pins";

/// The sections in the order to draw them: the saved ones first, as saved, then the others as usual. A name that is no
/// section (a file written by hand, an older version) is passed over, and one named twice counts once.
pub fn section_order(saved: &[String]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::with_capacity(SECTIONS.len());
    for s in saved {
        if let Some(k) = SECTIONS.iter().find(|k| **k == s.as_str()) {
            if !out.contains(k) {
                out.push(k);
            }
        }
    }
    for k in SECTIONS {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

/// How a row is named in the saved order: its path or id without regard to case (`C:\` and `c:\` are one drive).
pub fn key_of(text: &str) -> String {
    text.to_lowercase()
}

/// `items` in the saved order: the ones `order` names first, as it names them, then the others as they came.
pub fn ordered<T>(items: Vec<T>, order: &[String], key: impl Fn(&T) -> String) -> Vec<T> {
    if order.is_empty() {
        return items;
    }
    let mut rest: Vec<(String, T)> = items.into_iter().map(|i| (key(&i), i)).collect();
    let mut out = Vec::with_capacity(rest.len());
    for k in order {
        if let Some(i) = rest.iter().position(|(have, _)| have == k) {
            out.push(rest.remove(i).1);
        }
    }
    out.extend(rest.into_iter().map(|(_, i)| i));
    out
}

/// The order after the row `from` was dropped on the row `to`: it takes that row's place, as a pinned folder does (moved
/// down it stands after the target, moved up before it). `keys` is what is drawn now, in its order. `None` when nothing
/// moves: the same row, or one that is not there.
pub fn moved(mut keys: Vec<String>, from: &str, to: &str) -> Option<Vec<String>> {
    let a = keys.iter().position(|k| k == from)?;
    let b = keys.iter().position(|k| k == to)?;
    if a == b {
        return None;
    }
    let item = keys.remove(a);
    keys.insert(b, item);
    Some(keys)
}

/// The folded sections after a click on the heading of `section`: folded when it was open, open when it was folded.
pub fn toggled(mut folded: Vec<String>, section: &str) -> Vec<String> {
    match folded.iter().position(|s| s == section) {
        Some(i) => {
            folded.remove(i);
        }
        None => folded.push(section.to_string()),
    }
    folded
}

/// The names the user gave the drives, by letter. Read where a drive's name is made (`places::drive_name`), which is called
/// from threads that have no settings at hand; `Settings::apply_side_effects` keeps it up to date.
static LABELS: RwLock<BTreeMap<char, String>> = RwLock::new(BTreeMap::new());

/// Takes the names over from the settings (`drive_labels`: "C" → "Work").
pub fn set_labels(labels: &BTreeMap<String, String>) {
    let map = labels.iter().filter_map(|(letter, name)| Some((letter_of(letter)?, clean_label(name)?))).collect();
    if let Ok(mut l) = LABELS.write() {
        *l = map;
    }
}

/// The name the user gave the drive `letter`, when there is one.
pub fn label_of(letter: char) -> Option<String> {
    LABELS.read().ok()?.get(&letter.to_ascii_uppercase()).cloned()
}

/// "c", "C" or "C:" → 'C'.
pub fn letter_of(text: &str) -> Option<char> {
    let c = text.trim().chars().next()?;
    c.is_ascii_alphabetic().then(|| c.to_ascii_uppercase())
}

/// A name as it is kept: without the spaces around it, and none at all when nothing is left (the drive's own name is back).
pub fn clean_label(text: &str) -> Option<String> {
    let t: String = text.trim().chars().take(64).collect();
    (!t.is_empty()).then_some(t)
}

/// A drive's name with the user's own in place of the volume's: "Work (C:)", as Explorer writes "Local Disk (C:)".
pub fn labelled(label: &str, letter: char) -> String {
    format!("{label} ({letter}:)")
}

/// The colours a section's heading can be given: (the name kept in the settings, the colour as 0xRRGGBB, its name in English
/// and in Japanese). The heading is filled with the colour thinned out, so that its words stay readable in both themes.
pub const COLORS: [(&str, u32, &str, &str); 8] = [
    ("red", 0xE5484D, "Red", "赤"),
    ("orange", 0xF76B15, "Orange", "オレンジ"),
    ("yellow", 0xE2B100, "Yellow", "黄"),
    ("green", 0x30A46C, "Green", "緑"),
    ("teal", 0x12A594, "Teal", "青緑"),
    ("blue", 0x3E8EF7, "Blue", "青"),
    ("purple", 0x8E4EC6, "Purple", "紫"),
    ("gray", 0x8B8D98, "Gray", "グレー"),
];

/// The colour a saved name stands for: one of [`COLORS`], or "#RRGGBB" written into the settings by hand.
pub fn color_of(saved: &str) -> Option<u32> {
    let t = saved.trim();
    if let Some(c) = COLORS.iter().find(|c| c.0.eq_ignore_ascii_case(t)) {
        return Some(c.1);
    }
    let hex = t.strip_prefix('#')?;
    (hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| u32::from_str_radix(hex, 16).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn nothing_saved_is_the_usual_order_of_the_sections() {
        assert_eq!(section_order(&[]), SECTIONS.to_vec());
    }

    #[test]
    fn saved_sections_come_first_and_the_others_keep_their_usual_order() {
        assert_eq!(section_order(&s(&["tags", "cloud"])), ["tags", "cloud", "pc", "drives", "devices", "libraries", "network"]);
        // a name that is no section, and one named twice
        assert_eq!(section_order(&s(&["nothing", "network", "network", "pins"])), ["network", "pc", "drives", "devices", "cloud", "libraries", "tags"]);
    }

    #[test]
    fn rows_follow_the_saved_order_and_new_ones_stand_after_them() {
        let drives = vec!["c:\\", "d:\\", "e:\\", "f:\\"];
        let key = |d: &&str| key_of(d);
        assert_eq!(ordered(drives.clone(), &[], key), drives);
        assert_eq!(ordered(drives.clone(), &s(&["e:\\", "c:\\"]), key), ["e:\\", "c:\\", "d:\\", "f:\\"]);
        // a drive that is away is passed over, and comes back to its place when it is there again
        assert_eq!(ordered(drives.clone(), &s(&["z:\\", "f:\\"]), key), ["f:\\", "c:\\", "d:\\", "e:\\"]);
        // the case of a path does not matter
        assert_eq!(ordered(vec!["C:\\", "D:\\"], &s(&["d:\\"]), |d| key_of(d)), ["D:\\", "C:\\"]);
    }

    #[test]
    fn a_dropped_row_takes_the_place_of_the_row_it_was_dropped_on() {
        let keys = s(&["a", "b", "c", "d"]);
        // moved down: after the target; moved up: before it
        assert_eq!(moved(keys.clone(), "a", "c"), Some(s(&["b", "c", "a", "d"])));
        assert_eq!(moved(keys.clone(), "d", "b"), Some(s(&["a", "d", "b", "c"])));
        assert_eq!(moved(keys.clone(), "b", "b"), None);
        assert_eq!(moved(keys.clone(), "x", "b"), None);
        assert_eq!(moved(keys, "a", "x"), None);
    }

    #[test]
    fn a_click_on_a_heading_folds_the_section_and_the_next_opens_it() {
        let folded = toggled(Vec::new(), "cloud");
        assert_eq!(folded, ["cloud"]);
        let folded = toggled(folded, "tags");
        assert_eq!(folded, ["cloud", "tags"]);
        assert_eq!(toggled(folded, "cloud"), ["tags"]);
    }

    #[test]
    fn a_heading_colour_is_one_of_the_named_ones_or_a_hex_value() {
        assert_eq!(color_of("blue"), Some(0x3E8EF7));
        assert_eq!(color_of(" Blue "), Some(0x3E8EF7));
        assert_eq!(color_of("#1a8cff"), Some(0x1A8CFF));
        assert_eq!(color_of("#12"), None);
        assert_eq!(color_of("#zzzzzz"), None);
        assert_eq!(color_of(""), None);
        assert_eq!(color_of("nothing"), None);
    }

    #[test]
    fn a_drive_is_shown_by_the_name_its_user_gave_it() {
        assert_eq!(letter_of("c"), Some('C'));
        assert_eq!(letter_of("D:"), Some('D'));
        assert_eq!(letter_of(""), None);
        assert_eq!(letter_of("1"), None);
        assert_eq!(clean_label("  Work  "), Some("Work".to_string()));
        assert_eq!(clean_label("   "), None);
        assert_eq!(clean_label(&"x".repeat(100)).map(|l| l.len()), Some(64));
        assert_eq!(labelled("Work", 'C'), "Work (C:)");
        // (the one test that writes the names: the others do not read them)
        let mut names = BTreeMap::new();
        names.insert("g".to_string(), " Company ".to_string());
        names.insert("H".to_string(), "".to_string());
        set_labels(&names);
        assert_eq!(label_of('G'), Some("Company".to_string()));
        assert_eq!(label_of('g'), Some("Company".to_string()));
        assert_eq!(label_of('H'), None);
        set_labels(&BTreeMap::new());
        assert_eq!(label_of('G'), None);
    }
}
