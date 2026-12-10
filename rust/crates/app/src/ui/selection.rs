//! The table's selection, without any UI: the click rules of `DownloadTable.tsx` (`click`),
//! `MainWindow.tsx`'s `selectedIds`, its Ctrl/⌘+A handler and what a right-click selects
//! (`onContextMenu`). Rows are given as the listed ids, top to bottom.

use std::collections::HashSet;

/// The modifier keys held during a click.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClickModifiers {
    pub shift: bool,
    /// Ctrl, or ⌘ on macOS.
    pub command: bool,
}

/// The selected downloads and the anchor of Shift ranges.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    ids: HashSet<String>,
    /// The row last clicked without Shift (TS `anchor`).
    anchor: Option<String>,
}

fn position<S: AsRef<str>>(items: &[S], id: &str) -> Option<usize> {
    items.iter().position(|item| item.as_ref() == id)
}

impl Selection {
    pub fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn anchor(&self) -> Option<&str> {
        self.anchor.as_deref()
    }

    /// A click on the row `id`: Shift selects the range from the anchor (when it is listed) and
    /// keeps the anchor; otherwise Ctrl/⌘ toggles the row, a plain click selects it alone, and the
    /// row becomes the anchor.
    pub fn click<S: AsRef<str>>(&mut self, items: &[S], id: &str, modifiers: ClickModifiers) {
        if modifiers.shift
            && let Some(anchor) = &self.anchor
            && let (Some(a), Some(b)) = (position(items, anchor), position(items, id))
        {
            let (from, to) = if a < b { (a, b) } else { (b, a) };
            self.ids = items[from..=to]
                .iter()
                .map(|item| item.as_ref().to_string())
                .collect();
            return;
        }
        if modifiers.command {
            if !self.ids.remove(id) {
                self.ids.insert(id.to_string());
            }
        } else {
            self.select_only(id);
        }
        self.anchor = Some(id.to_string());
    }

    /// Ctrl/⌘+A: every listed row. The anchor stays.
    pub fn select_all<S: AsRef<str>>(&mut self, items: &[S]) {
        self.ids = items.iter().map(|item| item.as_ref().to_string()).collect();
    }

    /// A right-click on the row `id`: the downloads the menu acts on. On a selected row, the
    /// selected ones; elsewhere that row, which becomes the selection (the anchor stays).
    pub fn for_menu<S: AsRef<str>>(&mut self, items: &[S], id: &str) -> Vec<String> {
        if self.contains(id) {
            self.ids_in(items)
        } else {
            self.select_only(id);
            vec![id.to_string()]
        }
    }

    pub fn clear(&mut self) {
        self.ids.clear();
    }

    /// TS `selectedIds`: the selected rows among `items`, in their order.
    pub fn ids_in<S: AsRef<str>>(&self, items: &[S]) -> Vec<String> {
        if self.is_empty() {
            return Vec::new();
        }
        items
            .iter()
            .map(AsRef::as_ref)
            .filter(|id| self.contains(id))
            .map(str::to_string)
            .collect()
    }

    /// The topmost selected row among `items` (the details panel's download).
    pub fn first_in<'a, S: AsRef<str>>(&self, items: &'a [S]) -> Option<&'a str> {
        if self.is_empty() {
            return None;
        }
        items.iter().map(AsRef::as_ref).find(|id| self.contains(id))
    }

    /// Keeps the selected ids `keep` accepts: rows that were removed or are no longer listed
    /// drop out. The anchor stays; a Shift-click uses it only while it is listed.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.ids.retain(|id| keep(id));
    }

    fn select_only(&mut self, id: &str) {
        self.ids.clear();
        self.ids.insert(id.to_string());
    }
}
