//! `turbodl-app`: starts `AppCore` on a tokio runtime (worker threads), then runs the window and
//! the tray on the main thread. `--hidden` starts in the tray; `--headless` runs without a window
//! until Ctrl-C (the integration tests use it). Started by a browser (`chrome-extension://…`, or
//! Firefox's add-on id) it is the native messaging host instead (`native_host`): no lock, no
//! window, no data folder. Quitting (the tray's Quit, closing the window when it doesn't go to the
//! tray, or a signal that ends the process: SIGTERM, SIGHUP, a closed console, see `lifecycle`)
//! shuts the core down, which writes state.json, then exits 0, with or without a window.
//!
//! What reaches the system outside the data folder (the browsers' native host registration, the
//! `turbodl` command in `<data dir>/bin` and Settings' PATH install, launch at login, the real
//! power runner, taking over an Electron TurboDL's folder and its login item) is only for an
//! installed app: a release build, not a test run ([`installed_run`]). Debug builds keep to
//! `TurboDL-dev` (D11) and their own keyring service and notification identity; every run but the
//! installed app (debug builds and test runs) first downloads into `<Downloads>/TurboDL-dev` with
//! the clipboard unwatched (`StartOptions::isolated`).
//!
//! The scheduler's after-all sleep and shutdown run through [`SystemPowerRunner`], which only
//! this file can build: tests (and the library they link) can't reach it. Debug builds,
//! `--headless` runs and runs with `TURBODL_USER_DATA` (the test runs) get a stand-in that only
//! says what it would have done. The after-all quit quits as the tray's Quit does.
//!
//! Release builds have no console, so what stops the app is also said in a message box, except
//! in `--headless` runs. A bridge that can't bind doesn't stop the app: the window's banner says
//! why.
//!
//! `api.json` tells the API's clients to start this exe in the mode it runs in (`--hidden`, or
//! `--headless` for a headless run), never with its `--port`. A headless run also keeps its
//! process id in `<data dir>/turbodl.pid` (`instance::PID_FILE`) until it quits.

// a window app: no console window next to it on Windows (debug builds keep theirs for the logs)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use eframe::egui;
use turbodl_app::autostart::{self, Autostart, LaunchAtLogin};
use turbodl_app::cli_install;
use turbodl_app::core::{AppCore, AppPaths, StartError, StartOptions, TelegramOptions};
use turbodl_app::instance::{self, ShowServer};
use turbodl_app::lifecycle::{self, Termination, parse_args};
use turbodl_app::native_host::{
    self,
    registration::{Hkcu, RegisterOptions, register_native_host},
};
use turbodl_app::power::{Platform, PowerAction, PowerCommand, PowerRunner, power_command};
use turbodl_app::ui::{self, WindowCommand, WindowRemote, tray::Tray};
use turbodl_app::{clipboard, notify};
use turbodl_core::launch::{client_launch, system_env};

/// The command line install's real system: only this binary can build it.
mod system_cli;
/// The real Electron checks of the data folder's takeover: only this binary can build them.
mod system_migration;

/// Says why the app stops: on stderr, and in a message box when `alert` (not `--headless`).
fn report(alert: bool, message: &str) {
    eprintln!("{message}");
    if alert {
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title(ui::TITLE)
            .set_description(message)
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    }
}

fn fail(alert: bool, message: &str, code: i32) -> ! {
    report(alert, message);
    std::process::exit(code);
}

