//! The OS secret store as the Instagram session's `Crypt` (TS `systemCrypt` over Electron's `safeStorage`).
//!
//! A random 256-bit key lives in the OS keyring (Windows Credential Manager, macOS Keychain, Linux Secret Service);
//! the session file is sealed with AES-256-GCM under it, a fresh random nonce per write: `nonce (12) || ciphertext+tag`.
//! No keyring (or it can't be reached) means `available() == false`: the session is then memory-only.
//!
//! Only `encrypt` (a sign-in saving the session) ever creates the key. Reading (`available`, `decrypt`) never writes
//! to the keyring: a missing or unreadable key just makes the stored session unreadable.

use std::io;
use std::sync::Mutex;

use aes_gcm::aead::{Aead, Generate, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use turbodl_core::instagram::session::Crypt;

/// Keyring service name of the Rust preview.
pub const KEYRING_SERVICE: &str = "TurboDL (Rust preview)";
/// Keyring account of the session key.
pub const SESSION_KEY_ACCOUNT: &str = "instagram-session-key";

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

/// Every keyring call of the process goes through this lock: Windows Credential Manager loses updates when several
/// threads write at once.
static STORE: Mutex<()> = Mutex::new(());

fn store_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE.lock().unwrap_or_else(|e| e.into_inner())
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
}

impl KeyringCrypt {
    pub fn new() -> Self {
        Self::with_entry(KEYRING_SERVICE, SESSION_KEY_ACCOUNT)
    }

    pub fn with_entry(service: &str, account: &str) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
        }
    }

    fn entry(&self) -> io::Result<keyring::Entry> {
        keyring::Entry::new(&self.service, &self.account).map_err(keyring_error)
    }

    /// The stored key, read only: `NotFound` when there is none, `InvalidData` when the entry is not a key.
    /// Call with the store lock held.
    fn read_key(&self) -> io::Result<[u8; KEY_LEN]> {
        match self.entry()?.get_secret() {
            Ok(secret) => <[u8; KEY_LEN]>::try_from(secret.as_slice()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "the stored key is damaged")
            }),
            Err(keyring::Error::NoEntry) => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no session key in the system keyring",
            )),
            Err(err) => Err(keyring_error(err)),
        }
    }

    /// The key for sealing: the stored one, or a new one when there is none (or the entry is damaged, so nothing
    /// sealed under it could be read anyway). A keyring that can't be read is an error: its key is never replaced.
    fn key_for_writing(&self) -> io::Result<[u8; KEY_LEN]> {
        let _lock = store_lock();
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
        let _lock = store_lock();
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
        let _lock = store_lock();
        self.entry().is_ok()
    }

    fn encrypt(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        seal(&self.key_for_writing()?, plain)
    }

    fn decrypt(&self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        let key = {
            let _lock = store_lock();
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

    /// Opt-in (`#[ignore]`, `TURBODL_REAL_STORE=1`): real Windows Credential Manager entries: three tests, one entry each, one at a time, always cleaned up.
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
                    crypt: KeyringCrypt::with_entry(KEYRING_SERVICE, &account),
                    _serial: serial,
                }
            }

            fn another(&self) -> KeyringCrypt {
                KeyringCrypt::with_entry(KEYRING_SERVICE, &self.crypt.account)
            }

            fn is_gone(&self) -> bool {
                let _lock = store_lock();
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
