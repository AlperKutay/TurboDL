//! Telling the browsers where the native messaging host is: a port of
//! `apps/desktop/src/main/native-host.ts` (`BROWSERS`, `hostManifest`, `firefoxHostManifest`,
//! `registerNativeHost`). The manifests go under `<data dir>/native-host`; Windows browsers find
//! them through `HKCU\Software\<browser>\NativeMessagingHosts\com.turbodl.host`, macOS and Linux
//! browsers read a copy in their own `NativeMessagingHosts` folder.
//!
//! The manifest's `path` is the program the browser starts: `turbodl-app` itself (on Linux the
//! AppImage file rather than its mount, see [`crate::autostart::app_file`]). TS needed a launcher
//! script there (`turbodl-host.bat` / `.sh`) to run the Electron exe in Node mode; this exe is the
//! host, and Chrome, Edge and Firefox start an .exe or a binary from the manifest directly on
//! every OS (the .bat's code-page workaround for non-ASCII profile paths is moot: no batch file
//! is read). So there is no launcher, no `--launch-arg`, and no AppImage `--no-sandbox` flag
//! (that one only kept Electron's AppRun from adding its own in front of the Node script).
//!
//! Where it writes is injected ([`RegisterOptions`]): only `main` passes the real places (an installed
//! app), and the tests write to temp folders and a temp registry key.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use turbodl_core::consts::EXTENSION_ORIGIN;

use super::FIREFOX_EXTENSION_ID;
use crate::power::Platform;

/// The host's name, in its manifest, its file name and its registry key.
pub const HOST_NAME: &str = "com.turbodl.host";
const DESCRIPTION: &str = "TurboDL: lets the extension start the app";

/// A browser whose extension can start the app (TS `BrowserTarget`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserTarget {
    pub name: &'static str,
    /// `HKCU\Software\<win_key>\NativeMessagingHosts`; none: the browser reads Chrome's key
    /// (Opera does).
    pub win_key: Option<&'static str>,
    /// `~/Library/Application Support/<mac_dir>/NativeMessagingHosts`.
    pub mac_dir: Option<&'static str>,
    /// The folder whose presence shows the browser is installed, when it differs from `mac_dir`.
    pub mac_probe: Option<&'static str>,
    /// Linux: the folder under the config home whose `NativeMessagingHosts` the browser reads
    /// (written only when the folder exists).
    pub linux_dir: Option<&'static str>,
    /// Firefox uses its own manifest (`allowed_extensions` instead of `allowed_origins`).
    pub firefox: bool,
}

const fn chromium(
    name: &'static str,
    win_key: Option<&'static str>,
    mac_dir: &'static str,
    linux_dir: Option<&'static str>,
) -> BrowserTarget {
    BrowserTarget {
        name,
        win_key,
        mac_dir: Some(mac_dir),
        mac_probe: None,
        linux_dir,
        firefox: false,
    }
}

/// TS `BROWSERS`, in its order.
pub const BROWSERS: [BrowserTarget; 9] = [
    chromium(
        "Chrome",
        Some(r"Google\Chrome"),
        "Google/Chrome",
        Some("google-chrome"),
    ),
    chromium(
        "Edge",
        Some(r"Microsoft\Edge"),
        "Microsoft Edge",
        Some("microsoft-edge"),
    ),
    chromium(
        "Brave",
        Some(r"BraveSoftware\Brave-Browser"),
        "BraveSoftware/Brave-Browser",
        Some("BraveSoftware/Brave-Browser"),
    ),
    chromium("Vivaldi", Some("Vivaldi"), "Vivaldi", Some("vivaldi")),
    chromium("Opera", None, "com.operasoftware.Opera", Some("opera")),
    chromium("Opera GX", None, "com.operasoftware.OperaGX", None),
    chromium("Arc", None, "Arc/User Data", None),
    chromium("Chromium", Some("Chromium"), "Chromium", Some("chromium")),
    BrowserTarget {
        name: "Firefox",
        win_key: Some("Mozilla"),
        mac_dir: Some("Mozilla"),
        mac_probe: Some("Firefox"),
        linux_dir: None,
        firefox: true,
    },
];

/// TS `NativeHostManifest`; the fields serialize in this order, as TS writes them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NativeHostManifest {
    pub name: String,
    pub description: String,
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_origins: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_extensions: Option<Vec<String>>,
}

fn manifest(path: &str) -> NativeHostManifest {
    NativeHostManifest {
        name: HOST_NAME.to_string(),
        description: DESCRIPTION.to_string(),
        path: path.to_string(),
        kind: "stdio".to_string(),
        allowed_origins: None,
        allowed_extensions: None,
    }
}

/// TS `hostManifest`: only the TurboDL extension may start `path`.
pub fn host_manifest(path: &str) -> NativeHostManifest {
    NativeHostManifest {
        allowed_origins: Some(vec![format!("{EXTENSION_ORIGIN}/")]),
        ..manifest(path)
    }
}

/// TS `firefoxHostManifest`: only the Firefox build of the extension may start `path`.
pub fn firefox_host_manifest(path: &str) -> NativeHostManifest {
    NativeHostManifest {
        allowed_extensions: Some(vec![FIREFOX_EXTENSION_ID.to_string()]),
        ..manifest(path)
    }
}

/// The manifest file's text: `JSON.stringify(manifest, null, 2) + "\n"`.
pub fn manifest_json(manifest: &NativeHostManifest) -> String {
    serde_json::to_string_pretty(manifest).expect("a manifest is JSON") + "\n"
}

/// `<base>\<win_key>\NativeMessagingHosts\com.turbodl.host` under HKCU (TS `regAddArgs`'s key;
/// the browsers read `base` = `Software`).
pub fn host_key(base: &str, win_key: &str) -> String {
    format!(r"{base}\{win_key}\NativeMessagingHosts\{HOST_NAME}")
}

