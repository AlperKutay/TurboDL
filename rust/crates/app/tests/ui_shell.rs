//! The window shell's testable parts: the theme's colours against `styles.css`, the icons against
//! `Icon.tsx`, and how the window's state follows `AppCore`'s events.

use std::collections::BTreeMap;
use std::path::Path;

use eframe::egui::{self, Color32, load::SizeHint};
use turbodl_app::core::{BridgeStatus, CoreEvent, Snapshot};
use turbodl_app::instagram::view::{InstagramState, OpenRequest};
use turbodl_app::ui::icons::{self, IconName};
use turbodl_app::ui::model::category_icon;
use turbodl_app::ui::state::UiState;
use turbodl_app::ui::status_bar;
use turbodl_app::ui::theme::{self, Palette};
use turbodl_app::ui::{sidebar, toolbar};
use turbodl_core::manager::DownloadView;
use turbodl_core::model::{
    AfterAllAction, Category, CountdownState, DownloadKind, DownloadRecord, DownloadStatus,
};
use turbodl_core::settings::Settings;
use turbodl_core::telegram::types::{TelegramState, TelegramStatus};

fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

#[test]
fn light_palette_is_the_css_root_block() {
    let p = theme::palette(false);
    let want = Palette {
        bg: rgb(0xf6f7fb),
        panel: rgb(0xffffff),
        panel_2: rgb(0xf0f2f7),
        border: rgb(0xe2e5ee),
        text: rgb(0x1c2030),
        muted: rgb(0x6b7286),
        accent: rgb(0x3b6cf6),
        accent_2: rgb(0x7c3aed),
        accent_soft: rgb(0xe7edff),
        ok: rgb(0x16a34a),
        warn: rgb(0xd97706),
        danger: rgb(0xdc2626),
        row_hover: rgb(0xf3f5fb),
        row_selected: rgb(0xe3eaff),
        shadow: Color32::from_rgba_unmultiplied(20, 24, 40, 46),
    };
    assert_eq!(*p, want);
}

#[test]
fn dark_palette_is_the_css_dark_block_over_the_light_one() {
    let p = theme::palette(true);
    let want = Palette {
        bg: rgb(0x14161d),
        panel: rgb(0x1b1e27),
        panel_2: rgb(0x222633),
        border: rgb(0x2c3140),
        text: rgb(0xe6e8ef),
        muted: rgb(0x9aa1b5),
        accent: rgb(0x6b8cff),
        accent_soft: rgb(0x263257),
        row_hover: rgb(0x222634),
        row_selected: rgb(0x283456),
        shadow: Color32::from_rgba_unmultiplied(0, 0, 0, 128),
        // not redefined in the dark block: the light values apply
        accent_2: rgb(0x7c3aed),
        ok: rgb(0x16a34a),
        warn: rgb(0xd97706),
        danger: rgb(0xdc2626),
    };
    assert_eq!(*p, want);
}

#[test]
fn visuals_use_the_palette() {
    for dark in [false, true] {
        let p = theme::palette(dark);
        let v = theme::visuals(dark);
        assert_eq!(v.dark_mode, dark);
        assert_eq!(v.panel_fill, p.bg, "body background");
        assert_eq!(v.window_fill, p.panel, "modals");
        assert_eq!(v.window_stroke.color, p.border);
        assert_eq!(v.extreme_bg_color, p.panel, "inputs");
        assert_eq!(v.text_edit_bg_color, Some(p.panel));
        assert_eq!(v.faint_bg_color, p.row_hover);
        assert_eq!(v.selection.bg_fill, p.row_selected);
        assert_eq!(v.hyperlink_color, p.accent);
        assert_eq!(v.warn_fg_color, p.warn);
        assert_eq!(v.error_fg_color, p.danger);
        assert_eq!(v.weak_text_color, Some(p.muted));
        assert_eq!(v.widgets.noninteractive.fg_stroke.color, p.text);
        assert_eq!(v.widgets.noninteractive.bg_stroke.color, p.border);
        assert_eq!(v.widgets.inactive.fg_stroke.color, p.text);
        assert_eq!(v.widgets.inactive.weak_bg_fill, p.panel, ".btn");
        assert_eq!(v.widgets.inactive.bg_stroke.color, p.border);
        assert_eq!(v.widgets.hovered.weak_bg_fill, p.panel_2, ".btn:hover");
        assert_eq!(v.widgets.active.weak_bg_fill, p.panel_2);
        assert_eq!(v.window_shadow.color, p.shadow);
    }
}

