//! A download's context menu (`ContextMenu.tsx`, `.context-menu` in `styles.css`): its items for
//! the right-clicked download's status, drawn as a popup where the click was. A click on an item
//! reports its [`MenuAction`]; the window carries it out on [`MenuState::ids`].

use eframe::egui::{
    self, Align2, CornerRadius, CursorIcon, FontId, Frame, Id, Margin, PopupAnchor,
    PopupCloseBehavior, PopupKind, Pos2, Sense, Stroke, WidgetInfo, vec2,
};
use turbodl_core::manager::DownloadView;
use turbodl_core::model::{DownloadKind, DownloadStatus};

use super::theme::{Palette, palette_of};

/// What a menu item does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    /// "Open": the finished file.
    Open,
    /// "Show in folder" / "Open folder".
    ShowInFolder,
    Pause,
    /// "Resume" / "Start now".
    Resume,
    /// "Copy link": the download's address to the clipboard.
    CopyLink,
    /// "Refresh link…": the refresh dialog.
    RefreshLink,
    /// "Remove from list": the delete dialog, files kept.
    Remove,
    /// "Delete with file": the delete dialog, files deleted.
    DeleteWithFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuItem {
    pub label: &'static str,
    pub action: MenuAction,
    /// `.danger`: `--danger` text.
    pub danger: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuLine {
    Item(MenuItem),
    /// `<hr>`.
    Separator,
}

const fn item(label: &'static str, action: MenuAction) -> MenuLine {
    MenuLine::Item(MenuItem {
        label,
        action,
        danger: false,
    })
}

/// The menu of a download, top to bottom, as `ContextMenu.tsx` shows it.
pub fn items(d: &DownloadView) -> Vec<MenuLine> {
    let status = d.record.status;
    let completed = status == DownloadStatus::Completed;
    let can_pause = matches!(status, DownloadStatus::Downloading | DownloadStatus::Queued);
    let can_resume = matches!(
        status,
        DownloadStatus::Paused | DownloadStatus::Error | DownloadStatus::Scheduled
    );
    let mut lines = Vec::with_capacity(9);
    if completed {
        lines.push(item("Open", MenuAction::Open));
    }
    lines.push(item(
        if completed {
            "Show in folder"
        } else {
            "Open folder"
        },
        MenuAction::ShowInFolder,
    ));
    if can_pause {
        lines.push(item("Pause", MenuAction::Pause));
    }
    if can_resume {
        lines.push(item(
            if status == DownloadStatus::Scheduled {
                "Start now"
            } else {
                "Resume"
            },
            MenuAction::Resume,
        ));
    }
    lines.push(item("Copy link", MenuAction::CopyLink));
    if d.record.kind == DownloadKind::Http
        && matches!(status, DownloadStatus::Error | DownloadStatus::Paused)
    {
        lines.push(item("Refresh link…", MenuAction::RefreshLink));
    }
    lines.push(MenuLine::Separator);
    lines.push(item("Remove from list", MenuAction::Remove));
    lines.push(MenuLine::Item(MenuItem {
        label: "Delete with file",
        action: MenuAction::DeleteWithFile,
        danger: true,
    }));
    lines
}

/// An open menu (TS `MenuState`): where it opened, the download right-clicked and the downloads
/// it acts on.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuState {
    pub pos: Pos2,
    pub id: String,
    pub ids: Vec<String>,
}

/// `.context-menu`: `--panel`, 1px `--border`, radius 9, padding 5, `--shadow`.
fn frame(ui: &egui::Ui, p: &Palette) -> Frame {
    Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(5))
        .shadow(ui.visuals().popup_shadow)
}

/// `.context-menu` min-width 210 less its padding: the least width of the items.
const MIN_ITEM_WIDTH: f32 = 200.0;

/// `.context-menu button`: padding 7/10, radius 6, `--accent-soft` under the pointer; `width`
/// wide.
fn menu_item(ui: &mut egui::Ui, p: &Palette, item: &MenuItem, width: f32) -> bool {
    let color = if item.danger { p.danger } else { p.text };
    let galley =
        ui.painter()
            .layout_no_wrap(item.label.to_string(), FontId::proportional(13.0), color);
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, galley.size().y + 14.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(egui::Role::MenuItem, true, item.label));
    if ui.is_rect_visible(rect) {
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(6), p.accent_soft);
        }
        let pos =
            Align2::LEFT_CENTER.anchor_size(rect.left_center() + vec2(10.0, 0.0), galley.size());
        ui.painter().galley(pos.min, galley, color);
    }
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// `<hr>`: margin 4 0, 1px `--border`.
fn separator(ui: &mut egui::Ui, p: &Palette, width: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 9.0), Sense::hover());
    ui.painter()
        .hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.border));
}

/// Draws the menu of `d` while `open`; a click anywhere, Escape or the window losing focus (TS
/// `blur`) closes it. The item clicked, if any.
pub fn show(
    ui: &mut egui::Ui,
    menu: &MenuState,
    d: &DownloadView,
    open: &mut bool,
) -> Option<MenuAction> {
    let blurred = ui.input(|i| {
        i.events
            .iter()
            .any(|e| matches!(e, egui::Event::WindowFocused(false)))
    });
    if blurred {
        *open = false;
        return None;
    }
    let p = palette_of(ui);
    // a new id for each right-click, so a menu reopened elsewhere starts afresh
    let id = Id::unique((
        "download-menu",
        &menu.id,
        menu.pos.x.to_bits(),
        menu.pos.y.to_bits(),
    ));
    let lines = items(d);
    // as wide as the longest label with its padding, at least the CSS min-width
    let width = lines
        .iter()
        .filter_map(|line| match line {
            MenuLine::Item(item) => Some(
                ui.painter()
                    .layout_no_wrap(item.label.to_string(), FontId::proportional(13.0), p.text)
                    .size()
                    .x
                    + 20.0,
            ),
            MenuLine::Separator => None,
        })
        .fold(MIN_ITEM_WIDTH, f32::max);
    let mut chosen = None;
    egui::Popup::new(
        id,
        ui.ctx().clone(),
        PopupAnchor::Position(menu.pos),
        ui.layer_id(),
    )
    .kind(PopupKind::Menu)
    .open_bool(open)
    .close_behavior(PopupCloseBehavior::CloseOnClick)
    .frame(frame(ui, p))
    .show(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for line in &lines {
            match line {
                MenuLine::Item(item) => {
                    if menu_item(ui, p, item, width) {
                        chosen = Some(item.action);
                    }
                }
                MenuLine::Separator => separator(ui, p, width),
            }
        }
    });
    if chosen.is_some() {
        *open = false;
    }
    chosen
}
