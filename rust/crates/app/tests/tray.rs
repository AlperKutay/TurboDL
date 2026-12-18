//! The tray's menu and click (`tray.ts`) and what closing the window does (`windows.ts`), without
//! a tray icon or a window.

use turbodl_app::ui::tray::{self, MenuEntry, MouseButton, MouseButtonState};
use turbodl_app::ui::{CloseAction, WindowCommand, close_action};

#[test]
fn closing_hides_only_with_close_to_tray_and_a_tray() {
    assert_eq!(close_action(true, true), CloseAction::Hide);
    // no tray to come back from (Linux without a tray host): closing quits
    assert_eq!(close_action(true, false), CloseAction::Quit);
    assert_eq!(close_action(false, true), CloseAction::Quit);
    assert_eq!(close_action(false, false), CloseAction::Quit);
}

#[test]
fn the_menu_is_show_pause_all_and_quit() {
    // `tray.ts`'s tooltip; the icon's id is the app's (`com.turbodl.app`)
    assert_eq!(tray::TOOLTIP, "TurboDL");
    assert_eq!(tray::ID, "com.turbodl.app");
    let shown: Vec<Option<(&str, WindowCommand)>> = tray::MENU
        .iter()
        .map(|entry| match entry {
            MenuEntry::Item { label, command, .. } => Some((*label, *command)),
            MenuEntry::Separator => None,
        })
        .collect();
    assert_eq!(
        shown,
        [
            Some(("Show TurboDL", WindowCommand::Show)),
            Some(("Pause all", WindowCommand::PauseAll)),
            None,
            Some(("Quit", WindowCommand::Quit)),
        ]
    );
    for entry in &tray::MENU {
        if let MenuEntry::Item { id, command, .. } = entry {
            assert_eq!(tray::menu_command(id), Some(*command));
        }
    }
    assert_eq!(tray::menu_command("something else"), None);
}

#[test]
fn a_left_click_shows_the_window_except_on_macos() {
    let left_up = tray::click_command(MouseButton::Left, MouseButtonState::Up);
    if cfg!(target_os = "macos") {
        // the menu opens there instead
        assert_eq!(left_up, None);
    } else {
        assert_eq!(left_up, Some(WindowCommand::Show));
    }
    // one click, not two
    assert_eq!(
        tray::click_command(MouseButton::Left, MouseButtonState::Down),
        None
    );
    assert_eq!(
        tray::click_command(MouseButton::Right, MouseButtonState::Up),
        None
    );
}

#[test]
fn the_tray_icon_is_the_electron_apps() {
    let expected: &[u8] = if cfg!(target_os = "macos") {
        // the template image for the menu bar, at the size a Retina menu bar draws it
        include_bytes!("../../../../apps/desktop/resources/icons/trayTemplate@2x.png")
    } else {
        include_bytes!("../../../../apps/desktop/resources/icons/tray.png")
    };
    assert_eq!(tray::ICON_PNG, expected);
    assert!(eframe::icon_data::from_png_bytes(tray::ICON_PNG).is_ok());
}