#[test]
fn the_theme_follows_the_system_and_is_light_when_it_says_nothing() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    assert_eq!(
        ctx.options(|o| o.theme_preference),
        egui::ThemePreference::System
    );
    // no system theme reported (as in a test): light, like the CSS outside the media query
    assert_eq!(ctx.theme(), egui::Theme::Light);
    assert_eq!(
        ctx.style_of(egui::Theme::Dark).visuals,
        theme::visuals(true)
    );
    assert_eq!(
        ctx.style_of(egui::Theme::Light).visuals,
        theme::visuals(false)
    );
}

/// `PATHS` of `Icon.tsx`, read from the renderer's source.
fn tsx_paths() -> Vec<(String, String)> {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../apps/desktop/src/renderer/src/components/Icon.tsx");
    let source = std::fs::read_to_string(&file).expect("Icon.tsx");
    let block = source
        .split_once("const PATHS = {")
        .and_then(|(_, rest)| rest.split_once("} as const"))
        .expect("PATHS block")
        .0;
    block
        .lines()
        .filter_map(|line| {
            let (name, path) = line.trim().split_once(": \"")?;
            Some((name.to_string(), path.trim_end_matches("\",").to_string()))
        })
        .collect()
}

#[test]
fn icon_paths_are_those_of_icon_tsx() {
    let tsx = tsx_paths();
    assert_eq!(tsx.len(), IconName::ALL.len());
    for (name, path) in tsx {
        let icon = IconName::from_name(&name).unwrap_or_else(|| panic!("no icon {name}"));
        assert_eq!(icon.name(), name);
        assert_eq!(icon.path(), path, "{name}");
    }
}

#[test]
fn every_category_has_an_icon() {
    for category in Category::ALL {
        assert!(IconName::from_name(category_icon(category)).is_some());
    }
}

/// The icons the toolbar and the sidebar draw.
fn shell_icons() -> Vec<IconName> {
    let mut icons: Vec<IconName> = toolbar::buttons().map(|b| b.icon).collect();
    icons.extend(sidebar::lines().iter().filter_map(|line| match line {
        sidebar::Line::Item { icon, .. } | sidebar::Line::Section { icon, .. } => Some(*icon),
        sidebar::Line::Title(_) => None,
    }));
    icons
}

#[test]
fn shell_icons_load_as_images() {
    let ctx = egui::Context::default();
    icons::install(&ctx);
    for icon in shell_icons() {
        let hint = SizeHint::Size {
            width: 36,
            height: 36,
            maintain_aspect_ratio: true,
        };
        let image = match ctx.try_load_image(icon.uri(), hint) {
            Ok(egui::load::ImagePoll::Ready { image }) => image,
            Ok(_) => panic!("{} is still loading", icon.name()),
            Err(err) => panic!("{}: {err}", icon.name()),
        };
        assert_eq!(image.resolution(), [36, 36], "{}", icon.name());
        assert!(
            image.pixels().iter().any(|px| px.a() > 0),
            "{} is empty",
            icon.name()
        );
    }
    for uri in [icons::BRAND_LIGHT_URI, icons::BRAND_DARK_URI] {
        let hint = SizeHint::Size {
            width: 28,
            height: 28,
            maintain_aspect_ratio: true,
        };
        assert!(matches!(
            ctx.try_load_image(uri, hint),
            Ok(egui::load::ImagePoll::Ready { .. })
        ));
    }
}

