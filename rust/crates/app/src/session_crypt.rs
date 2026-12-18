//! The OS secret store as the Instagram session's `Crypt` (TS `systemCrypt` over Electron's `safeStorage`).
//!
//! A random 256-bit key lives in the OS keyring (Windows Credential Manager, macOS Keychain, Linux Secret Service);
//! the session file is sealed with AES-256-GCM under it, a fresh random nonce per write: `nonce (12) || ciphertext+tag`.
//! No keyring (or it can't be reached) means `available() == false`: the session is then memory-only.
//!
//! Only `encrypt` (a sign-in saving the session) ever creates the key. Reading (`available`, `decrypt`) never writes
//! to the keyring: a missing or unreadable key just makes the stored session unreadable.
//!
//! The Telegram bot's token is sealed the same way under a key of its own ([`KeyringCrypt::telegram`], account
//! [`TELEGRAM_KEY_ACCOUNT`]), so an Instagram sign-out (which forgets the session key) never makes the token
//! unreadable. Its writes (making or forgetting the key) go through the same process-wide lock as Instagram's calls,
//! so no two keyring writes of the process ever run at once, whatever their entries; its reads take no lock, so an
//! Instagram call that hangs never holds up the token's read, and a token read that hangs (the token store gives up
//! on it after 5 s, leaving the thread behind) holds up nothing (D-T1's own lock, narrowed to the reads: whether the
//! Credential Manager's lost updates also hit writes to different entries is unknown, so they are kept apart).

use std::io;
use std::sync::Mutex;

use aes_gcm::aead::{Aead, Generate, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use turbodl_core::instagram::session::Crypt;

/// Keyring service name of the installed app (release builds).
pub const KEYRING_SERVICE: &str = "TurboDL";
/// Debug builds' service (D11): a dev run's sign-out never forgets the installed app's key.
pub const DEV_KEYRING_SERVICE: &str = "TurboDL-dev";
/// The opt-in real-store tests' service: never one of the app's entries.
#[cfg(all(test, windows))]
const TEST_KEYRING_SERVICE: &str = "TurboDL test";

/// The keyring service of a release (`debug` false) or debug build.
pub const fn keyring_service(debug: bool) -> &'static str {
    if debug {
        DEV_KEYRING_SERVICE
    } else {
        KEYRING_SERVICE
    }
}

/// This build's keyring service.
const SERVICE: &str = keyring_service(cfg!(debug_assertions));
/// Keyring account of the session key.
pub const SESSION_KEY_ACCOUNT: &str = "instagram-session-key";
/// Keyring account of the Telegram bot token's key.
pub const TELEGRAM_KEY_ACCOUNT: &str = "telegram-token-key";

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

/// Every Instagram session keyring call and every keyring write of the process goes through this lock: Windows
/// Credential Manager loses updates when several threads write at once. Only the Telegram token key's reads go
/// without it.
static STORE: Mutex<()> = Mutex::new(());

fn take(lock: &'static Mutex<()>) -> std::sync::MutexGuard<'static, ()> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

fn seal(key: &[u8; KEY_LEN], plain: &[u8]) -> io::Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(io::Error::other)?;
    let nonce = Nonce::try_generate().map_err(io::Error::other)?;
    let mut out = nonce.to_vec();
    out.extend(
        cipher
            .encrypt(&nonce, plain)
            .map_err(|_| io::Error::other("encryption failed"))?,
    );
    Ok(out)
}

fn open(key: &[u8; KEY_LEN], sealed: &[u8]) -> io::Result<Vec<u8>> {
    if sealed.len() < NONCE_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sealed data too short",
        ));
    }
    let (nonce, body) = sealed.split_at(NONCE_LEN);
    let nonce = Nonce::try_from(nonce)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad nonce"))?;
    let cipher = Aes256Gcm::new_from_slice(key).map_err(io::Error::other)?;
    cipher
        .decrypt(&nonce, body)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "wrong key or damaged data"))
}

fn keyring_error(err: keyring::Error) -> io::Error {
    io::Error::other(format!("the system keyring failed: {err}"))
}

