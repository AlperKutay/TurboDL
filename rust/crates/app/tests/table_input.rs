//! The window's mouse and keyboard handling, run headless: egui frames with injected pointer and
//! key events, widgets found through their accessibility nodes. Covers what the toolbar, the
//! table, the context menu and the shortcuts report; applying it is the shell's job.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use eframe::egui::{
    self, Event, FullOutput, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2, pos2,
};
use turbodl_app::ui::context_menu::{self, MenuAction, MenuState};
use turbodl_app::ui::model::Filter;
use turbodl_app::ui::selection::{ClickModifiers, Selection};
use turbodl_app::ui::table::{self, Shortcut, TableInput, TableRows};
use turbodl_app::ui::toolbar::{self, ToolbarAction};
use turbodl_app::ui::{icons, theme};
use turbodl_core::manager::DownloadView;
use turbodl_core::model::{Category, DownloadKind, DownloadRecord, DownloadStatus};

struct Harness {
    ctx: egui::Context,
    time: f64,
    modifiers: Modifiers,
}

impl Harness {
    fn new() -> Self {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        icons::install(&ctx);
        ctx.enable_accesskit();
        Self {
            ctx,
            time: 0.0,
            modifiers: Modifiers::NONE,
        }
    }

    /// One frame of a 1120×700 window with these events.
    fn frame(&mut self, events: Vec<Event>, ui: &mut dyn FnMut(&mut egui::Ui)) -> FullOutput {
        self.time += 0.05;
        let mut all = vec![Event::ModifiersChanged(self.modifiers)];
        all.extend(events);
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1120.0, 700.0))),
            time: Some(self.time),
            events: all,
            ..Default::default()
        };
        let mut output = self.ctx.run_ui(input, |root| ui(root));
        // no renderer takes the textures
        output.textures_delta.clear();
        output
    }

    fn button(&self, pos: Pos2, button: PointerButton, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: self.modifiers,
        }
    }

    /// Moves to `pos`, presses and releases `button` there: three frames. The output of the last.
    fn click_with(
        &mut self,
        pos: Pos2,
        button: PointerButton,
        ui: &mut dyn FnMut(&mut egui::Ui),
    ) -> FullOutput {
        self.frame(vec![Event::PointerMoved(pos)], ui);
        let press = self.button(pos, button, true);
        self.frame(vec![press], ui);
        let release = self.button(pos, button, false);
        self.frame(vec![release], ui)
    }

    fn click(&mut self, pos: Pos2, ui: &mut dyn FnMut(&mut egui::Ui)) -> FullOutput {
        self.click_with(pos, PointerButton::Primary, ui)
    }

    fn key(&mut self, key: Key, ui: &mut dyn FnMut(&mut egui::Ui)) -> FullOutput {
        let modifiers = self.modifiers;
        let down = Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let up = Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers,
        };
        self.frame(vec![down, up], ui)
    }
}

/// The centre of the accessibility node labelled (or with the value) `text`.
fn find(output: &FullOutput, text: &str) -> Pos2 {
    try_find(output, text).unwrap_or_else(|| panic!("no widget {text:?}"))
}

fn try_find(output: &FullOutput, text: &str) -> Option<Pos2> {
    let update = output.platform_output.accesskit_update.as_ref()?;
    update.nodes.iter().find_map(|(_, node)| {
        let named = node.label() == Some(text) || node.value() == Some(text);
        let bounds = node.bounds()?;
        named.then(|| {
            pos2(
                ((bounds.x0 + bounds.x1) / 2.0) as f32,
                ((bounds.y0 + bounds.y1) / 2.0) as f32,
            )
        })
    })
}

fn view(id: &str, status: DownloadStatus, created_at: i64) -> DownloadView {
    DownloadView {
        record: DownloadRecord {
            id: id.into(),
            kind: DownloadKind::Http,
            url: format!("https://example.com/{id}.zip"),
            page_url: None,
            filename: format!("{id}.zip"),
            dir: "/dl".into(),
            category: Category::Archives,
            size: Some(1000),
            received: 500,
            status,
            error: None,
            headers: BTreeMap::new(),
            resumable: true,
            etag: None,
            last_modified: None,
            segments: Vec::new(),
            ytdlp: None,
            stream: None,
            via_scheduler: false,
            created_at,
            completed_at: None,
        },
        speed: 0.0,
        eta: None,
        connections: 0,
        note: None,
    }
}