#[test]
fn the_toolbar_is_that_of_toolbar_tsx() {
    let labels: Vec<&str> = toolbar::buttons().map(|b| b.label).collect();
    assert_eq!(
        labels,
        [
            "Add URL",
            "Resume",
            "Pause",
            "Delete",
            "Start all",
            "Stop all",
            "Scheduler",
            "Settings"
        ]
    );
    let right: Vec<&str> = toolbar::RIGHT.iter().map(|b| b.label).collect();
    assert_eq!(right, ["Scheduler", "Settings"], "after `.tool-spacer`");
    let scheduler = toolbar::buttons()
        .find(|b| b.action == toolbar::ToolbarAction::Scheduler)
        .unwrap();
    assert_eq!(scheduler.icon, IconName::Clock);
    let toggles: Vec<&str> = toolbar::buttons()
        .filter(|b| b.toggle)
        .map(|b| b.label)
        .collect();
    assert_eq!(toggles, ["Scheduler"], "`active={{schedulerOn}}`");
    let for_selection: Vec<&str> = toolbar::buttons()
        .filter(|b| b.needs_selection)
        .map(|b| b.label)
        .collect();
    assert_eq!(for_selection, ["Resume", "Pause", "Delete"]);
    let primary: Vec<&str> = toolbar::buttons()
        .filter(|b| b.primary)
        .map(|b| b.label)
        .collect();
    assert_eq!(primary, ["Add URL"]);
}

#[test]
fn the_sidebar_is_that_of_sidebar_tsx() {
    let text: Vec<&str> = sidebar::lines()
        .iter()
        .map(|line| match line {
            sidebar::Line::Title(text) => *text,
            sidebar::Line::Item { label, .. } | sidebar::Line::Section { label, .. } => *label,
        })
        .collect();
    assert_eq!(
        text,
        [
            "All downloads",
            "Categories",
            "Video",
            "Music",
            "Programs",
            "Archives",
            "Documents",
            "Images",
            "Other",
            "Status",
            "Active",
            "Completed",
            "Queue",
            "Instagram",
            "Saved",
            "Profiles"
        ]
    );
    let icons = shell_icons();
    assert!(icons.contains(&IconName::Bookmark));
    assert!(icons.contains(&IconName::User));
}

fn view(id: &str, status: DownloadStatus) -> DownloadView {
    DownloadView {
        record: DownloadRecord {
            id: id.into(),
            kind: DownloadKind::Http,
            url: format!("https://x/{id}"),
            page_url: None,
            filename: format!("{id}.zip"),
            dir: "/dl".into(),
            category: Category::Archives,
            size: Some(100),
            received: 0,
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
            created_at: 1,
            completed_at: None,
            extra: Default::default(),
        },
        speed: 0.0,
        eta: None,
        connections: 0,
        note: None,
    }
}

fn snapshot(downloads: Vec<DownloadView>, pending: Vec<&str>) -> Snapshot {
    Snapshot {
        downloads,
        settings: Settings::defaults(Path::new("/dl")),
        bridge: BridgeStatus {
            ok: true,
            port: 47123,
            error: None,
        },
        version: "0.1.0".into(),
        pending: pending.into_iter().map(String::from).collect(),
        countdown: None,
        instagram: Default::default(),
        open_request: None,
        instagram_backup: None,
        screen_backup: None,
        profile_list: None,
        telegram: TelegramStatus {
            state: TelegramState::Off,
            token_set: false,
            bot: None,
            chat_id: None,
            enabled: false,
            pairing: None,
            paired_at: None,
            error: None,
        },
    }
}

fn ids(state: &UiState) -> Vec<&str> {
    state
        .downloads()
        .iter()
        .map(|d| d.record.id.as_str())
        .collect()
}

