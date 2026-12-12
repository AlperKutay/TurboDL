//! The status bar (`StatusBar.tsx`, `.statusbar`) and the bridge banner above the body
//! (`MainWindow.tsx`, `.banner.banner-error`).

use eframe::egui::{self, Align, Frame, Layout, Margin, RichText};
use turbodl_core::instagram::backup::{BackupState, BackupView};
use turbodl_core::manager::DownloadView;

use super::model::status_bar_text;
use super::theme::{Palette, over, palette_of};
use crate::core::BridgeStatus;

/// The frame of `.statusbar`: `--panel`, padding 5/12 (the border is the panel's separator line).
pub fn frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.panel)
        .inner_margin(Margin::symmetric(12, 5))
}

/// The Instagram backup's line, while it runs.
pub fn backup_text(backup: Option<&BackupView>) -> Option<String> {
    let backup = backup.filter(|b| b.state == BackupState::Running)?;
    Some(format!("Backing up {} · {} done", backup.name, backup.done))
}

/// The downloads' summary on the left, the Instagram backup running in the middle, the bridge on
/// the right (11.5px; `justify-content: space-between`).
pub fn show(
    ui: &mut egui::Ui,
    downloads: &[DownloadView],
    bridge: &BridgeStatus,
    backup: Option<&BackupView>,
) {
    let p = palette_of(ui);
    let (left, right) = status_bar_text(downloads, bridge);
    ui.horizontal(|ui| {
        let left = ui.label(RichText::new(left).size(11.5).color(p.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let color = if bridge.ok { p.ok } else { p.danger };
            let right = ui.label(RichText::new(right).size(11.5).color(color));
            if let Some(text) = backup_text(backup) {
                let galley = ui.painter().layout_no_wrap(
                    text.clone(),
                    egui::FontId::proportional(11.5),
                    p.muted,
                );
                // midway between the two, as `space-between` puts a third
                let middle = (left.rect.right() + right.rect.left()) / 2.0;
                let pos = egui::pos2(middle - galley.size().x / 2.0, right.rect.top());
                let rect = egui::Rect::from_min_size(pos, galley.size());
                ui.put(
                    rect,
                    egui::Label::new(RichText::new(text).size(11.5).color(p.muted)),
                );
            }
        });
    });
}

/// The banner's text, when the extension can't reach the app.
pub fn banner_text(bridge: &BridgeStatus) -> Option<String> {
    (!bridge.ok).then(|| {
        format!(
            "The browser extension cannot reach the app: {}",
            bridge.error.as_deref().unwrap_or("bridge closed")
        )
    })
}

/// The frame of `.banner-error`: `rgba(220, 38, 38, 0.12)` over `--bg`, padding 8/14.
pub fn banner_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(over(p.bg, p.danger, 0.12))
        .inner_margin(Margin::symmetric(14, 8))
}

/// `.banner`: 12.5px, `--danger`.
pub fn show_banner(ui: &mut egui::Ui, text: &str) {
    let p = palette_of(ui);
    ui.label(RichText::new(text).size(12.5).color(p.danger));
}
