//! Registering the native messaging host (`apps/desktop/test/native-host/registry.test.ts`).
//! Every test writes to an injected place: a temp folder for the manifests and the macOS/Linux
//! browser folders, a recording registry, or on Windows a temp key under
//! `HKCU\Software\TurboDL-rust-test-<uuid>`, deleted afterwards. The browsers' real keys and
//! folders are never touched.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use turbodl_app::native_host::registration::{
    BROWSERS, HOST_NAME, RegisterOptions, Registered, Registry, firefox_host_manifest, host_key,
    host_manifest, manifest_json, reg_add_args, register_native_host,
};
use turbodl_app::power::Platform;

const ORIGIN: &str = "chrome-extension://fnkkncklkbdmaphmmddfmbcjkllejhea/";

#[test]
fn the_host_manifest_allows_only_the_turbodl_extension_as_ts_writes_it() {
    assert_eq!(HOST_NAME, "com.turbodl.host");
    // JSON.stringify(hostManifest(path), null, 2) + "\n"
    assert_eq!(
        manifest_json(&host_manifest(r"C:\x\turbodl-app.exe")),
        r#"{
  "name": "com.turbodl.host",
  "description": "TurboDL: lets the extension start the app",
  "path": "C:\\x\\turbodl-app.exe",
  "type": "stdio",
  "allowed_origins": [
    "chrome-extension://fnkkncklkbdmaphmmddfmbcjkllejhea/"
  ]
}
"#
    );
}

#[test]
fn the_firefox_manifest_lets_only_the_firefox_build_start_the_app() {
    assert_eq!(
        manifest_json(&firefox_host_manifest("/x/turbodl-app")),
        r#"{
  "name": "com.turbodl.host",
  "description": "TurboDL: lets the extension start the app",
  "path": "/x/turbodl-app",
  "type": "stdio",
  "allowed_extensions": [
    "turbodl@turbodl.app"
  ]
}
"#
    );
}

#[test]
fn the_browsers_are_the_ts_list() {
    let names: Vec<&str> = BROWSERS.iter().map(|b| b.name).collect();
    assert_eq!(
        names,
        [
            "Chrome", "Edge", "Brave", "Vivaldi", "Opera", "Opera GX", "Arc", "Chromium", "Firefox"
        ]
    );
    let opera = BROWSERS.iter().find(|b| b.name == "Opera").unwrap();
    // Opera reads Chrome's key
    assert_eq!(opera.win_key, None);
    let firefox = BROWSERS.iter().find(|b| b.name == "Firefox").unwrap();
    assert_eq!(
        (
            firefox.win_key,
            firefox.mac_dir,
            firefox.mac_probe,
            firefox.linux_dir
        ),
        (Some("Mozilla"), Some("Mozilla"), Some("Firefox"), None)
    );
    assert!(firefox.firefox);
    assert_eq!(
        host_key("Software", r"Google\Chrome"),
        r"Software\Google\Chrome\NativeMessagingHosts\com.turbodl.host"
    );
}

#[test]
fn reg_add_args_are_the_ts_ones() {
    let manifest = r"C:\u\TurboDL-rust\native-host\com.turbodl.host.json";
    assert_eq!(
        reg_add_args(&host_key("Software", r"Google\Chrome"), manifest),
        [
            "add",
            r"HKCU\Software\Google\Chrome\NativeMessagingHosts\com.turbodl.host",
            "/ve",
            "/t",
            "REG_SZ",
            "/d",
            manifest,
            "/f"
        ]
    );
}

/// Records what would go into the registry; a key containing `fail` is refused.
#[derive(Default)]
struct RecordingRegistry {
    calls: Mutex<Vec<(String, String)>>,
    fail: Option<&'static str>,
}

impl Registry for RecordingRegistry {
    fn set_default(&self, key: &str, value: &str) -> io::Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push((key.to_string(), value.to_string()));
        match self.fail {
            Some(part) if key.contains(part) => Err(io::Error::other("access denied")),
            _ => Ok(()),
        }
    }
}

/// The base the tests register under: never the browsers' own `Software`. `options` takes the
/// recording registry only, so no test built on it can reach `Hkcu`.
const TEST_BASE: &str = r"TurboDL-rust-test-recording";

