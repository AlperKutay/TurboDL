//! `turbodl-app`: starts `AppCore` on a tokio runtime (worker threads), then runs the window on the
//! main thread. `--hidden` starts with the window hidden; `--headless` runs without a window until
//! Ctrl-C (the integration tests use it).

// a window app: no console window next to it on Windows (debug builds keep theirs for the logs)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::sync::Arc;

use eframe::egui;
use turbodl_app::autostart::{Autostart, LaunchAtLogin};
use turbodl_app::core::{AppCore, AppPaths, StartOptions};
use turbodl_app::ui;

struct Args {
    port: Option<u16>,
    hidden: bool,
    headless: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        port: None,
        hidden: false,
        headless: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--port" => {
                let value = it.next().ok_or("--port needs a number")?;
                args.port = Some(value.parse().map_err(|_| format!("bad port: {value}"))?);
            }
            "--hidden" => args.hidden = true,
            "--headless" => args.headless = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("Cannot start the runtime: {err}");
            std::process::exit(1);
        }
    };
    let options = StartOptions {
        port: args.port,
        launch_at_login: system_launch_at_login(),
        ..StartOptions::default()
    };
    let core = match runtime.block_on(AppCore::start(AppPaths::from_env(), options)) {
        Ok(core) => core,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    };
    let bridge = core.snapshot().bridge;
    if bridge.ok {
        println!("listening on 127.0.0.1:{}", bridge.port);
    } else {
        eprintln!("Bridge failed: {}", bridge.error.unwrap_or_default());
    }

    if args.headless {
        runtime.block_on(async {
            if let Err(err) = tokio::signal::ctrl_c().await {
                eprintln!("Cannot listen for Ctrl-C: {err}");
                std::future::pending::<()>().await;
            }
        });
    } else if let Err(err) = run_window(core.clone(), args.hidden) {
        eprintln!("Cannot open the window: {err}");
    }

    if let Err(err) = runtime.block_on(core.shutdown()) {
        eprintln!("State file problem: {err}");
    }
}

/// Launch at login under the preview's name; none for test runs (`TURBODL_USER_DATA`), which must
/// not change the system's login items (as TS `index.ts`).
fn system_launch_at_login() -> Option<Arc<dyn LaunchAtLogin>> {
    if std::env::var_os("TURBODL_USER_DATA").is_some_and(|dir| !dir.is_empty()) {
        return None;
    }
    match Autostart::system() {
        Ok(autostart) => Some(Arc::new(autostart)),
        Err(err) => {
            eprintln!("Could not set up launch at login: {err}");
            None
        }
    }
}

/// Runs the main window on this thread until it closes.
fn run_window(core: Arc<AppCore>, hidden: bool) -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(ui::TITLE)
        .with_inner_size(ui::SIZE)
        .with_min_inner_size(ui::MIN_SIZE)
        .with_visible(!hidden);
    match eframe::icon_data::from_png_bytes(ui::ICON_PNG) {
        Ok(icon) => viewport = viewport.with_icon(Arc::new(icon)),
        Err(err) => eprintln!("Cannot read the window icon: {err}"),
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        ui::TITLE,
        options,
        Box::new(move |cc| {
            Ok(Box::new(ui::MainWindow::new(
                cc,
                core,
                hidden,
                ui::system_clipboard(),
            )))
        }),
    )
}
