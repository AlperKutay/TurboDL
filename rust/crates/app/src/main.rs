//! `turbodl-app`: the headless app (the window comes later). Starts `AppCore` and runs until
//! Ctrl-C.

use turbodl_app::core::{AppCore, AppPaths, StartOptions};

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
    let options = StartOptions {
        port: args.port,
        ..StartOptions::default()
    };
    let core = match AppCore::start(AppPaths::from_env(), options).await {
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

    if let Err(err) = tokio::signal::ctrl_c().await {
        eprintln!("Cannot listen for Ctrl-C: {err}");
        std::future::pending::<()>().await;
    }
    if let Err(err) = core.shutdown().await {
        eprintln!("State file problem: {err}");
    }
}