/// AES-256-GCM under a key kept in the OS keyring.
pub struct KeyringCrypt {
    service: String,
    account: String,
    /// Taken by every write to the key.
    lock: &'static Mutex<()>,
    /// Reads take the lock too.
    lock_reads: bool,
}

impl KeyringCrypt {
    pub fn new() -> Self {
        Self::with_entry(SERVICE, SESSION_KEY_ACCOUNT)
    }

    /// The Instagram session's kind of entry: every call under the process-wide keyring lock.
    pub fn with_entry(service: &str, account: &str) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
            lock: &STORE,
            lock_reads: true,
        }
    }

    /// The Telegram bot token's key: its own account, writes under the process-wide lock, reads without a lock.
    pub fn telegram() -> Self {
        Self::telegram_entry(SERVICE, TELEGRAM_KEY_ACCOUNT)
    }

    fn telegram_entry(service: &str, account: &str) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
            lock: &STORE,
            lock_reads: false,
        }
    }

    /// The lock a read takes, if any.
    fn read_lock(&self) -> Option<std::sync::MutexGuard<'static, ()>> {
        self.lock_reads.then(|| take(self.lock))
    }

    fn entry(&self) -> io::Result<keyring::Entry> {
        keyring::Entry::new(&self.service, &self.account).map_err(keyring_error)
    }

    /// The stored key, read only: `NotFound` when there is none, `InvalidData` when the entry is not a key.
    /// Call with the entry's lock held (or none, for an entry whose reads take none).
    fn read_key(&self) -> io::Result<[u8; KEY_LEN]> {
        match self.entry()?.get_secret() {
            Ok(secret) => <[u8; KEY_LEN]>::try_from(secret.as_slice()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "the stored key is damaged")
            }),
            Err(keyring::Error::NoEntry) => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no key in the system keyring",
            )),
            Err(err) => Err(keyring_error(err)),
        }
    }

    /// The key for sealing: the stored one, or a new one when there is none (or the entry is damaged, so nothing
    /// sealed under it could be read anyway). A keyring that can't be read is an error: its key is never replaced.
    fn key_for_writing(&self) -> io::Result<[u8; KEY_LEN]> {
        let _lock = take(self.lock);
        match self.read_key() {
            Ok(key) => return Ok(key),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                ) => {}
            Err(err) => return Err(err),
        }
        let mut key = [0u8; KEY_LEN];
        getrandom::fill(&mut key).map_err(io::Error::other)?;
        self.entry()?.set_secret(&key).map_err(keyring_error)?;
        Ok(key)
    }

    /// Removes the key from the keyring; a missing entry is fine, any other failure is returned. Sign-out does this
    /// (through `Crypt::forget`) so a session file that could not be deleted can never be read again; the next
    /// sign-in makes a new key.
    pub fn forget_key(&self) -> io::Result<()> {
        let _lock = take(self.lock);
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(keyring_error(err)),
        }
    }
}

impl Default for KeyringCrypt {
    fn default() -> Self {
        Self::new()
    }
}