/// Rows a (newest), b, c, d.
fn rows() -> TableRows {
    let list = vec![
        view("d", DownloadStatus::Paused, 1),
        view("c", DownloadStatus::Completed, 2),
        view("b", DownloadStatus::Queued, 3),
        view("a", DownloadStatus::Downloading, 4),
    ];
    TableRows::build(&list, Filter::All)
}

#[test]
fn disabled_toolbar_buttons_report_nothing() {
    for has_selection in [false, true] {
        let mut h = Harness::new();
        let got = Cell::new(None);
        let mut draw = |ui: &mut egui::Ui| {
            if let Some(action) = toolbar::show(ui, has_selection) {
                got.set(Some(action));
            }
        };
        let out = h.frame(vec![], &mut draw);
        for (label, action) in [
            ("Resume", ToolbarAction::Resume),
            ("Pause", ToolbarAction::Pause),
            ("Delete", ToolbarAction::Delete),
            ("Start all", ToolbarAction::StartAll),
        ] {
            let pos = find(&out, label);
            got.set(None);
            h.click(pos, &mut draw);
            let want = (has_selection || action == ToolbarAction::StartAll).then_some(action);
            assert_eq!(
                got.get(),
                want,
                "{label} with has_selection = {has_selection}"
            );
        }
    }
}

#[test]
fn table_clicks_report_the_row_and_the_modifiers() {
    let rows = rows();
    let selection = Selection::default();
    let mut h = Harness::new();
    let got = RefCell::new(Vec::new());
    let mut draw = |ui: &mut egui::Ui| {
        if let Some(input) = table::show(ui, &rows, &selection) {
            got.borrow_mut().push(input);
        }
    };
    let out = h.frame(vec![], &mut draw);
    // on the name (a label) and on the progress bar (painted): neither swallows the click
    let name = find(&out, "c.zip");
    h.click(name, &mut draw);
    let bar = find(&out, "Completed");
    h.click(bar, &mut draw);
    assert_eq!(
        got.take(),
        [
            TableInput::Click {
                row: 2,
                modifiers: ClickModifiers::default(),
            },
            TableInput::Click {
                row: 2,
                modifiers: ClickModifiers::default(),
            },
        ]
    );

    got.take();
    h.modifiers = Modifiers::COMMAND;
    h.click(find(&out, "a.zip"), &mut draw);
    h.modifiers = Modifiers::SHIFT;
    h.click(find(&out, "d.zip"), &mut draw);
    assert_eq!(
        got.take(),
        [
            TableInput::Click {
                row: 0,
                modifiers: ClickModifiers {
                    shift: false,
                    command: true,
                },
            },
            TableInput::Click {
                row: 3,
                modifiers: ClickModifiers {
                    shift: true,
                    command: false,
                },
            },
        ]
    );
}

#[test]
fn a_double_click_and_a_right_click_are_reported() {
    let rows = rows();
    let selection = Selection::default();
    let mut h = Harness::new();
    let got = RefCell::new(Vec::new());
    let mut draw = |ui: &mut egui::Ui| {
        if let Some(input) = table::show(ui, &rows, &selection) {
            got.borrow_mut().push(input);
        }
    };
    let out = h.frame(vec![], &mut draw);
    let pos = find(&out, "b.zip");
    h.click(pos, &mut draw);
    h.click(pos, &mut draw);
    assert!(
        got.borrow().contains(&TableInput::DoubleClick { row: 1 }),
        "{got:?}"
    );

    got.take();
    h.click_with(pos, PointerButton::Secondary, &mut draw);
    assert_eq!(got.take(), [TableInput::ContextMenu { row: 1, pos }]);
}

#[test]
fn an_empty_list_shows_the_empty_state() {
    let rows = TableRows::default();
    let selection = Selection::default();
    let mut h = Harness::new();
    let out = h.frame(vec![], &mut |ui| {
        table::show(ui, &rows, &selection);
    });
    find(&out, "No downloads yet.");
    find(
        &out,
        "Click a file in your browser or start with “Add URL”.",
    );
    assert!(try_find(&out, "File name").is_none());
}

