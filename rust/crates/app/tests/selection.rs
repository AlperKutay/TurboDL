//! The table's selection rules (`DownloadTable.tsx` `click`, `MainWindow.tsx` `selectedIds`, the
//! Ctrl/⌘+A handler and `onContextMenu`), on a plain list of row ids.

use turbodl_app::ui::selection::{ClickModifiers, Selection};

const ROWS: [&str; 5] = ["a", "b", "c", "d", "e"];

const PLAIN: ClickModifiers = ClickModifiers {
    shift: false,
    command: false,
};
const COMMAND: ClickModifiers = ClickModifiers {
    shift: false,
    command: true,
};
const SHIFT: ClickModifiers = ClickModifiers {
    shift: true,
    command: false,
};

/// The selected ids in row order (TS `selectedIds`).
fn selected(selection: &Selection) -> Vec<String> {
    selection.ids_in(&ROWS)
}

#[test]
fn a_click_selects_only_that_row() {
    let mut s = Selection::default();
    s.click(&ROWS, "b", PLAIN);
    assert_eq!(selected(&s), ["b"]);
    s.click(&ROWS, "d", PLAIN);
    assert_eq!(selected(&s), ["d"]);
    assert_eq!(s.anchor(), Some("d"));
}

#[test]
fn ctrl_click_toggles_a_row_and_moves_the_anchor() {
    let mut s = Selection::default();
    s.click(&ROWS, "b", PLAIN);
    s.click(&ROWS, "d", COMMAND);
    assert_eq!(selected(&s), ["b", "d"]);
    assert_eq!(s.anchor(), Some("d"));
    s.click(&ROWS, "b", COMMAND);
    assert_eq!(selected(&s), ["d"]);
    assert_eq!(s.anchor(), Some("b"));
}

#[test]
fn shift_click_selects_the_range_from_the_anchor_either_way() {
    let mut s = Selection::default();
    s.click(&ROWS, "b", PLAIN);
    s.click(&ROWS, "d", SHIFT);
    assert_eq!(selected(&s), ["b", "c", "d"]);
    // the anchor stays where it was: a second shift-click spans from it again
    assert_eq!(s.anchor(), Some("b"));
    s.click(&ROWS, "a", SHIFT);
    assert_eq!(selected(&s), ["a", "b"]);
    // shift with ctrl: the range wins, as in TS (shift is checked first)
    s.click(
        &ROWS,
        "e",
        ClickModifiers {
            shift: true,
            command: true,
        },
    );
    assert_eq!(selected(&s), ["b", "c", "d", "e"]);
}

#[test]
fn shift_click_without_a_visible_anchor_is_a_plain_click() {
    let mut s = Selection::default();
    s.click(&ROWS, "c", SHIFT);
    assert_eq!(selected(&s), ["c"]);
    assert_eq!(s.anchor(), Some("c"));

    // the anchor is not listed (removed, or filtered out): a plain or ctrl click
    s.click(&["x", "c"], "x", PLAIN);
    s.click(&ROWS, "e", SHIFT);
    assert_eq!(selected(&s), ["e"]);
    s.click(&["x"], "x", PLAIN);
    s.click(
        &ROWS,
        "a",
        ClickModifiers {
            shift: true,
            command: true,
        },
    );
    assert_eq!(
        s.ids_in(&["x", "a"]),
        ["x", "a"],
        "falls back to ctrl's toggle"
    );
}

#[test]
fn select_all_takes_every_listed_row_and_keeps_the_anchor() {
    let mut s = Selection::default();
    s.click(&ROWS, "c", PLAIN);
    s.select_all(&ROWS);
    assert_eq!(selected(&s), ROWS);
    assert_eq!(s.anchor(), Some("c"));
    s.click(&ROWS, "e", SHIFT);
    assert_eq!(selected(&s), ["c", "d", "e"]);
}

#[test]
fn selected_ids_are_in_row_order_and_only_the_listed_ones() {
    let mut s = Selection::default();
    s.click(&ROWS, "d", PLAIN);
    s.click(&ROWS, "a", COMMAND);
    s.click(&ROWS, "c", COMMAND);
    assert_eq!(selected(&s), ["a", "c", "d"]);
    assert_eq!(s.ids_in(&["d", "x", "c"]), ["d", "c"]);
    assert_eq!(s.first_in(&ROWS), Some("a"), "the details panel's row");
    assert_eq!(s.first_in(&["x", "d"]), Some("d"));
    assert_eq!(s.first_in(&["x"]), None);
}

#[test]
fn pruning_drops_rows_that_are_gone() {
    let mut s = Selection::default();
    s.select_all(&ROWS);
    s.retain(|id| id != "b" && id != "d");
    assert_eq!(s.len(), 3);
    assert!(!s.contains("b"));
    assert_eq!(selected(&s), ["a", "c", "e"]);
    s.retain(|_| false);
    assert!(s.is_empty());
}

#[test]
fn right_click_on_a_selected_row_acts_on_the_whole_selection() {
    let mut s = Selection::default();
    s.click(&ROWS, "b", PLAIN);
    s.click(&ROWS, "d", COMMAND);
    assert_eq!(s.for_menu(&ROWS, "d"), ["b", "d"]);
    assert_eq!(selected(&s), ["b", "d"]);
}

#[test]
fn right_click_elsewhere_selects_that_row_alone_and_keeps_the_anchor() {
    let mut s = Selection::default();
    s.click(&ROWS, "b", PLAIN);
    s.click(&ROWS, "c", COMMAND);
    assert_eq!(s.for_menu(&ROWS, "e"), ["e"]);
    assert_eq!(selected(&s), ["e"]);
    assert_eq!(s.anchor(), Some("c"));
}

#[test]
fn clear_empties_the_selection() {
    let mut s = Selection::default();
    s.select_all(&ROWS);
    s.clear();
    assert!(s.is_empty());
    assert_eq!(selected(&s), Vec::<String>::new());
}