fn main() {
    let raw: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    // started by a browser: answer its one message, before any lock, window or data folder
    if native_host::is_browser_launch(&raw) {
        run_native_host();
    }
    let args = match parse_args(&raw) {
        Ok(args) => args,
        Err(err) => fail(!raw.iter().any(|a| a == "--headless"), &err, 2),
    };
    let alert = !args.headless;
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => fail(alert, &format!("Cannot start the runtime: {err}"), 1),
    };
    // SIGTERM, SIGHUP or a closed console from here on quits as the tray's Quit does (D8), once
    // the core runs: never the default kill
    let termination = {
        let _inside = runtime.enter();
        Termination::listen()
            .inspect_err(|err| eprintln!("Cannot listen for the signals that end the app: {err}"))
            .ok()
    };
    let paths = AppPaths::from_env();
    // before anything below can panic (the start's options reach the system): a box and the crash log, not silence
    install_panic_hook(paths.data_dir.clone(), alert);
    // test runs (TURBODL_USER_DATA) never get the keyring, and say so
    let plan =
        turbodl_app::instagram::platform::run_plan(test_run(), |name| std::env::var(name).ok());
    if let Some(note) = plan.memory_only_note() {
        eprintln!("{note}");
    }
    let options = StartOptions {
        port: args.port,
        launch_at_login: system_launch_at_login(),
        power: power_runner(args.headless),
        instagram: plan.platform(&paths.data_dir),
        launch: Some(client_launch(
            Platform::current(),
            &std::env::current_exe()
                .map(|exe| exe.to_string_lossy().into_owned())
                .unwrap_or_default(),
            &system_env(),
            args.headless,
        )),
        cli_install: installed_run().then(|| system_cli::deps(&paths.data_dir)),
        isolated: !installed_run(),
        migration: installed_run().then(|| {
            Arc::new(system_migration::SystemElectron)
                as Arc<dyn turbodl_app::migrate::ElectronSystem>
        }),
        telegram: telegram_options(test_run(), std::env::var(TELEGRAM_TEST_API_ENV).ok()),
        ..StartOptions::default()
    };
    let data_dir = paths.data_dir.clone();
    // no Instagram browser starts until the start sweep has run: the gate closes before anything could start one
    // (the sweep itself runs once this is the only copy, below). Nothing awaited inside `AppCore::start` may reach a
    // browser launch (`instagram_browser::launch`): it would wait for a gate that opens only after start returns.
    let sweep = turbodl_app::instagram_browser::sweep_at_start(
        turbodl_app::instagram_browser::profiles_root(&data_dir),
    );
    let core = match runtime.block_on(AppCore::start(paths, options)) {
        Ok(core) => core,
        Err(StartError::AlreadyRunning) if alert => {
            // TS `second-instance`: a background launch (at login) leaves the running copy as it
            // is; any other brings its window forward
            if args.hidden || instance::ask_to_show(&data_dir) {
                std::process::exit(0);
            }
            fail(true, &StartError::AlreadyRunning.to_string(), 1)
        }
        Err(err) => fail(alert, &err.to_string(), 1),
    };
    if let Some(mut termination) = termination {
        let core = Arc::downgrade(&core);
        runtime.spawn(async move {
            termination.recv().await;
            if let Some(core) = core.upgrade() {
                core.request_quit();
            }
        });
    }
    // only the copy holding the data folder gets here; there before the "listening" line. A headless run's replaces
    // one a killed copy left; any other run clears it, so the file only ever names a headless copy
    if !args.headless {
        instance::remove_pid_file(&data_dir);
    } else if let Err(err) = instance::write_pid_file(&data_dir) {
        eprintln!("Could not write {}: {err}", instance::PID_FILE);
    }
    // the only copy runs now: whatever an earlier, killed one left of its Instagram browsers goes (off the UI
    // thread; it may list processes)
    runtime.spawn_blocking(sweep);
    // TS `writeCliLauncher` on every installed start: the command next to this exe, copied where the PATH points
    if installed_run() {
        write_cli_command(&data_dir);
    }
    // let the extension start TurboDL; debug builds and test runs (TURBODL_USER_DATA) must not
    // touch the real browser registration (TS: packaged, without TURBODL_USER_DATA). Over an
    // Electron install these are the files and keys it registered, now naming this exe; its
    // launchers went in `AppCore::start` (the migration), so both steps must run on that start
    // (`tests/migrate.rs`)
    if installed_run() {
        register_with_browsers(&data_dir);
    }
    let bridge = core.snapshot().bridge;
    if bridge.ok {
        println!("listening on 127.0.0.1:{}", bridge.port);
    } else {
        eprintln!("Bridge failed: {}", bridge.error.unwrap_or_default());
    }

    let mut window_error = None;
    if args.headless {
        // only the copy holding the data folder gets here
        let quit_request = core.quit_request();
        runtime.block_on(async {
            let ctrl_c = async {
                if let Err(err) = tokio::signal::ctrl_c().await {
                    eprintln!("Cannot listen for Ctrl-C: {err}");
                    std::future::pending::<()>().await;
                }
            };
            // or a quit request: the scheduler's after-all quit, or a signal that ends the process
            tokio::select! {
                () = ctrl_c => {}
                () = quit_request => {}
            }
        });
        instance::remove_pid_file(&data_dir);
    } else {
        let remote: Arc<OnceLock<WindowRemote>> = Arc::default();
        let server = ShowServer::start(&data_dir, {
            let remote = remote.clone();
            // not "shown" before the window exists or once it is gone: the second launch then
            // says TurboDL is already running
            move || {
                remote
                    .get()
                    .is_some_and(|remote| remote.send(WindowCommand::Show))
            }
        });
        let server = server
            .inspect_err(|err| eprintln!("A second launch cannot show this window: {err}"))
            .ok();
        // headless runs (the integration tests) never read the clipboard or show toasts, and test
        // runs show none either (TS `notificationIdentity`)
        let background = runtime.enter();
        let mut watchers = vec![clipboard::follow_setting(
            core.clone(),
            Arc::new(clipboard::SystemClipboard),
            clipboard::POLL_INTERVAL,
        )];
        let identity = notify::notification_identity(cfg!(debug_assertions), test_run());
        if identity.enabled {
            watchers.push(notify::follow_completions(
                core.clone(),
                Arc::new(notify::SystemNotifier::new(identity.app_user_model_id)),
            ));
        }
        drop(background);
        let result = run_window(core.clone(), args.hidden, remote);
        for watcher in watchers {
            watcher.abort();
        }
        if let Err(err) = result {
            window_error = Some(format!("Cannot open the window: {err}"));
        }
        if let Some(server) = server {
            server.remove_file();
        }
    }

    let flushed = runtime.block_on(core.shutdown());
    drop(core);
    // a blocking task stuck on the disk must not keep the process
    runtime.shutdown_timeout(Duration::from_secs(1));
    let mut code = 0;
    if let Some(message) = window_error {
        report(alert, &message);
        code = 1;
    }
    if let Err(err) = flushed {
        report(alert, &format!("State file problem: {err}"));
        code = 1;
    }
    std::process::exit(code);
}

