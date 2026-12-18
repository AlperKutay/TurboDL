//! The bot token's files (TS `test/telegram/token-store.test.ts`).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use turbodl_core::instagram::session::Crypt;
use turbodl_core::telegram::token_store::{LoadedToken, READ_TIMEOUT, TokenStore};

const TOKEN: &str = "123456:not-a-real-token-for-the-store";

/// A stand-in for the keyring: "enc:" + the text, reversed on decrypt; anything else does not decrypt.
struct Enc {
    available: bool,
}

impl Crypt for Enc {
    fn available(&self) -> bool {
        self.available
    }

    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        Ok([b"enc:".as_slice(), plain].concat())
    }

    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        sealed
            .strip_prefix(b"enc:")
            .map(<[u8]>::to_vec)
            .ok_or_else(|| io::Error::other("Error while decrypting the ciphertext."))
    }
}

fn crypt(available: bool) -> Arc<dyn Crypt> {
    Arc::new(Enc { available })
}

/// A keyring that can't decrypt any more (a Linux keyring gone).
struct Gone;

impl Crypt for Gone {
    fn available(&self) -> bool {
        false
    }

    fn encrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::Error::other("unused"))
    }

    fn decrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::Error::other("no keyring"))
    }
}

/// A keyring whose decrypt never answers, until the test lets it go (so its thread ends with the test).
struct Hung {
    release: Mutex<mpsc::Receiver<()>>,
}

impl Crypt for Hung {
    fn available(&self) -> bool {
        true
    }

    fn encrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::Error::other("unused"))
    }

    fn decrypt(&self, _: &[u8]) -> io::Result<Vec<u8>> {
        let _ = self
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(30));
        Err(io::Error::other("let go"))
    }
}

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn bin(&self) -> PathBuf {
        self.path().join("telegram-token.bin")
    }

    fn plain(&self) -> PathBuf {
        self.path().join("telegram-token")
    }

    fn store(&self, crypt: Arc<dyn Crypt>) -> TokenStore {
        TokenStore::new(self.path(), crypt)
    }
}

fn token(text: &str) -> Option<LoadedToken> {
    Some(LoadedToken::Token(text.to_string()))
}

#[tokio::test]
async fn encrypted_when_the_system_can() {
    let dir = Dir::new();
    let store = dir.store(crypt(true));
    store.save(Some(TOKEN)).unwrap();
    assert!(dir.bin().exists());
    assert!(!dir.plain().exists());
    assert_eq!(
        std::fs::read(dir.bin()).unwrap(),
        format!("enc:{TOKEN}").into_bytes()
    );
    assert_eq!(store.load().await, token(TOKEN));
}

#[tokio::test]
async fn plain_with_mode_600_when_it_cant() {
    let dir = Dir::new();
    let store = dir.store(crypt(false));
    store.save(Some(TOKEN)).unwrap();
    assert!(dir.plain().exists());
    assert!(!dir.bin().exists());
    assert_eq!(std::fs::read_to_string(dir.plain()).unwrap(), TOKEN);
    // Windows keeps no Unix mode bits
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.plain()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(!dir.path().join("telegram-token.tmp").exists());
    assert_eq!(store.load().await, token(TOKEN));
}

#[cfg(unix)]
#[tokio::test]
async fn a_tmp_file_left_from_before_gets_the_private_mode_too() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new();
    let tmp = dir.path().join("telegram-token.tmp");
    std::fs::write(&tmp, "old").unwrap();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
    dir.store(crypt(false)).save(Some(TOKEN)).unwrap();
    let mode = std::fs::metadata(dir.plain()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn saving_replaces_the_other_file() {
    let dir = Dir::new();
    dir.store(crypt(false))
        .save(Some("111:old-old-old-old-old-old-old"))
        .unwrap();
    let encrypting = dir.store(crypt(true));
    encrypting.save(Some(TOKEN)).unwrap();
    assert!(!dir.plain().exists());
    assert_eq!(encrypting.load().await, token(TOKEN));
    let plain = dir.store(crypt(false));
    plain.save(Some("222:new-new-new-new-new-new-new")).unwrap();
    assert!(!dir.bin().exists());
    assert_eq!(plain.load().await, token("222:new-new-new-new-new-new-new"));
}

#[tokio::test]
async fn none_removes_both() {
    let dir = Dir::new();
    let store = dir.store(crypt(true));
    store.save(Some(TOKEN)).unwrap();
    std::fs::write(dir.plain(), "left over").unwrap();
    store.save(None).unwrap();
    assert!(!dir.bin().exists());
    assert!(!dir.plain().exists());
    assert_eq!(store.load().await, None);
    // nothing to remove is fine too
    store.save(None).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_decrypt_that_never_ends_is_unreadable_after_5_s() {
    let dir = Dir::new();
    std::fs::write(dir.bin(), format!("enc:{TOKEN}")).unwrap();
    let (release, held) = mpsc::channel();
    let store = dir.store(Arc::new(Hung {
        release: Mutex::new(held),
    }));
    let load = tokio::spawn(async move { store.load().await });
    // a running blocking read keeps paused time from moving on its own: the test moves it
    settle().await;
    tokio::time::advance(READ_TIMEOUT - Duration::from_millis(1)).await;
    settle().await;
    assert!(!load.is_finished());
    tokio::time::advance(Duration::from_millis(1)).await;
    settle().await;
    assert!(load.is_finished());
    assert_eq!(load.await.unwrap(), Some(LoadedToken::Unreadable));
    release.send(()).unwrap();
}

/// Lets the runtime's ready tasks run.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn a_broken_file_is_unreadable() {
    let dir = Dir::new();
    std::fs::write(dir.bin(), "garbage that no keyring wrote").unwrap();
    assert_eq!(
        dir.store(crypt(true)).load().await,
        Some(LoadedToken::Unreadable)
    );
    // an encrypted token while the system can't decrypt any more (a Linux keyring gone)
    std::fs::write(dir.bin(), format!("enc:{TOKEN}")).unwrap();
    assert_eq!(
        dir.store(Arc::new(Gone)).load().await,
        Some(LoadedToken::Unreadable)
    );
    std::fs::remove_file(dir.bin()).unwrap();
    std::fs::write(dir.plain(), "  \n").unwrap();
    assert_eq!(
        dir.store(crypt(false)).load().await,
        Some(LoadedToken::Unreadable)
    );
    // text that isn't UTF-8
    std::fs::write(dir.plain(), [0xff, 0xfe, 0x31]).unwrap();
    assert_eq!(
        dir.store(crypt(false)).load().await,
        Some(LoadedToken::Unreadable)
    );
}

#[tokio::test]
async fn the_token_is_read_trimmed() {
    let dir = Dir::new();
    std::fs::write(dir.plain(), format!("\n {TOKEN} \r\n")).unwrap();
    assert_eq!(dir.store(crypt(false)).load().await, token(TOKEN));
}

#[tokio::test]
async fn no_file_is_no_token() {
    let dir = Dir::new();
    assert_eq!(dir.store(crypt(true)).load().await, None);
}
