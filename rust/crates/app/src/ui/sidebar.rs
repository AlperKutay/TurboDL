//! The sidebar (`Sidebar.tsx`, `.sidebar` / `.side-item` in `styles.css`): all downloads, the
//! categories and the status filters with their counts, then Instagram's Saved and Profiles.

use std::sync::LazyLock;

use eframe::egui::{
    self, Align2, CornerRadius, CursorIcon, FontId, Frame, Margin, RichText, Sense, Vec2, vec2,
};
use turbodl_core::model::Category;

use super::fonts;
use super::icons::{self, IconName};
use super::model::{Counts, Filter, StatusFilter, category_icon};
use super::theme::{Palette, palette_of};

/// `.sidebar`'s width, padding and border included.
pub const WIDTH: f32 = 210.0;

/// TS `STATUS_FILTERS`.
const STATUS_FILTERS: [(StatusFilter, &str, IconName); 3] = [
    (StatusFilter::Active, "Active", IconName::Download),
    (StatusFilter::Completed, "Completed", IconName::Check),
    (StatusFilter::Queue, "Queue", IconName::Queue),
];

/// The frame of `.sidebar`: `--panel`, padding 10/8 (the border is the panel's separator line).
pub fn frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.panel)
        .inner_margin(Margin::symmetric(8, 10))
}

/// `.side-title`: margin 14 10 6, 11px, 600, uppercase, `--muted`.
fn title(ui: &mut egui::Ui, p: &Palette, text: &str) {
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(
            RichText::new(text.to_uppercase())
                .font(fonts::semibold(11.0))
                .color(p.muted),
        );
    });
    ui.add_space(6.0);
}

/// What the main window shows: the downloads (filtered), or Instagram's Saved or Profiles (TS
/// `Section`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Downloads,
    Saved,
    Profiles,
}

/// What a click in the sidebar chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// A filter of the downloads (and the downloads with it).
    Filter(Filter),
    /// One of Instagram's sections.
    Section(Section),
}

/// `.side-item`: icon (16), label, count (11px, `--muted`; none for a section); padding 6/10,
/// radius 7, gap 9.
fn item(
    ui: &mut egui::Ui,
    p: &Palette,
    icon: IconName,
    label: &str,
    count: Option<usize>,
    active: bool,
) -> bool {
    let color = if active { p.accent } else { p.text };
    // `.side-item.active` is 600, its count too
    let font = |size| {
        if active {
            fonts::semibold(size)
        } else {
            FontId::proportional(size)
        }
    };
    let name = label;
    let label = ui
        .painter()
        .layout_no_wrap(label.to_string(), font(13.0), color);
    let count = count.map(|count| {
        ui.painter()
            .layout_no_wrap(count.to_string(), font(11.0), p.muted)
    });
    let height = 6.0 + label.size().y.max(16.0) + 6.0;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, active, name));
    if ui.is_rect_visible(rect) {
        let fill = if active {
            Some(p.accent_soft)
        } else if response.hovered() {
            Some(p.panel_2)
        } else {
            None
        };
        if let Some(fill) = fill {
            ui.painter().rect_filled(rect, CornerRadius::same(7), fill);
        }
        let mid = rect.center().y;
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 10.0 + 8.0, mid),
            Vec2::splat(16.0),
        );
        icons::image(icon, 16.0, color).paint_at(ui, icon_rect);
        let label_rect =
            Align2::LEFT_CENTER.anchor_size(egui::pos2(icon_rect.right() + 9.0, mid), label.size());
        ui.painter().galley(label_rect.min, label, color);
        if let Some(count) = count {
            let count_rect = Align2::RIGHT_CENTER
                .anchor_size(egui::pos2(rect.right() - 10.0, mid), count.size());
            ui.painter().galley(count_rect.min, count, p.muted);
        }
    }
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// A line of the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    /// `.side-title` (written as in TS, shown uppercase).
    Title(&'static str),
    /// `.side-item` of a filter.
    Item {
        filter: Filter,
        label: &'static str,
        icon: IconName,
    },
    /// `.side-item` of an Instagram section (no count).
    Section {
        section: Section,
        label: &'static str,
        icon: IconName,
    },
}

/// The sidebar, top to bottom (`Sidebar.tsx`).
pub fn lines() -> &'static [Line] {
    static LINES: LazyLock<Vec<Line>> = LazyLock::new(|| {
        let mut lines = vec![
            Line::Item {
                filter: Filter::All,
                label: "All downloads",
                icon: IconName::List,
            },
            Line::Title("Categories"),
        ];
        lines.extend(Category::ALL.into_iter().map(|category| Line::Item {
            filter: Filter::Category(category),
            label: category.label(),
            icon: IconName::from_name(category_icon(category)).unwrap_or(IconName::File),
        }));
        lines.push(Line::Title("Status"));
        lines.extend(
            STATUS_FILTERS
                .into_iter()
                .map(|(status, label, icon)| Line::Item {
                    filter: Filter::Status(status),
                    label,
                    icon,
                }),
        );
        lines.extend([
            Line::Title("Instagram"),
            Line::Section {
                section: Section::Saved,
                label: "Saved",
                icon: IconName::Bookmark,
            },
            Line::Section {
                section: Section::Profiles,
                label: "Profiles",
                icon: IconName::User,
            },
        ]);
        lines
    });
    &LINES
}

/// The number beside a filter.
fn count_of(counts: &Counts, filter: Filter) -> usize {
    match filter {
        Filter::All => counts.all,
        Filter::Category(category) => counts.category(category),
        Filter::Status(StatusFilter::Active) => counts.active,
        Filter::Status(StatusFilter::Completed) => counts.completed,
        Filter::Status(StatusFilter::Queue) => counts.queue,
    }
}

/// Draws the sidebar's contents; what was clicked, if anything. A filter is shown active only
/// while the downloads are (`section`).
pub fn show(
    ui: &mut egui::Ui,
    counts: &Counts,
    current: Filter,
    section: Section,
) -> Option<Choice> {
    let p = palette_of(ui);
    let mut chosen = None;
    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for line in lines() {
            match *line {
                Line::Title(text) => title(ui, p, text),
                Line::Item {
                    filter,
                    label,
                    icon,
                } => {
                    let count = count_of(counts, filter);
                    let active = section == Section::Downloads && filter == current;
                    if item(ui, p, icon, label, Some(count), active) {
                        chosen = Some(Choice::Filter(filter));
                    }
                }
                Line::Section {
                    section: this,
                    label,
                    icon,
                } => {
                    if item(ui, p, icon, label, None, section == this) {
                        chosen = Some(Choice::Section(this));
                    }
                }
            }
        }
    });
    chosen
}