fn options<'a>(
    platform: Platform,
    user_data_dir: &'a Path,
    home_dir: &'a Path,
    host: &'a Path,
    registry: &'a RecordingRegistry,
) -> RegisterOptions<'a> {
    RegisterOptions {
        platform,
        user_data_dir,
        home_dir,
        host,
        xdg_config_home: None,
        registry_base: TEST_BASE,
        registry,
        only: None,
    }
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn writes_the_manifests_and_registers_them_for_the_chromium_browsers_and_firefox_on_windows() {
    let root = tempfile::tempdir().unwrap();
    let user = root.path().join("user");
    let host = PathBuf::from(r"D:\TurboDL\turbodl-app.exe");
    let registry = RecordingRegistry {
        fail: Some("BraveSoftware"),
        ..Default::default()
    };
    let result = register_native_host(&options(
        Platform::Windows,
        &user,
        root.path(),
        &host,
        &registry,
    ))
    .unwrap();
    let manifest_path = user.join("native-host").join("com.turbodl.host.json");
    let firefox_manifest_path = user
        .join("native-host")
        .join("firefox")
        .join("com.turbodl.host.json");
    assert_eq!(
        result,
        Registered {
            manifest_path: manifest_path.clone(),
            firefox_manifest_path: firefox_manifest_path.clone(),
            registered: ["Chrome", "Edge", "Vivaldi", "Chromium", "Firefox"]
                .map(String::from)
                .to_vec(),
        }
    );
    // the browser starts this app itself: no launcher script
    assert_eq!(
        read(&manifest_path),
        manifest_json(&host_manifest(r"D:\TurboDL\turbodl-app.exe"))
    );
    assert_eq!(
        read(&firefox_manifest_path),
        manifest_json(&firefox_host_manifest(r"D:\TurboDL\turbodl-app.exe"))
    );
    let m = manifest_path.to_string_lossy().to_string();
    let f = firefox_manifest_path.to_string_lossy().to_string();
    let key = |win_key| host_key(TEST_BASE, win_key);
    assert_eq!(
        *registry.calls.lock().unwrap(),
        vec![
            (key(r"Google\Chrome"), m.clone()),
            (key(r"Microsoft\Edge"), m.clone()),
            (key(r"BraveSoftware\Brave-Browser"), m.clone()),
            (key("Vivaldi"), m.clone()),
            (key("Chromium"), m.clone()),
            (key("Mozilla"), f),
        ]
    );
    assert_eq!(
        registry.calls.lock().unwrap()[0].0,
        r"TurboDL-rust-test-recording\Google\Chrome\NativeMessagingHosts\com.turbodl.host"
    );
}

#[test]
fn can_register_a_single_browser() {
    let root = tempfile::tempdir().unwrap();
    let registry = RecordingRegistry::default();
    let host = PathBuf::from("e.exe");
    let mut o = options(
        Platform::Windows,
        root.path(),
        root.path(),
        &host,
        &registry,
    );
    o.only = Some(&["Chromium"]);
    register_native_host(&o).unwrap();
    let keys: Vec<String> = registry
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|(k, _)| k.clone())
        .collect();
    assert_eq!(
        keys,
        [r"TurboDL-rust-test-recording\Chromium\NativeMessagingHosts\com.turbodl.host"]
    );
}

#[test]
fn puts_the_manifest_into_the_native_messaging_hosts_folder_of_installed_browsers_on_macos() {
    let root = tempfile::tempdir().unwrap();
    let support = root.path().join("Library").join("Application Support");
    std::fs::create_dir_all(support.join("Google").join("Chrome")).unwrap();
    std::fs::create_dir_all(support.join("Microsoft Edge")).unwrap();
    std::fs::create_dir_all(support.join("com.operasoftware.Opera")).unwrap();
    // Firefox keeps its profiles in "Firefox" but reads native hosts from "Mozilla"
    std::fs::create_dir_all(support.join("Firefox")).unwrap();
    let registry = RecordingRegistry::default();
    let host = PathBuf::from("/Applications/TurboDL.app/Contents/MacOS/turbodl-app");
    let user = root.path().join("user");
    let result = register_native_host(&options(
        Platform::MacOs,
        &user,
        root.path(),
        &host,
        &registry,
    ))
    .unwrap();
    assert_eq!(result.registered, ["Chrome", "Edge", "Opera", "Firefox"]);
    assert!(registry.calls.lock().unwrap().is_empty());
    let hosts = |dir: &Path| {
        dir.join("NativeMessagingHosts")
            .join("com.turbodl.host.json")
    };
    assert!(hosts(&support.join("com.operasoftware.Opera")).exists());
    let firefox: serde_json::Value =
        serde_json::from_str(&read(hosts(&support.join("Mozilla")))).unwrap();
    assert_eq!(
        firefox["allowed_extensions"],
        serde_json::json!(["turbodl@turbodl.app"])
    );
    assert!(firefox.get("allowed_origins").is_none());
    let chrome = read(hosts(&support.join("Google").join("Chrome")));
    assert_eq!(
        chrome,
        manifest_json(&host_manifest(
            "/Applications/TurboDL.app/Contents/MacOS/turbodl-app"
        ))
    );
    assert!(chrome.contains(ORIGIN));
    assert!(!support.join("BraveSoftware").exists());
}

