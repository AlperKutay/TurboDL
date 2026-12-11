//! The downloads table (`DownloadTable.tsx`, `table.downloads` / `.progress` / `.empty` in
//! `styles.css`): the listed rows with their texts, built once per state or filter change, and
//! drawn virtualized (only the visible rows). Clicks and keys come back as [`TableInput`] and
//! [`Shortcut`]; the window applies them.

use std::collections::HashMap;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Key, Label, Layout, Margin, Modifiers, Pos2,
    RichText, Sense, Stroke, Vec2, WidgetInfo, vec2,
};
use egui_extras::{Column, TableBuilder};
use turbodl_core::manager::DownloadView;
use turbodl_core::model::{Category, DownloadStatus};

use super::fonts;
use super::icons::{self, IconName};
use super::model::{Filter, RowText, category_icon, matches_filter, row_text};
use super::selection::{ClickModifiers, Selection};
use super::theme::{Palette, over, paint_gradient, palette_of};

/// One listed download.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: String,
    /// Its position in the list the rows were built from.
    pub index: usize,
    pub status: DownloadStatus,
    pub category: Category,
    pub text: RowText,
}

impl AsRef<str> for Row {
    fn as_ref(&self) -> &str {
        &self.id
    }
}

/// The rows the table lists (TS `filterDownloads`, newest first), with their texts.
#[derive(Debug, Clone, Default)]
pub struct TableRows {
    rows: Vec<Row>,
    /// id → position in `rows`.
    position: HashMap<String, usize>,
}

impl TableRows {
    /// The downloads of `list` that `filter` lists, newest first (equal dates keep the list's
    /// order), with the texts of their cells.
    pub fn build(list: &[DownloadView], filter: Filter) -> Self {
        let mut order: Vec<usize> = (0..list.len())
            .filter(|&i| matches_filter(&list[i], filter))
            .collect();
        order.sort_by_key(|&i| std::cmp::Reverse(list[i].record.created_at));
        let rows: Vec<Row> = order
            .into_iter()
            .map(|index| {
                let d = &list[index];
                Row {
                    id: d.record.id.clone(),
                    index,
                    status: d.record.status,
                    category: d.record.category,
                    text: row_text(d),
                }
            })
            .collect();
        let position = rows
            .iter()
            .enumerate()
            .map(|(i, row)| (row.id.clone(), i))
            .collect();
        Self { rows, position }
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.position.contains_key(id)
    }

    /// The row of the download `id`.
    pub fn position(&self, id: &str) -> Option<usize> {
        self.position.get(id).copied()
    }
}

/// What a double-click does (TS `open` in `MainWindow.tsx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAction {
    OpenFile,
    Resume,
}

/// A completed download opens its file; a paused or failed one resumes; others do nothing.
pub fn open_action(status: DownloadStatus) -> Option<OpenAction> {
    match status {
        DownloadStatus::Completed => Some(OpenAction::OpenFile),
        DownloadStatus::Paused | DownloadStatus::Error => Some(OpenAction::Resume),
        _ => None,
    }
}

/// What happened on a row (`row` is its position in [`TableRows::rows`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TableInput {
    Click {
        row: usize,
        modifiers: ClickModifiers,
    },
    /// The second click of a double-click (the first came as a `Click`).
    DoubleClick { row: usize },
    /// A right-click, at `pos` (where the menu opens).
    ContextMenu { row: usize, pos: Pos2 },
}

/// The window's keys (`MainWindow.tsx` `onKey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    /// Delete: the delete dialog for the selection.
    Delete,
    /// Ctrl/⌘+A: select every listed row.
    SelectAll,
}

/// The shortcut pressed this frame, unless a text field has the keys. Delete only counts with
/// a selection. Ctrl/⌘+A is taken from egui's input so nothing else sees it.
pub fn shortcut(ctx: &egui::Context, has_selection: bool) -> Option<Shortcut> {
    if ctx.text_edit_focused() {
        return None;
    }
    ctx.input_mut(|i| {
        if i.consume_key(Modifiers::COMMAND, Key::A) {
            Some(Shortcut::SelectAll)
        } else if has_selection && i.key_pressed(Key::Delete) {
            Some(Shortcut::Delete)
        } else {
            None
        }
    })
}