#[test]
fn download_updates_replace_known_rows_and_add_new_ones() {
    let mut state = UiState::new(snapshot(
        vec![
            view("a", DownloadStatus::Queued),
            view("b", DownloadStatus::Queued),
        ],
        vec![],
    ));
    state.apply(CoreEvent::Downloads(vec![
        view("b", DownloadStatus::Downloading),
        view("c", DownloadStatus::Queued),
    ]));
    assert_eq!(ids(&state), ["a", "b", "c"]);
    assert_eq!(
        state.downloads()[1].record.status,
        DownloadStatus::Downloading
    );

    state.apply(CoreEvent::Completed(Box::new(view(
        "b",
        DownloadStatus::Completed,
    ))));
    assert_eq!(
        state.downloads()[1].record.status,
        DownloadStatus::Completed
    );

    state.apply(CoreEvent::Removed(vec!["a".into(), "x".into()]));
    assert_eq!(ids(&state), ["b", "c"]);
}

#[test]
fn bridge_and_settings_events_replace_them() {
    let mut state = UiState::new(snapshot(vec![], vec![]));
    let closed = BridgeStatus {
        ok: false,
        port: 47123,
        error: Some(
            "Port 47123 is used by another program. Choose another port in Settings.".into(),
        ),
    };
    state.apply(CoreEvent::Bridge(closed.clone()));
    assert_eq!(state.bridge, closed);
    let mut settings = state.settings.clone();
    settings.max_concurrent = 7;
    state.apply(CoreEvent::Settings(settings.clone()));
    assert_eq!(state.settings, settings);
}

#[test]
fn countdown_events_replace_it() {
    let mut state = UiState::new(snapshot(vec![], vec![]));
    assert_eq!(state.countdown, None);
    let running = CountdownState {
        action: AfterAllAction::Sleep,
        seconds_left: 9,
    };
    state.apply(CoreEvent::Countdown(Some(running)));
    assert_eq!(state.countdown, Some(running));
    state.apply(CoreEvent::Countdown(None));
    assert_eq!(state.countdown, None);
    let mut fresh = snapshot(vec![], vec![]);
    fresh.countdown = Some(running);
    state.apply(CoreEvent::Resync(Box::new(fresh)));
    assert_eq!(state.countdown, Some(running));
}

#[test]
fn instagram_session_events_replace_it() {
    let mut state = UiState::new(snapshot(vec![], vec![]));
    assert_eq!(state.instagram, InstagramState::default());
    let kept = InstagramState {
        signed_in: true,
        memory_only: true,
        session_note: Some("TurboDL couldn't keep your Instagram sign-in.".into()),
    };
    state.apply(CoreEvent::Instagram(kept.clone()));
    assert_eq!(state.instagram, kept);
    let mut fresh = snapshot(vec![], vec![]);
    fresh.instagram.signed_in = false;
    state.apply(CoreEvent::Resync(Box::new(fresh)));
    assert_eq!(state.instagram, InstagramState::default());
}