/// A panic (a UI bug, say) must not end a console-less release build silently: log it to
/// `<data dir>/crash.log`, say so in the error message box (not in `--headless`), and let the
/// process exit non-zero. `main` installs it only once the data folder is known.
fn install_panic_hook(data_dir: std::path::PathBuf, alert: bool) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        let location = info
            .location()
            .map_or_else(|| "unknown location".to_string(), |l| l.to_string());
        let message = turbodl_app::crash::message_of(info);
        let logged = turbodl_app::crash::append(&data_dir, &location, &message).is_ok();
        // a worker thread's panic is the runtime's to handle; the main thread (the UI) is not
        let on_main = std::thread::current().name() == Some("main");
        if alert && on_main {
            let note = if logged {
                format!(
                    "Details are in {}.",
                    data_dir.join(turbodl_app::crash::FILE_NAME).display()
                )
            } else {
                String::new()
            };
            report(
                true,
                &format!(
                    "TurboDL hit an unexpected error and must close.

{message}
{note}"
                ),
            );
        }
        if on_main {
            std::process::exit(101);
        }
    }));
}

/// TS `native-host/host.cjs` as a mode of this exe: answers the browser's one message on
/// stdin/stdout (only the answer's frame goes to stdout) and exits 0.
fn run_native_host() -> ! {
    #[cfg(windows)]
    native_host::keep_std_handles();
    let launcher = native_host::Launcher::system();
    if let Err(err) = native_host::serve(
        std::io::stdin(),
        std::io::stdout(),
        native_host::IDLE,
        &launcher,
    ) {
        eprintln!("Cannot answer the browser: {err}");
    }
    std::process::exit(0);
}