/// TS `regAddArgs`: the `reg` command line that makes the same write as
/// [`Registry::set_default`]`(key, manifest_path)` (for a by-hand check or clean-up; the app
/// writes through the registry API).
pub fn reg_add_args(key: &str, manifest_path: &str) -> Vec<String> {
    [
        "add",
        &format!(r"HKCU\{key}"),
        "/ve",
        "/t",
        "REG_SZ",
        "/d",
        manifest_path,
        "/f",
    ]
    .map(String::from)
    .to_vec()
}

/// Sets the default value of an HKCU key (injected, so tests write to a temp key or nowhere).
pub trait Registry {
    /// `HKCU\<key>` (created when missing) gets `value` as its default string value: the write
    /// of `reg` with [`reg_add_args`]`(key, value)`.
    fn set_default(&self, key: &str, value: &str) -> io::Result<()>;
}

/// The current user's registry.
pub struct Hkcu;

impl Registry for Hkcu {
    #[cfg(windows)]
    fn set_default(&self, key: &str, value: &str) -> io::Result<()> {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(key)?;
        key.set_value("", &value)
    }

    #[cfg(not(windows))]
    fn set_default(&self, _key: &str, _value: &str) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the registry is Windows only",
        ))
    }
}

/// TS `RegisterOptions`: what to register and where.
pub struct RegisterOptions<'a> {
    pub platform: Platform,
    /// The manifests go to `<user_data_dir>/native-host`.
    pub user_data_dir: &'a Path,
    /// macOS and Linux browsers' folders are under it.
    pub home_dir: &'a Path,
    /// What the browser starts: this exe (an AppImage's file).
    pub host: &'a Path,
    /// `$XDG_CONFIG_HOME` (Linux); empty or none means `~/.config`.
    pub xdg_config_home: Option<&'a OsStr>,
    /// Windows: the keys go under `HKCU\<registry_base>` (the browsers read `Software`).
    pub registry_base: &'a str,
    pub registry: &'a dyn Registry,
    /// Only these browsers (tests).
    pub only: Option<&'a [&'a str]>,
}

/// Where the manifests went and which browsers now know them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub manifest_path: PathBuf,
    pub firefox_manifest_path: PathBuf,
    pub registered: Vec<String>,
}

/// TS `registerNativeHost`: writes the manifests under the data folder and registers them with
/// the installed browsers. Idempotent. A browser that can't be registered is left out (its
/// downloads stay in the browser); failing to write the manifests themselves is an error.
pub fn register_native_host(o: &RegisterOptions) -> io::Result<Registered> {
    let dir = o.user_data_dir.join("native-host");
    std::fs::create_dir_all(&dir)?;
    let host = o.host.to_string_lossy();
    let manifest = manifest_json(&host_manifest(&host));
    let manifest_path = dir.join(format!("{HOST_NAME}.json"));
    std::fs::write(&manifest_path, &manifest)?;
    let firefox_manifest = manifest_json(&firefox_host_manifest(&host));
    let firefox_manifest_path = dir.join("firefox").join(format!("{HOST_NAME}.json"));
    std::fs::create_dir_all(dir.join("firefox"))?;
    std::fs::write(&firefox_manifest_path, &firefox_manifest)?;

    let mut registered = Vec::new();
    for b in BROWSERS
        .iter()
        .filter(|b| o.only.is_none_or(|only| only.contains(&b.name)))
    {
        let text = if b.firefox {
            &firefox_manifest
        } else {
            &manifest
        };
        let done = match o.platform {
            Platform::Windows => b.win_key.map(|win_key| {
                let path = if b.firefox {
                    &firefox_manifest_path
                } else {
                    &manifest_path
                };
                o.registry
                    .set_default(&host_key(o.registry_base, win_key), &path.to_string_lossy())
            }),
            Platform::Other => linux_hosts(o, b).map(|hosts| write_manifest(&hosts, text)),
            Platform::MacOs => mac_hosts(o.home_dir, b).map(|hosts| write_manifest(&hosts, text)),
        };
        // none: not for this browser or not installed; an error: left out
        if let Some(Ok(())) = done {
            registered.push(b.name.to_string());
        }
    }
    Ok(Registered {
        manifest_path,
        firefox_manifest_path,
        registered,
    })
}

/// The browser's Linux `NativeMessagingHosts` folder, when the browser is there.
fn linux_hosts(o: &RegisterOptions, b: &BrowserTarget) -> Option<PathBuf> {
    if b.firefox {
        let home = o.home_dir;
        let installed = home.join(".mozilla").exists()
            || home
                .join("snap")
                .join("firefox")
                .join("common")
                .join(".mozilla")
                .exists();
        return installed.then(|| home.join(".mozilla").join("native-messaging-hosts"));
    }
    let config = match o.xdg_config_home {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => o.home_dir.join(".config"),
    };
    let profile = config.join(b.linux_dir?);
    profile
        .exists()
        .then(|| profile.join("NativeMessagingHosts"))
}

/// The browser's macOS `NativeMessagingHosts` folder, when the browser is there.
fn mac_hosts(home: &Path, b: &BrowserTarget) -> Option<PathBuf> {
    let mac_dir = b.mac_dir?;
    let support = home.join("Library").join("Application Support");
    support
        .join(b.mac_probe.unwrap_or(mac_dir))
        .exists()
        .then(|| support.join(mac_dir).join("NativeMessagingHosts"))
}

fn write_manifest(hosts: &Path, text: &str) -> io::Result<()> {
    std::fs::create_dir_all(hosts)?;
    std::fs::write(hosts.join(format!("{HOST_NAME}.json")), text)
}
