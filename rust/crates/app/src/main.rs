//! `turbodl-app`: the headless app. Wires settings, state, the download manager and the
//! extension bridge together.

mod controller;
mod paths;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use turbodl_core::bridge::BridgeServer;
use turbodl_core::engine::http::HttpClient;
use turbodl_core::engine::task::{HttpDownloadTask, HttpTaskOptions, TaskHandle};
use turbodl_core::manager::{DownloadManager, ManagerOptions};
use turbodl_core::model::StateFile;
use turbodl_core::settings::{Settings, normalize_settings};
use turbodl_core::store::JsonStore;

use controller::Controller;

const SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

struct Args {
    port: Option<u16>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args { port: None };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--port" => {
                let value = it.next().ok_or("--port needs a number")?;
                args.port = Some(value.parse().map_err(|_| format!("bad port: {value}"))?);
            }
            // accepted for the future tray build; the headless app has no window to hide
            "--hidden" => {}
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

#[tokio::main]
async fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(2);
        }
    };
    let data_dir = paths::user_data_dir();

    // settings.json is read as plain JSON and normalized, so an older or newer file is never thrown away
    let defaults = Settings::defaults(&paths::downloads_dir());
    let settings_store: JsonStore<Value> =
        JsonStore::new(data_dir.join("settings.json"), SAVE_DEBOUNCE);
    let settings = normalize_settings(&settings_store.load(|| Value::Null), &defaults);
    let port = args.port.unwrap_or(settings.bridge_port);
    let settings = Arc::new(Mutex::new(settings));

    let client = HttpClient::new();
    let store = Arc::new(JsonStore::<StateFile>::new(
        data_dir.join("state.json"),
        SAVE_DEBOUNCE,
    ));
    let manager = Arc::new(DownloadManager::new(ManagerOptions::new(
        store,
        {
            let settings = settings.clone();
            Arc::new(move || settings.lock().unwrap_or_else(|e| e.into_inner()).clone())
        },
        {
            let settings = settings.clone();
            let client = client.clone();
            Arc::new(move |record| {
                let settings = settings.clone();
                let max = Arc::new(move || {
                    settings
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .max_connections as usize
                });
                Arc::new(HttpDownloadTask::new(
                    record,
                    HttpTaskOptions::new(max),
                    client.clone(),
                )) as Arc<dyn TaskHandle>
            })
        },
    )));
    if let Err(err) = manager.init() {
        eprintln!("State file problem: {err}");
    }

    let controller = Arc::new(Controller::new(
        manager.clone(),
        settings,
        client,
        env!("CARGO_PKG_VERSION"),
    ));
    let mut bridge = match BridgeServer::listen(controller, port).await {
        Ok(bridge) => {
            println!("listening on 127.0.0.1:{}", bridge.port());
            Some(bridge)
        }
        Err(err) => {
            eprintln!("Bridge failed: {err}");
            None
        }
    };

    if let Err(err) = tokio::signal::ctrl_c().await {
        eprintln!("Cannot listen for Ctrl-C: {err}");
        std::future::pending::<()>().await;
    }
    if let Some(bridge) = bridge.as_mut() {
        bridge.close().await;
    }
    if let Err(err) = manager.shutdown().await {
        eprintln!("State file problem: {err}");
    }
}