/// TS `registerNativeHost` at start-up: the manifests under the data folder, pointing at this exe
/// (an AppImage's file), registered with the installed browsers. Only behind
/// [`installed_run`]; a failure goes to `crash.log` too (Electron's launchers are gone by now).
fn register_with_browsers(data_dir: &std::path::Path) {
    let (Some(home), Ok(exe)) = (dirs::home_dir(), std::env::current_exe()) else {
        turbodl_app::crash::report(
            data_dir,
            "Could not register the browser launcher: no home folder or exe path",
        );
        return;
    };
    let var = |name| std::env::var(name).ok();
    let host = autostart::app_file(&exe, var("APPIMAGE").as_deref(), var("APPDIR").as_deref());
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME");
    let options = RegisterOptions {
        platform: Platform::current(),
        user_data_dir: data_dir,
        home_dir: &home,
        host: &host,
        xdg_config_home: xdg_config_home.as_deref(),
        registry_base: "Software",
        registry: &Hkcu,
        only: None,
    };
    if let Err(err) = register_native_host(&options) {
        turbodl_app::crash::report(
            data_dir,
            &format!("Could not register the browser launcher: {err}"),
        );
    }
}

/// Copies `turbodl` from next to this exe into `<data dir>/bin`. Only behind [`installed_run`]; a failure
/// goes to `crash.log` too.
fn write_cli_command(data_dir: &std::path::Path) {
    let source = std::env::current_exe().map(|exe| exe.with_file_name(cli_install::COMMAND_FILE));
    match source.and_then(|source| cli_install::write_cli_command(&source, data_dir)) {
        Ok(_) => {}
        Err(err) => turbodl_app::crash::report(
            data_dir,
            &format!("Could not write the turbodl command: {err}"),
        ),
    }
}

/// A local stand-in for Telegram's Bot API, for the black-box tests (TS `TURBODL_TELEGRAM_API`).
const TELEGRAM_TEST_API_ENV: &str = "TURBODL_TELEGRAM_API";

/// How the bot reaches Telegram: Telegram's own address and the keyring, except in test runs (`TURBODL_USER_DATA`),
/// which keep the token in a plain file and reach only the stand-in they name (TS `index.ts`: the stand-in is
/// honoured only with an isolated profile, never where the real token goes); with none named, nothing (the default).
fn telegram_options(test_run: bool, test_api: Option<String>) -> Option<TelegramOptions> {
    if !test_run {
        return Some(TelegramOptions {
            crypt: Arc::new(turbodl_app::session_crypt::KeyringCrypt::telegram()),
            api_base: turbodl_core::telegram::bot_api::TELEGRAM_API.to_string(),
        });
    }
    test_api
        .filter(|base| !base.is_empty())
        .map(|api_base| TelegramOptions {
            api_base,
            ..TelegramOptions::default()
        })
}

/// A run with a data folder of its own (`TURBODL_USER_DATA` naming another folder than this build's default): tests
/// and side-by-side runs. The variable naming the default folder itself (an API client started the app with it) is
/// the normal app. The default is found as the folder itself is ([`turbodl_core::user_data::default_data_root`]).
fn test_run() -> bool {
    turbodl_core::user_data::other_user_data(
        std::env::var_os(turbodl_core::user_data::USER_DATA_ENV),
        turbodl_core::user_data::default_data_root(),
    )
}