#[test]
fn delete_and_select_all_work_only_when_no_text_field_has_focus() {
    let mut h = Harness::new();
    let got = RefCell::new(Vec::new());
    let mut text = String::new();
    let focus = Cell::new(false);
    let mut draw = |ui: &mut egui::Ui| {
        let field = ui.text_edit_singleline(&mut text);
        if focus.get() {
            field.request_focus();
        }
        if let Some(shortcut) = table::shortcut(ui.ctx(), true) {
            got.borrow_mut().push(shortcut);
        }
    };
    h.frame(vec![], &mut draw);
    h.key(Key::Delete, &mut draw);
    h.modifiers = Modifiers::COMMAND;
    h.key(Key::A, &mut draw);
    assert_eq!(got.take(), [Shortcut::Delete, Shortcut::SelectAll]);

    got.take();
    focus.set(true);
    h.modifiers = Modifiers::NONE;
    h.frame(vec![], &mut draw);
    h.key(Key::Delete, &mut draw);
    h.modifiers = Modifiers::COMMAND;
    h.key(Key::A, &mut draw);
    assert_eq!(got.take(), []);
}

#[test]
fn delete_needs_a_selection() {
    let mut h = Harness::new();
    let got = RefCell::new(Vec::new());
    let mut draw = |ui: &mut egui::Ui| {
        if let Some(shortcut) = table::shortcut(ui.ctx(), false) {
            got.borrow_mut().push(shortcut);
        }
    };
    h.key(Key::Delete, &mut draw);
    h.modifiers = Modifiers::COMMAND;
    h.key(Key::A, &mut draw);
    assert_eq!(got.take(), [Shortcut::SelectAll]);
}

#[test]
fn a_menu_item_click_reports_its_action_and_closes_the_menu() {
    let d = view("p", DownloadStatus::Paused, 1);
    let menu = MenuState {
        pos: pos2(300.0, 200.0),
        id: "p".into(),
        ids: vec!["p".into()],
    };
    let mut h = Harness::new();
    let mut open = true;
    let got = RefCell::new(Vec::new());
    let mut draw = |ui: &mut egui::Ui| {
        if open && let Some(action) = context_menu::show(ui, &menu, &d, &mut open) {
            got.borrow_mut().push(action);
        }
    };
    // a popup measures itself in its first frame and shows in the second
    h.frame(vec![], &mut draw);
    let out = h.frame(vec![], &mut draw);
    let pos = find(&out, "Resume");
    find(&out, "Refresh link…");
    h.click(pos, &mut draw);
    assert_eq!(got.take(), [MenuAction::Resume]);
    assert!(!open);
}

#[test]
fn escape_closes_the_menu() {
    let d = view("p", DownloadStatus::Completed, 1);
    let menu = MenuState {
        pos: pos2(300.0, 200.0),
        id: "p".into(),
        ids: vec!["p".into()],
    };
    let mut h = Harness::new();
    let mut open = true;
    let mut draw = |ui: &mut egui::Ui| {
        if open {
            context_menu::show(ui, &menu, &d, &mut open);
        }
    };
    h.frame(vec![], &mut draw);
    let out = h.frame(vec![], &mut draw);
    find(&out, "Show in folder");
    h.key(Key::Escape, &mut draw);
    assert!(!open);
}

#[test]
fn the_window_losing_focus_closes_the_menu() {
    let d = view("p", DownloadStatus::Completed, 1);
    let menu = MenuState {
        pos: pos2(300.0, 200.0),
        id: "p".into(),
        ids: vec!["p".into()],
    };
    let mut h = Harness::new();
    let open = Cell::new(true);
    let mut draw = |ui: &mut egui::Ui| {
        let mut still = open.get();
        if still {
            context_menu::show(ui, &menu, &d, &mut still);
        }
        open.set(still);
    };
    h.frame(vec![], &mut draw);
    h.frame(vec![Event::WindowFocused(true)], &mut draw);
    assert!(open.get(), "gaining focus keeps it");
    h.frame(vec![Event::WindowFocused(false)], &mut draw);
    assert!(!open.get());
}
