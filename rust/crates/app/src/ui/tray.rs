//! The tray icon (`tray.ts`): tooltip `TurboDL (Rust preview)` (so it can be told apart from the
//! Electron app's `TurboDL` while both run), a menu with Show TurboDL, Pause all and Quit, and
//! on Windows and Linux a left click shows the window (on macOS a click opens the menu, as
//! Electron's does). Its handlers run on whatever thread the platform calls them on and only send
//! a [`WindowCommand`] to the main window, which runs it in its next pass.
//!
//! On Linux the icon is a StatusNotifierItem. Without a tray host on the session bus (GNOME
//! without the AppIndicator extension) nobody would show it, so no tray is made: the window then
//! starts shown and closing it quits.

use std::sync::Arc;

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
pub use tray_icon::{MouseButton, MouseButtonState};

use super::{WindowCommand, WindowRemote};

/// The tray icon's tooltip: the preview's name (`autostart::NAME`), not `tray.ts`'s `TurboDL`.
pub const TOOLTIP: &str = crate::autostart::NAME;
/// The tray icon's id: the preview's own, never the Electron app's.
pub const ID: &str = "TurboDL.RustPreview";

/// `apps/desktop/resources/icons/trayTemplate@2x.png`: a template image for the menu bar, at the
/// size a Retina menu bar draws (`tray.ts` takes `trayTemplate.png` and Electron picks the `@2x`).
#[cfg(target_os = "macos")]
pub const ICON_PNG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../apps/desktop/resources/icons/trayTemplate@2x.png"
));
/// `apps/desktop/resources/icons/tray.png`.
#[cfg(not(target_os = "macos"))]
pub const ICON_PNG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../apps/desktop/resources/icons/tray.png"
));

/// A line of the tray's menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuEntry {
    Item {
        id: &'static str,
        label: &'static str,
        command: WindowCommand,
    },
    Separator,
}

/// The tray's menu, top to bottom (`tray.ts`).
pub const MENU: [MenuEntry; 4] = [
    MenuEntry::Item {
        id: "show",
        label: "Show TurboDL",
        command: WindowCommand::Show,
    },
    MenuEntry::Item {
        id: "pause-all",
        label: "Pause all",
        command: WindowCommand::PauseAll,
    },
    MenuEntry::Separator,
    MenuEntry::Item {
        id: "quit",
        label: "Quit",
        command: WindowCommand::Quit,
    },
];

/// The command of the menu item with this id.
pub fn menu_command(id: &str) -> Option<WindowCommand> {
    MENU.iter().find_map(|entry| match entry {
        MenuEntry::Item {
            id: item, command, ..
        } if *item == id => Some(*command),
        _ => None,
    })
}

/// What a click on the icon does: a left click (on its release, as Electron's `click`) shows the
/// window, except on macOS.
pub fn click_command(button: MouseButton, state: MouseButtonState) -> Option<WindowCommand> {
    let shows =
        !cfg!(target_os = "macos") && button == MouseButton::Left && state == MouseButtonState::Up;
    shows.then_some(WindowCommand::Show)
}

/// The icon in the tray; it goes away when this is dropped.
pub struct Tray {
    _icon: TrayIcon,
}

impl Tray {
    /// Puts the icon in the tray; its menu and clicks send their commands through `remote`. Call
    /// it on the main thread once the event loop runs (in eframe's app creation).
    pub fn create(remote: WindowRemote) -> Result<Tray, String> {
        #[cfg(target_os = "linux")]
        if !linux::host_registered() {
            return Err("no tray host on the session bus".into());
        }
        let menu = Menu::new();
        for entry in &MENU {
            let added = match entry {
                MenuEntry::Item { id, label, .. } => {
                    menu.append(&MenuItem::with_id(*id, *label, true, None))
                }
                MenuEntry::Separator => menu.append(&PredefinedMenuItem::separator()),
            };
            added.map_err(|err| format!("Cannot build the tray menu: {err}"))?;
        }
        let image = eframe::icon_data::from_png_bytes(ICON_PNG)
            .map_err(|err| format!("Cannot read the tray icon: {err}"))?;
        let icon = Icon::from_rgba(image.rgba, image.width, image.height)
            .map_err(|err| format!("Cannot read the tray icon: {err}"))?;
        MenuEvent::set_event_handler(Some(Arc::new({
            let remote = remote.clone();
            move |event: MenuEvent| {
                if let Some(command) = menu_command(&event.id.0) {
                    remote.send(command);
                }
            }
        })));
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button,
                button_state,
                ..
            } = event
                && let Some(command) = click_command(button, button_state)
            {
                remote.send(command);
            }
        }));
        let builder = TrayIconBuilder::new().with_id(ID).with_tooltip(TOOLTIP);
        // a template image on macOS: the menu bar recolours it, light or dark (`tray.ts`)
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(icon);
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_icon(icon);
        let icon = builder
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(cfg!(target_os = "macos"))
            .build()
            .map_err(|err| format!("Cannot add the tray icon: {err}"))?;
        Ok(Tray { _icon: icon })
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::mpsc;
    use std::time::Duration;

    /// How long the first frame may wait for the session bus's answer.
    const PROBE_WAIT: Duration = Duration::from_secs(1);

    /// Whether a tray host (a panel that shows StatusNotifierItems) is on the session bus. Asked
    /// on a thread of its own: a bus or watcher that never answers counts as no host after
    /// `PROBE_WAIT` (the thread is left to finish on its own).
    pub fn host_registered() -> bool {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("tray-host-probe".into())
            .spawn(move || {
                let _ = tx.send(ask_bus());
            });
        spawned.is_ok() && rx.recv_timeout(PROBE_WAIT).unwrap_or(false)
    }

    fn ask_bus() -> bool {
        let Ok(bus) = zbus::blocking::Connection::session() else {
            return false;
        };
        let Ok(watcher) = zbus::blocking::Proxy::new(
            &bus,
            "org.kde.StatusNotifierWatcher",
            "/StatusNotifierWatcher",
            "org.kde.StatusNotifierWatcher",
        ) else {
            return false;
        };
        watcher
            .get_property::<bool>("IsStatusNotifierHostRegistered")
            .unwrap_or(false)
    }
}