/// The column titles, left to right.
pub const COLUMNS: [&str; 6] = ["File name", "Size", "Status", "Speed", "Time left", "Added"];

/// `.downloads td`: padding 7/10 (`th`: 8/10, see [`HEADER_HEIGHT`]).
const CELL_MARGIN: Margin = Margin::symmetric(10, 7);
/// The CSS widths of the fixed columns (`border-box`: padding included). The name takes the rest.
const FIXED_WIDTHS: [f32; 5] = [90.0, 190.0, 100.0, 100.0, 130.0];
/// The header's inner height: a 12px line plus 1px more padding above and below than a `td`.
const HEADER_HEIGHT: f32 = 19.0;
/// A row's inner height: the category badge (24).
const ROW_HEIGHT: f32 = 24.0;

/// `.cat-*`: the category badge's icon colour.
fn category_color(category: Category, p: &Palette) -> Color32 {
    let hex = |rgb: u32| Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
    match category {
        Category::Video => hex(0xe11d48),
        Category::Music => hex(0x9333ea),
        Category::Programs => hex(0x2563eb),
        Category::Archives => hex(0xd97706),
        Category::Documents => hex(0x0891b2),
        Category::Images => hex(0x16a34a),
        Category::Other => p.muted,
    }
}

/// Text that doesn't take clicks from its row, cut with "…" when too long.
fn cell_text(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    ui.add(
        Label::new(RichText::new(text).color(color))
            .selectable(false)
            .truncate()
            .show_tooltip_when_elided(false),
    )
}

/// `td.col-name`: the category badge (24×24, radius 6, `--panel-2`) and the file name.
fn name_cell(ui: &mut egui::Ui, p: &Palette, row: &Row) {
    ui.spacing_mut().item_spacing.x = 8.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), p.panel_2);
        let icon = IconName::from_name(category_icon(row.category)).unwrap_or(IconName::File);
        icons::image(icon, 16.0, category_color(row.category, p)).paint_at(
            ui,
            egui::Rect::from_center_size(rect.center(), Vec2::splat(16.0)),
        );
    }
    cell_text(ui, &row.text.name, p.text).on_hover_text(&row.text.name_tooltip);
}

/// `.progress.progress-<status>`: 20 high, radius 6, `--panel-2`; the fill by status; the label
/// (11.5px) on top. Its tooltip is the error, else the label.
fn progress_cell(ui: &mut egui::Ui, p: &Palette, row: &Row) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    response
        .widget_info(|| WidgetInfo::labeled(egui::Role::ProgressIndicator, true, &row.text.status));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        painter.rect_filled(rect, CornerRadius::same(6), p.panel_2);
        let width = match row.status {
            DownloadStatus::Error => rect.width(),
            _ => rect.width() * row.text.progress.clamp(0.0, 1.0),
        };
        if width > 0.0 {
            let fill = egui::Rect::from_min_size(rect.min, vec2(width, rect.height()));
            // the bar's rounded corners clip the fill; its right end is square until it is full
            let right = if width >= rect.width() - 0.5 { 6 } else { 0 };
            let radius = CornerRadius {
                nw: 6,
                sw: 6,
                ne: right,
                se: right,
            };
            let solid = match row.status {
                DownloadStatus::Downloading => None,
                DownloadStatus::Completed => Some(over(p.panel_2, p.ok, 0.85)),
                DownloadStatus::Error => Some(over(p.panel_2, p.danger, 0.25)),
                _ => Some(over(p.panel_2, p.muted, 0.45)),
            };
            match solid {
                Some(color) => {
                    painter.rect_filled(fill, radius, color);
                }
                None => paint_gradient(ui, fill, radius, 0.85),
            }
        }
        // `.progress-label`: 11.5px, 600
        let font = fonts::semibold(11.5);
        let pos = rect.left_center() + vec2(8.0, 0.0);
        match row.status {
            DownloadStatus::Downloading | DownloadStatus::Completed => {
                // white with `text-shadow: 0 1px 2px rgba(0, 0, 0, 0.35)`
                let shadow = Color32::from_black_alpha(89);
                painter.text(
                    pos + vec2(0.0, 1.0),
                    Align2::LEFT_CENTER,
                    &row.text.status,
                    font.clone(),
                    shadow,
                );
                painter.text(
                    pos,
                    Align2::LEFT_CENTER,
                    &row.text.status,
                    font,
                    Color32::WHITE,
                );
            }
            DownloadStatus::Error => {
                painter.text(pos, Align2::LEFT_CENTER, &row.text.status, font, p.danger);
            }
            _ => {
                painter.text(pos, Align2::LEFT_CENTER, &row.text.status, font, p.text);
            }
        }
    }
    response.on_hover_text(&row.text.status_tooltip);
}