/// The installed app: a release build that is not a test run ([`lifecycle::installed_run`]).
fn installed_run() -> bool {
    lifecycle::installed_run(cfg!(debug_assertions), test_run())
}

/// Launch at login under TurboDL's name, for an installed app only: test runs
/// (`TURBODL_USER_DATA`) must not change the system's login items (as TS `index.ts`), and a debug
/// build's exe is no login item.
fn system_launch_at_login() -> Option<Arc<dyn LaunchAtLogin>> {
    if !installed_run() {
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

/// Puts the machine to sleep or shuts it down with the platform's command (`power_command`),
/// detached and without a window.
struct SystemPowerRunner(());

impl PowerRunner for SystemPowerRunner {
    fn run(&self, action: PowerAction) {
        let PowerCommand { program, args } = power_command(action, Platform::current());
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            command.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
        }
        // a command that can't start is ignored, like the TS runner
        let _ = command.spawn();
    }
}

/// Says what it would have done instead of doing it (debug builds and test runs).
struct DryPowerRunner;

impl PowerRunner for DryPowerRunner {
    fn run(&self, action: PowerAction) {
        eprintln!("Scheduler: not running {action:?} in a debug build or a test run");
    }
}

/// The real power runner for the installed app only: never in a debug build, a `--headless`
/// run or a run with its own data folder (`TURBODL_USER_DATA`: tests and dev runs).
fn power_runner(headless: bool) -> Arc<dyn PowerRunner> {
    if headless || !installed_run() {
        Arc::new(DryPowerRunner)
    } else {
        Arc::new(SystemPowerRunner(()))
    }
}

/// Runs the main window and the tray on this thread until the window closes for good. `remote`
/// gets the window's command sender once it exists.
fn run_window(
    core: Arc<AppCore>,
    hidden: bool,
    remote: Arc<OnceLock<WindowRemote>>,
) -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(ui::TITLE)
        .with_inner_size(ui::SIZE)
        .with_min_inner_size(ui::MIN_SIZE)
        // the `.desktop` file's name (Wayland's app id, X11's WM_CLASS): the dock's icon and pins
        .with_app_id("turbodl-app")
        .with_visible(!hidden);
    match eframe::icon_data::from_png_bytes(ui::ICON_PNG) {
        Ok(icon) => viewport = viewport.with_icon(Arc::new(icon)),
        Err(err) => eprintln!("Cannot read the window icon: {err}"),
    }
    let options = eframe::NativeOptions {
        viewport,
        // `main` shuts the core down after the window: never `exit` inside eframe
        run_and_return: true,
        ..Default::default()
    };
    eframe::run_native(
        ui::TITLE,
        options,
        Box::new(move |cc| {
            let mut window = ui::MainWindow::new(
                cc,
                core,
                hidden,
                ui::system_clipboard(),
                ui::fonts::system(),
            );
            // the event loop runs by now, as the tray needs on Windows and macOS
            match Tray::create(window.remote()) {
                Ok(tray) => window.set_tray(Box::new(tray)),
                Err(err) => eprintln!("No tray icon: {err}"),
            }
            let _ = remote.set(window.remote());
            Ok(Box::new(window))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::telegram_options;

    #[test]
    fn only_a_real_run_reaches_telegram_and_a_test_run_only_its_stand_in() {
        let real = telegram_options(false, Some("http://127.0.0.1:5/".into())).unwrap();
        assert!(
            real.api_base.starts_with("https://api."),
            "{}",
            real.api_base
        );
        assert!(telegram_options(true, None).is_none());
        assert!(telegram_options(true, Some(String::new())).is_none());
        let stand_in = telegram_options(true, Some("http://127.0.0.1:5".into())).unwrap();
        assert_eq!(stand_in.api_base, "http://127.0.0.1:5");
        // a test run keeps the token in a plain file: never the keyring
        assert!(!stand_in.crypt.available());
    }
}