/// TS `useAppState`: the backup panel, the screen's backup and the profile list follow their
/// events; a notice changes nothing the window holds.
#[test]
fn instagram_backup_screen_backup_and_list_events_replace_them() {
    use turbodl_core::instagram::backup::{BackupKind, BackupState, BackupView};
    use turbodl_core::instagram::options::DEFAULT_SAVE_OPTIONS;
    use turbodl_core::instagram::profile_list::{ListState, ListWait, ProfileListView};
    use turbodl_core::jobs::screen_job::{ScreenBackupState, ScreenBackupView};
    let mut state = UiState::new(snapshot(vec![], vec![]));
    assert_eq!(
        (
            &state.instagram_backup,
            &state.screen_backup,
            &state.profile_list
        ),
        (&None, &None, &None)
    );
    let backup = BackupView {
        target_id: "102".into(),
        kind: BackupKind::Collection,
        name: "Trips".into(),
        state: BackupState::Running,
        error: None,
        done: 1,
        failed: 0,
        left: Some(2),
        saved: 1,
        cover: None,
        progress: 0.5,
        sign_in_only: None,
        warning: None,
        reading: None,
    };
    state.apply(CoreEvent::InstagramBackup(Box::new(backup.clone())));
    assert_eq!(state.instagram_backup, Some(backup));
    let screen = ScreenBackupView {
        username: "sample.user".into(),
        state: ScreenBackupState::Running,
        warnings: Vec::new(),
        error: None,
        ran: true,
    };
    state.apply(CoreEvent::ScreenBackup(Some(Box::new(screen.clone()))));
    assert_eq!(state.screen_backup, Some(screen));
    let list = ProfileListView {
        name: "friends.txt".into(),
        rows: Vec::new(),
        index: 0,
        state: ListState::Stopped,
        next_at: None,
        message: None,
        options: DEFAULT_SAVE_OPTIONS,
        wait: ListWait { min: 2, max: 5 },
        progress: None,
    };
    state.apply(CoreEvent::ProfileList(Some(Box::new(list.clone()))));
    assert_eq!(state.profile_list, Some(list));
    state.apply(CoreEvent::ListNotice(
        "Profile list finished: 1 backed up, 0 skipped.".into(),
    ));
    state.apply(CoreEvent::ScreenBackup(None));
    state.apply(CoreEvent::ProfileList(None));
    assert_eq!((&state.screen_backup, &state.profile_list), (&None, &None));
    assert!(state.instagram_backup.is_some());
    // a resync replaces them with the snapshot's
    state.apply(CoreEvent::Resync(Box::new(snapshot(vec![], vec![]))));
    assert_eq!(state.instagram_backup, None);
}

/// TS `openSaved` / `openProfile`'s `showMain`: a saved or profile link brings the main window
/// forward, once per link.
#[test]
fn a_link_to_an_instagram_screen_shows_the_main_window_once() {
    let mut state = UiState::new(snapshot(vec![], vec![]));
    assert!(!state.take_show_main());
    state.apply(CoreEvent::OpenSaved);
    assert!(state.take_show_main());
    assert!(!state.take_show_main());
    state.apply(CoreEvent::OpenProfile("sample.user".into()));
    assert!(state.take_show_main());
    // the session changing is no reason to show it
    state.apply(CoreEvent::Instagram(InstagramState::default()));
    assert!(!state.take_show_main());
}

/// A `Resync` replaces the events it stands for: a link's request to show the main window survives it, and a
/// screen a link asked for (still waiting in the snapshot) shows the window too.
#[test]
fn a_resync_keeps_a_links_request_to_show_the_main_window() {
    let mut state = UiState::new(snapshot(vec![], vec![]));
    state.apply(CoreEvent::OpenSaved);
    state.apply(CoreEvent::Resync(Box::new(snapshot(vec![], vec![]))));
    assert!(state.take_show_main());
    let mut asked = snapshot(vec![], vec![]);
    asked.open_request = Some(OpenRequest::Profiles {
        username: "sample.user".into(),
    });
    state.apply(CoreEvent::Resync(Box::new(asked)));
    assert!(state.take_show_main());
    assert!(!state.take_show_main());
}

/// A window that opens after the link (TS: the window a link started takes its screen when it is ready) shows
/// itself for the screen waiting in the snapshot.
#[test]
fn a_window_opened_after_a_link_shows_itself_for_its_screen() {
    let mut asked = snapshot(vec![], vec![]);
    asked.open_request = Some(OpenRequest::Saved);
    let mut state = UiState::new(asked);
    assert!(state.take_show_main());
    assert!(!state.take_show_main());
    assert!(!UiState::new(snapshot(vec![], vec![])).take_show_main());
}