#[test]
fn puts_the_manifest_into_the_native_messaging_hosts_folder_of_installed_browsers_on_linux() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join(".config");
    std::fs::create_dir_all(config.join("google-chrome")).unwrap();
    std::fs::create_dir_all(config.join("BraveSoftware").join("Brave-Browser")).unwrap();
    std::fs::create_dir_all(root.path().join(".mozilla")).unwrap();
    let registry = RecordingRegistry::default();
    let host = PathBuf::from("/opt/TurboDL/turbodl-app");
    let user = root.path().join("user");
    let result = register_native_host(&options(
        Platform::Other,
        &user,
        root.path(),
        &host,
        &registry,
    ))
    .unwrap();
    assert_eq!(result.registered, ["Chrome", "Brave", "Firefox"]);
    let hosts = |dir: &Path| {
        dir.join("NativeMessagingHosts")
            .join("com.turbodl.host.json")
    };
    let chromium = manifest_json(&host_manifest("/opt/TurboDL/turbodl-app"));
    assert_eq!(read(hosts(&config.join("google-chrome"))), chromium);
    assert_eq!(
        read(hosts(&config.join("BraveSoftware").join("Brave-Browser"))),
        chromium
    );
    assert_eq!(
        read(
            root.path()
                .join(".mozilla")
                .join("native-messaging-hosts")
                .join("com.turbodl.host.json")
        ),
        manifest_json(&firefox_host_manifest("/opt/TurboDL/turbodl-app"))
    );
    assert!(!config.join("chromium").exists());
}

#[test]
fn follows_xdg_config_home_and_finds_firefox_installed_from_snap() {
    let root = tempfile::tempdir().unwrap();
    let cfg = root.path().join("cfg");
    std::fs::create_dir_all(cfg.join("vivaldi")).unwrap();
    std::fs::create_dir_all(
        root.path()
            .join("snap")
            .join("firefox")
            .join("common")
            .join(".mozilla"),
    )
    .unwrap();
    let registry = RecordingRegistry::default();
    let host = PathBuf::from("/opt/TurboDL/turbodl-app");
    let user = root.path().join("user");
    let mut o = options(Platform::Other, &user, root.path(), &host, &registry);
    o.xdg_config_home = Some(cfg.as_os_str());
    let result = register_native_host(&o).unwrap();
    assert_eq!(result.registered, ["Vivaldi", "Firefox"]);
    assert!(
        cfg.join("vivaldi")
            .join("NativeMessagingHosts")
            .join("com.turbodl.host.json")
            .exists()
    );
    assert!(
        root.path()
            .join(".mozilla")
            .join("native-messaging-hosts")
            .join("com.turbodl.host.json")
            .exists()
    );
    assert!(!root.path().join(".config").exists());
}

#[test]
fn an_empty_xdg_config_home_means_the_home_config_folder() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join(".config").join("chromium")).unwrap();
    let registry = RecordingRegistry::default();
    let host = PathBuf::from("/opt/TurboDL/turbodl-app");
    let user = root.path().join("user");
    let mut o = options(Platform::Other, &user, root.path(), &host, &registry);
    o.xdg_config_home = Some(std::ffi::OsStr::new(""));
    assert_eq!(register_native_host(&o).unwrap().registered, ["Chromium"]);
}

#[cfg(windows)]
mod hkcu {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    use super::*;
    use turbodl_app::native_host::registration::Hkcu;

    /// `HKCU\Software\TurboDL-rust-test-<uuid>`, deleted when dropped (a failing test too).
    struct TempKey(String);

    impl Drop for TempKey {
        fn drop(&mut self) {
            let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(&self.0);
        }
    }

    #[test]
    fn registers_into_the_current_users_registry_under_the_given_base() {
        let base = TempKey(format!(
            r"Software\TurboDL-rust-test-{}",
            uuid::Uuid::new_v4()
        ));
        let root = tempfile::tempdir().unwrap();
        let user = root.path().join("user");
        let host = PathBuf::from(r"D:\TurboDL\turbodl-app.exe");
        // built whole: the real registry never sits next to the browsers' base, even for a line
        let o = RegisterOptions {
            platform: Platform::Windows,
            user_data_dir: &user,
            home_dir: root.path(),
            host: &host,
            xdg_config_home: None,
            registry_base: &base.0,
            registry: &Hkcu,
            only: Some(&["Chrome", "Firefox"]),
        };
        let result = register_native_host(&o).unwrap();
        assert_eq!(result.registered, ["Chrome", "Firefox"]);
        let default = |win_key: &str| -> String {
            RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(host_key(&base.0, win_key))
                .unwrap()
                .get_value("")
                .unwrap()
        };
        assert_eq!(
            default(r"Google\Chrome"),
            result.manifest_path.to_string_lossy()
        );
        assert_eq!(
            default("Mozilla"),
            result.firefox_manifest_path.to_string_lossy()
        );
        // idempotent
        register_native_host(&o).unwrap();
        assert_eq!(
            default(r"Google\Chrome"),
            result.manifest_path.to_string_lossy()
        );
    }
}