impl Crypt for KeyringCrypt {
    /// Whether this platform has a keyring store at all (`Entry::new` fails with no default store); touches no
    /// credential. A store that fails later (locked, unreadable) shows up as errors from `encrypt`/`decrypt`.
    fn available(&self) -> bool {
        let _lock = self.read_lock();
        self.entry().is_ok()
    }

    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        seal(&self.key_for_writing()?, plain)
    }

    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        let key = {
            let _lock = self.read_lock();
            self.read_key()?
        };
        open(&key, sealed)
    }

    fn forget(&self) -> io::Result<()> {
        self.forget_key()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_opens_with_a_fresh_nonce_each_time() {
        let key = [7u8; KEY_LEN];
        let a = seal(&key, b"cookies").unwrap();
        let b = seal(&key, b"cookies").unwrap();
        assert_ne!(a, b);
        assert!(!a.windows(7).any(|w| w == b"cookies"));
        assert_eq!(open(&key, &a).unwrap(), b"cookies");
        assert_eq!(open(&key, &b).unwrap(), b"cookies");
    }

    #[test]
    fn the_installed_app_debug_builds_and_the_real_store_tests_each_have_their_service() {
        assert_eq!(keyring_service(false), "TurboDL");
        assert_eq!(keyring_service(true), "TurboDL-dev");
        assert_eq!(SERVICE, keyring_service(cfg!(debug_assertions)));
        assert_eq!(KeyringCrypt::new().service, SERVICE);
        #[cfg(windows)]
        for service in [KEYRING_SERVICE, DEV_KEYRING_SERVICE] {
            assert_ne!(TEST_KEYRING_SERVICE, service);
        }
    }

    #[test]
    fn the_telegram_key_has_its_own_account_writes_under_the_process_lock_and_reads_take_none() {
        let telegram = KeyringCrypt::telegram();
        assert_eq!(telegram.service, SERVICE);
        assert_eq!(telegram.account, TELEGRAM_KEY_ACCOUNT);
        assert_ne!(TELEGRAM_KEY_ACCOUNT, SESSION_KEY_ACCOUNT);
        // every keyring write of the process, the token key's too, one at a time
        assert!(std::ptr::eq(telegram.lock, &STORE));
        assert!(std::ptr::eq(KeyringCrypt::new().lock, &STORE));
        // Instagram's keyring call that hangs holds STORE: the token's reads never wait for it
        let _hung_instagram_read = take(&STORE);
        assert!(telegram.read_lock().is_none());
    }

    #[test]
    fn refuses_a_wrong_key_damaged_or_short_data() {
        let key = [7u8; KEY_LEN];
        let sealed = seal(&key, b"cookies").unwrap();
        assert!(open(&[8u8; KEY_LEN], &sealed).is_err());
        let mut damaged = sealed.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(open(&key, &damaged).is_err());
        assert!(open(&key, &sealed[..5]).is_err());
        assert!(open(&key, b"").is_err());
        assert!(open(&key, b"not ours, but long enough to have a nonce").is_err());
    }

    /// Opt-in (`#[ignore]`, `TURBODL_REAL_STORE=1`): real Windows Credential Manager entries: four tests, one entry each, one at a time, always cleaned up.
    #[cfg(windows)]
    mod real_keyring {
        use super::*;
        use std::sync::{Arc, MutexGuard};
        use std::time::Duration;
        use turbodl_core::instagram::session::InstagramSession;
        use turbodl_core::model::BrowserCookie;

        /// Serialises the tests that touch the real store.
        static REAL_STORE_TESTS: Mutex<()> = Mutex::new(());

        /// A throwaway entry. Fields drop in order: the entry is deleted (and checked gone) before the lock is let go.
        struct TestEntry {
            crypt: KeyringCrypt,
            _serial: MutexGuard<'static, ()>,
        }

        impl TestEntry {
            fn new() -> Self {
                assert_eq!(
                    std::env::var("TURBODL_REAL_STORE").as_deref(),
                    Ok("1"),
                    "set TURBODL_REAL_STORE=1 to run tests against the real credential store"
                );
                let serial = REAL_STORE_TESTS.lock().unwrap_or_else(|e| e.into_inner());
                let account = format!("{SESSION_KEY_ACCOUNT}-test-{}", uuid::Uuid::new_v4());
                assert_ne!(account, SESSION_KEY_ACCOUNT);
                Self {
                    crypt: KeyringCrypt::with_entry(TEST_KEYRING_SERVICE, &account),
                    _serial: serial,
                }
            }

            /// A throwaway entry of the Telegram token's kind.
            fn telegram() -> Self {
                let mut entry = Self::new();
                let account = format!("{TELEGRAM_KEY_ACCOUNT}-test-{}", uuid::Uuid::new_v4());
                assert_ne!(account, TELEGRAM_KEY_ACCOUNT);
                entry.crypt = KeyringCrypt::telegram_entry(TEST_KEYRING_SERVICE, &account);
                entry
            }

            fn another(&self) -> KeyringCrypt {
                KeyringCrypt::with_entry(TEST_KEYRING_SERVICE, &self.crypt.account)
            }

            fn is_gone(&self) -> bool {
                let _lock = take(&STORE);
                matches!(
                    self.crypt.entry().unwrap().get_secret(),
                    Err(keyring::Error::NoEntry)
                )
            }
        }

        impl Drop for TestEntry {
            fn drop(&mut self) {
                let _ = self.crypt.forget_key();
                for _ in 0..20 {
                    if self.is_gone() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                    let _ = self.crypt.forget_key();
                }
                eprintln!("test keyring entry {} was not removed", self.crypt.account);
                assert!(
                    std::thread::panicking(),
                    "test keyring entry was not removed"
                );
            }
        }

        fn session_cookie() -> BrowserCookie {
            BrowserCookie {
                domain: ".instagram.com".into(),
                host_only: false,
                path: "/".into(),
                secure: true,
                expires: 0.0,
                name: "sessionid".into(),
                value: "v".into(),
                http_only: None,
                same_site: None,
            }
        }

        #[test]
        #[ignore = "touches the real OS credential store; run with TURBODL_REAL_STORE=1 cargo test -- --ignored"]
        fn a_real_credential_manager_entry_keeps_a_session_across_instances() {
            let entry = TestEntry::new();
            let sealed = entry.crypt.encrypt(b"cookies").unwrap();
            // a second instance on the same entry reads the same key from the store
            assert_eq!(entry.another().decrypt(&sealed).unwrap(), b"cookies");
        }

        #[test]
        #[ignore = "touches the real OS credential store; run with TURBODL_REAL_STORE=1 cargo test -- --ignored"]
        fn a_real_credential_manager_entry_keeps_the_telegram_token() {
            use turbodl_core::telegram::token_store::{LoadedToken, TokenStore};
            const TOKEN: &str = "123456:not-a-real-token-for-the-store";
            let entry = TestEntry::telegram();
            let dir = tempfile::tempdir().unwrap();
            let sealed = dir.path().join("telegram-token.bin");
            TokenStore::new(
                dir.path(),
                Arc::new(KeyringCrypt::telegram_entry(
                    TEST_KEYRING_SERVICE,
                    &entry.crypt.account,
                )),
            )
            .save(Some(TOKEN))
            .unwrap();
            assert!(sealed.exists());
            assert!(!dir.path().join("telegram-token").exists());
            let bytes = std::fs::read(&sealed).unwrap();
            assert!(!bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()));
            // a second instance on the same entry reads it back
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let again = TokenStore::new(dir.path(), Arc::new(entry.another()));
            assert_eq!(
                runtime.block_on(again.load()),
                Some(LoadedToken::Token(TOKEN.to_string()))
            );
        }

        #[test]
        #[ignore = "touches the real OS credential store; run with TURBODL_REAL_STORE=1 cargo test -- --ignored"]
        fn reading_never_creates_a_key() {
            let entry = TestEntry::new();
            assert!(entry.crypt.available());
            assert!(entry.is_gone());
            let err = entry.crypt.decrypt(&[0u8; 40]).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::NotFound);
            assert!(entry.is_gone());
            // a signed-out start (load) writes nothing either
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("instagram-session.bin");
            std::fs::write(&file, b"whatever").unwrap();
            let mut s = InstagramSession::new(file, Arc::new(entry.another()));
            assert!(s.load().is_err());
            assert!(!s.signed_in());
            assert!(entry.is_gone());
        }

        #[test]
        #[ignore = "touches the real OS credential store; run with TURBODL_REAL_STORE=1 cargo test -- --ignored"]
        fn a_lost_key_reads_the_session_as_signed_out_and_sign_out_removes_the_key() {
            let entry = TestEntry::new();
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("instagram-session.bin");
            let mut s = InstagramSession::new(file.clone(), Arc::new(entry.another()));
            assert!(s.take(&[session_cookie()]).unwrap());
            // control: with the key in place a new instance reads the session
            let mut control = InstagramSession::new(file.clone(), Arc::new(entry.another()));
            control.load().unwrap();
            assert!(control.signed_in());
            // the key goes missing: the old file no longer opens, and nothing makes a new key
            entry.crypt.forget_key().unwrap();
            let mut again = InstagramSession::new(file.clone(), Arc::new(entry.another()));
            assert!(again.load().is_err());
            assert!(!again.signed_in());
            assert!(entry.is_gone());
            // a new sign-in makes a new key; sign-out destroys it with the file
            assert!(again.take(&[session_cookie()]).unwrap());
            assert!(!entry.is_gone());
            again.clear().unwrap();
            assert!(entry.is_gone());
            assert!(!file.exists());
        }
    }
}
