//! Finding and starting the app (TS `cli/discover.ts`): `api.json` in the app's data folder names its port, its key
//! and how to start it.
//!
//! Beyond the TS (map D4, the Electron launcher's check): when the program `launch` names is gone, starting it fails
//! as not found, and the command says "TurboDL is not installed any more." at once instead of waiting 30 seconds.
//!
//! Stricter than TS and the Python client: [`read_api_file`] takes only a file shaped as the app writes it (a `port`
//! that is null or a port number, `launch.args` all texts). TS took any file with a text `token` and a `launch`
//! object, pinged, then started it. The app never writes anything else; a hand-edited file that differs reads as
//! missing ("TurboDL hasn't been opened on this computer yet.").

use std::io;
use std::path::Path;

use futures_util::future::BoxFuture;
use serde_json::Value;
use turbodl_core::api::{API_FILE, ApiLaunch};

use crate::seams::{Clock, Spawn};

/// Where the app listens, and the key it wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub port: u16,
    pub token: String,
}

/// `api.json` as the command reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiFileRead {
    /// None while the app's port is taken.
    pub port: Option<u16>,
    pub token: String,
    /// The app's own message while the port is taken.
    pub error: Option<String>,
    pub launch: ApiLaunch,
}

/// Asks whether the app answers on a connection (`client::ping` outside tests).
pub type Ping = dyn Fn(Connection) -> BoxFuture<'static, bool> + Send + Sync;

/// What [`connect`] uses.
pub struct ConnectDeps<'a> {
    pub dir: &'a Path,
    pub spawn: &'a Spawn,
    pub ping: &'a Ping,
    pub clock: &'a dyn Clock,
    /// How long to wait for the app after starting it.
    pub timeout_ms: u64,
}

/// How long the command waits for an app it started.
pub const CONNECT_TIMEOUT_MS: u64 = 30_000;
const NEVER_OPENED: &str =
    "TurboDL hasn't been opened on this computer yet. Open it once, then try again.";
const PORT_FALLBACK: &str =
    "TurboDL couldn't open its local port. Pick another port in TurboDL's Settings.";
/// What the command says when the program `api.json` starts is gone.
pub const NOT_INSTALLED: &str = "TurboDL is not installed any more.";
const POLL_MS: u64 = 250;
/// How long a file that says `port: null` gets to change after the start before its message is returned.
const PORT_GRACE_MS: u64 = 5000;

/// The `api.json` in `dir`, or None when it is missing or isn't the app's: it must hold a text `token` and a
/// `launch` that can start something (`file` text, `args` texts); `port` is null or a port number.
pub fn read_api_file(dir: &Path) -> Option<ApiFileRead> {
    let text = std::fs::read(dir.join(API_FILE)).ok()?;
    let v: Value = serde_json::from_slice(&text).ok()?;
    let token = v.get("token")?.as_str()?.to_string();
    let launch = v.get("launch")?;
    let launch = ApiLaunch {
        file: launch.get("file")?.as_str()?.to_string(),
        args: launch
            .get("args")?
            .as_array()?
            .iter()
            .map(|a| a.as_str().map(String::from))
            .collect::<Option<_>>()?,
    };
    let port = match v.get("port")? {
        Value::Null => None,
        port => Some(u16::try_from(port.as_u64()?).ok().filter(|p| *p > 0)?),
    };
    let error = v.get("error").and_then(Value::as_str).map(String::from);
    Some(ApiFileRead {
        port,
        token,
        error,
        launch,
    })
}

fn connection(file: &ApiFileRead) -> Option<Connection> {
    Some(Connection {
        port: file.port?,
        token: file.token.clone(),
    })
}

/// The running app, or the app started from `api.json`'s `launch` and waited for; the message to show when there is
/// none.
pub async fn connect(d: ConnectDeps<'_>) -> Result<Connection, String> {
    let Some(mut file) = read_api_file(d.dir) else {
        return Err(NEVER_OPENED.into());
    };
    if let Some(c) = connection(&file)
        && (d.ping)(c.clone()).await
    {
        return Ok(c);
    }

    if let Err(err) = (d.spawn)(&file.launch)
        && err.kind() == io::ErrorKind::NotFound
    {
        return Err(NOT_INSTALLED.into());
    }
    let start = d.clock.now();
    let mut port_error: Option<String> = None;
    while d.clock.now().saturating_sub(start) < d.timeout_ms {
        d.clock.sleep(POLL_MS).await;
        file = read_api_file(d.dir).unwrap_or(file);
        let Some(c) = connection(&file) else {
            let message = file
                .error
                .clone()
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| PORT_FALLBACK.into());
            if d.clock.now().saturating_sub(start) >= PORT_GRACE_MS {
                return Err(message);
            }
            port_error = Some(message);
            continue;
        };
        port_error = None;
        if (d.ping)(c.clone()).await {
            return Ok(c);
        }
    }
    Err(port_error.unwrap_or_else(|| "TurboDL didn't start within 30 seconds.".into()))
}