/// The screen a link asked for is taken from the core (`take_open_request`) at once: on `OpenSaved` /
/// `OpenProfile`, and when a snapshot (the window's first, or a `Resync`'s) shows one still waiting.
#[test]
fn a_links_screen_is_to_be_taken_on_its_event_at_start_and_after_a_resync() {
    let mut state = UiState::new(snapshot(vec![], vec![]));
    assert!(!state.take_open_screen());
    state.apply(CoreEvent::OpenSaved);
    assert!(state.take_open_screen());
    assert!(!state.take_open_screen());
    state.apply(CoreEvent::OpenProfile("sample.user".into()));
    assert!(state.take_open_screen());
    state.apply(CoreEvent::Instagram(InstagramState::default()));
    assert!(!state.take_open_screen());
    let mut asked = snapshot(vec![], vec![]);
    asked.open_request = Some(OpenRequest::Saved);
    let mut state = UiState::new(asked.clone());
    assert!(state.take_open_screen());
    assert!(!state.take_open_screen());
    state.apply(CoreEvent::Resync(Box::new(asked)));
    assert!(state.take_open_screen());
    // a resync after the event, before it was taken, keeps it
    state.apply(CoreEvent::OpenSaved);
    state.apply(CoreEvent::Resync(Box::new(snapshot(vec![], vec![]))));
    assert!(state.take_open_screen());
}

#[test]
fn pending_windows_to_open_come_once_each() {
    let mut state = UiState::new(snapshot(vec![], vec!["p1"]));
    state.apply(CoreEvent::PendingOpened("p2".into()));
    state.apply(CoreEvent::PendingOpened("p1".into()));
    assert_eq!(state.take_pending(), ["p1", "p2"]);
    assert!(state.take_pending().is_empty());
}

#[test]
fn resync_replaces_everything() {
    let mut state = UiState::new(snapshot(vec![view("a", DownloadStatus::Queued)], vec![]));
    let mut fresh = snapshot(vec![view("z", DownloadStatus::Paused)], vec!["p9"]);
    fresh.bridge.ok = false;
    state.apply(CoreEvent::Resync(Box::new(fresh)));
    assert_eq!(ids(&state), ["z"]);
    assert!(!state.bridge.ok);
    assert_eq!(state.take_pending(), ["p9"]);
}

/// `StatusBar.tsx`: the Instagram backup's line, while it runs.
#[test]
fn the_status_bar_names_the_instagram_backup_while_it_runs() {
    use turbodl_core::instagram::backup::{BackupKind, BackupState, BackupView};
    let mut backup = BackupView {
        target_id: "collection-1".into(),
        kind: BackupKind::Collection,
        name: "Trips".into(),
        state: BackupState::Running,
        error: None,
        done: 12,
        failed: 0,
        left: None,
        saved: 3,
        cover: None,
        progress: 0.5,
        sign_in_only: None,
        warning: None,
        reading: None,
    };
    assert_eq!(
        status_bar::backup_text(Some(&backup)).as_deref(),
        Some("Backing up Trips · 12 done")
    );
    backup.state = BackupState::Stopped;
    assert_eq!(status_bar::backup_text(Some(&backup)), None);
    assert_eq!(status_bar::backup_text(None), None);
}

#[test]
fn the_banner_shows_only_while_the_bridge_is_closed() {
    let mut bridge = BridgeStatus {
        ok: true,
        port: 47123,
        error: None,
    };
    assert_eq!(status_bar::banner_text(&bridge), None);
    bridge.ok = false;
    assert_eq!(
        status_bar::banner_text(&bridge).as_deref(),
        Some("The browser extension cannot reach the app: bridge closed")
    );
    bridge.error =
        Some("Port 47123 is used by another program. Choose another port in Settings.".into());
    assert_eq!(
        status_bar::banner_text(&bridge).as_deref(),
        Some(
            "The browser extension cannot reach the app: Port 47123 is used by another program. \
             Choose another port in Settings."
        )
    );
}

#[test]
fn the_banner_background_is_danger_at_12_percent_over_bg() {
    // rgba(220, 38, 38, 0.12) over #f6f7fb
    let p = theme::palette(false);
    assert_eq!(theme::over(p.bg, p.danger, 0.12), rgb(0xf3dee1));
}