/// `.empty`: the download icon (40), "No downloads yet." and the hint, centred, `--muted`.
fn empty_state(ui: &mut egui::Ui, p: &Palette) {
    let height = 40.0 + 4.0 + 2.0 * 26.0;
    ui.add_space(((ui.available_height() - height) / 2.0).max(0.0));
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.add(icons::image(IconName::Download, 40.0, p.muted));
        ui.add_space(4.0);
        ui.label(RichText::new("No downloads yet.").color(p.muted));
        ui.add_space(4.0);
        ui.label(
            RichText::new("Click a file in your browser or start with “Add URL”.").color(p.muted),
        );
    });
}

/// Draws the table (or the empty state); what was clicked, if anything.
pub fn show(ui: &mut egui::Ui, rows: &TableRows, selection: &Selection) -> Option<TableInput> {
    let p = palette_of(ui);
    if rows.is_empty() {
        empty_state(ui, p);
        return None;
    }
    let mut input = None;
    ui.scope(|ui| {
        let table = &mut ui.visuals_mut().table;
        table.striped = false;
        table.header_fill = p.bg;
        table.hovered_row_fill = Some(p.row_hover);
        table.selected_row_fill = Some(p.row_selected);
        table.header_stroke = Stroke::new(1.0, p.border);
        table.row_stroke = Stroke::new(1.0, p.border);
        table.column_stroke = Stroke::NONE;
        table.cell_margin = CELL_MARGIN;
        ui.style_mut().interaction.selectable_labels = false;
        let margin = CELL_MARGIN.sum().x;
        let mut builder = TableBuilder::new(ui)
            .id_salt("downloads")
            .striped(false)
            .sense(Sense::click())
            .auto_shrink([false, false])
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::remainder().at_least(60.0).clip(true));
        for width in FIXED_WIDTHS {
            builder = builder.column(Column::exact(width - margin).clip(true));
        }
        builder
            .header(HEADER_HEIGHT, |mut header| {
                for title in COLUMNS {
                    header.col(|ui| {
                        ui.add(
                            Label::new(
                                RichText::new(title)
                                    .font(fonts::semibold(12.0))
                                    .color(p.muted),
                            )
                            .selectable(false)
                            .truncate(),
                        );
                    });
                }
            })
            .body(|body| {
                body.rows(ROW_HEIGHT, rows.len(), |mut table_row| {
                    let i = table_row.index();
                    let row = &rows.rows()[i];
                    table_row.set_selected(selection.contains(&row.id));
                    table_row.col(|ui| name_cell(ui, p, row));
                    table_row.col(|ui| {
                        cell_text(ui, &row.text.size, p.text);
                    });
                    table_row.col(|ui| progress_cell(ui, p, row));
                    table_row.col(|ui| {
                        cell_text(ui, &row.text.speed, p.text);
                    });
                    table_row.col(|ui| {
                        cell_text(ui, &row.text.eta, p.text);
                    });
                    table_row.col(|ui| {
                        cell_text(ui, &row.text.date, p.muted);
                    });
                    let response = table_row.response();
                    if response.double_clicked() {
                        input = Some(TableInput::DoubleClick { row: i });
                    } else if response.clicked() {
                        let m = response.ctx.input(|i| i.modifiers);
                        input = Some(TableInput::Click {
                            row: i,
                            modifiers: ClickModifiers {
                                shift: m.shift,
                                command: m.command || m.ctrl,
                            },
                        });
                    } else if response.secondary_clicked() {
                        let pos = response
                            .interact_pointer_pos()
                            .unwrap_or_else(|| response.rect.center());
                        input = Some(TableInput::ContextMenu { row: i, pos });
                    }
                });
            });
    });
    input
}
