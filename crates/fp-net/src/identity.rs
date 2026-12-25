//! This computer's sharing identity: a self-signed certificate and its key,
//! created once. The device ID other computers pin is derived from the
//! certificate, so it can't be claimed by anyone without the key.
//!
//! The private key lives in the OS keychain (macOS Keychain, Windows
//! Credential Manager) when `KeyStore::Keychain` is used, which the app does
//! in release builds. Otherwise (debug builds, tests, Linux, or if the
//! keychain is unavailable) it is a file in the app data folder readable
//! only by the user (0600). A key file found when the keychain is in use is
//! moved into the keychain and deleted. The certificate is public and always
//! a file.

use std::io;
use std::path::Path;

use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};

const CERT_FILE: &str = "identity-cert.der";
const KEY_FILE: &str = "identity-key.der";

pub struct Identity {
    pub cert: CertificateDer<'static>,
    pub key: PrivatePkcs8KeyDer<'static>,
    pub device_id: String,
}

/// Where the private key is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyStore {
    /// A 0600 file next to the certificate.
    File,
    /// The OS keychain, under this service name (one entry per data folder).
    Keychain { service: String },
}

fn keychain_entry(service: &str) -> Result<keyring::Entry, keyring::Error> {
    keyring::Entry::new(service, "device-identity-key")
}

/// Why the identity couldn't be loaded.
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// The keychain refused (the user clicked Deny, or it's locked) while a
    /// certificate exists. A new identity would lose every pairing, so none
    /// is made and nothing is overwritten.
    #[error("the keychain refused access to the device key: {0}")]
    KeychainDenied(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Where the private key is stored (the OS keychain, or a fake in tests).
pub(crate) trait SecretStore {
    /// The stored key; `Ok(None)` if there is none yet.
    fn get(&self) -> Result<Option<Vec<u8>>, String>;
    fn set(&self, key: &[u8]) -> Result<(), String>;
}

struct Keychain(String);

impl SecretStore for Keychain {
    fn get(&self) -> Result<Option<Vec<u8>>, String> {
        let entry = keychain_entry(&self.0).map_err(|e| e.to_string())?;
        match entry.get_secret() {
            Ok(k) => Ok(Some(k)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn set(&self, key: &[u8]) -> Result<(), String> {
        keychain_entry(&self.0)
            .and_then(|e| e.set_secret(key))
            .map_err(|e| e.to_string())
    }
}

impl Identity {
    /// Load the identity, creating it on first run, with the key where
    /// `store` says. A key and certificate that don't belong together are
    /// replaced by a new identity (the old certificate is kept as a backup);
    /// a keychain that refuses access while a certificate exists is an
    /// error ([`IdentityError::KeychainDenied`]), never a silent new identity.
    pub fn load(dir: &Path, store: &KeyStore) -> Result<Self, IdentityError> {
        let KeyStore::Keychain { service } = store else {
            return Ok(Self::load_or_create(dir)?);
        };
        // Only macOS and Windows have a real keychain backend compiled in;
        // elsewhere the keyring crate would keep the key in memory only.
        if !cfg!(any(target_os = "macos", target_os = "windows")) {
            return Ok(Self::load_or_create(dir)?);
        }
        Self::load_with(dir, &Keychain(service.clone()))
    }

    pub(crate) fn load_with(dir: &Path, secret: &dyn SecretStore) -> Result<Self, IdentityError> {
        let (cert_path, key_path) = (dir.join(CERT_FILE), dir.join(KEY_FILE));
        let cert = std::fs::read(&cert_path).ok();
        let key_file = std::fs::read(&key_path).ok();
        // The key file, if it belongs to `cert` (left by an older build, or
        // by a fallback when the keychain couldn't store it).
        let from_file = |cert: &[u8]| -> Option<Self> {
            let id = Self::from_der(cert.to_vec(), key_file.clone()?);
            id.is_consistent().then_some(id)
        };
        match (secret.get(), cert) {
            (Ok(Some(key)), Some(cert)) => {
                let id = Self::from_der(cert.clone(), key);
                if id.is_consistent() {
                    // A leftover file from before the move: remove it.
                    // SAFE: FilePorter's own key/cert files in its app-data folder
                    let _ = std::fs::remove_file(&key_path);
                    return Ok(id);
                }
                if let Some(id) = from_file(&cert) {
                    Self::move_into_keychain(&id, secret, &key_path);
                    return Ok(id);
                }
                tracing::warn!("device key and certificate don't match; making a new identity");
                Self::regenerate(dir, Some(secret))
            }
            (Ok(None), Some(cert)) => match from_file(&cert) {
                Some(id) => {
                    Self::move_into_keychain(&id, secret, &key_path);
                    Ok(id)
                }
                None => {
                    tracing::warn!("device key missing; making a new identity");
                    Self::regenerate(dir, Some(secret))
                }
            },
            // First run (or the certificate is gone): new identity.
            (Ok(_), None) => Self::regenerate(dir, Some(secret)),
            (Err(e), Some(cert)) => match from_file(&cert) {
                // The key was kept in a file when the keychain failed before.
                Some(id) => Ok(id),
                None => {
                    tracing::warn!(error = %e, "keychain refused the device key; not replacing the identity");
                    Err(IdentityError::KeychainDenied(e))
                }
            },
            // Nothing to lose yet: keep the key in a file.
            (Err(e), None) => {
                tracing::warn!(error = %e, "keychain unavailable; keeping the device key in a file");
                Ok(Self::load_or_create(dir)?)
            }
        }
    }

    fn move_into_keychain(id: &Self, secret: &dyn SecretStore, key_path: &Path) {
        let key = id.key.secret_pkcs8_der();
        if secret.set(key).is_ok() && secret.get().ok().flatten().as_deref() == Some(key) {
            // SAFE: FilePorter's own key/cert files in its app-data folder
            let _ = std::fs::remove_file(key_path);
            tracing::info!("moved the device key into the keychain");
        }
    }

    /// Make a new identity, keeping any old certificate as a backup. The key
    /// goes to `secret` if given and it accepts it, else to a 0600 file.
    fn regenerate(dir: &Path, secret: Option<&dyn SecretStore>) -> Result<Self, IdentityError> {
        let (cert_path, key_path) = (dir.join(CERT_FILE), dir.join(KEY_FILE));
        let id = Self::generate()?;
        std::fs::create_dir_all(dir)?;
        if cert_path.exists() {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let backup = dir.join(format!("{CERT_FILE}.bak-{stamp}"));
            // SAFE: FilePorter's own key/cert files in its app-data folder
            if let Err(e) = std::fs::rename(&cert_path, &backup) {
                tracing::warn!(error = %e, "old certificate not backed up");
            }
        }
        let in_keychain = secret.is_some_and(|s| s.set(id.key.secret_pkcs8_der()).is_ok());
        if in_keychain {
            // SAFE: FilePorter's own key/cert files in its app-data folder
            let _ = std::fs::remove_file(&key_path);
        } else {
            write_private(&key_path, id.key.secret_pkcs8_der())?;
        }
        std::fs::write(&cert_path, id.cert.as_ref())?;
        Ok(id)
    }

    /// Remove the keychain entry (tests, or resetting the device identity).
    pub fn forget_keychain(service: &str) {
        if let Ok(e) = keychain_entry(service) {
            let _ = e.delete_credential();
        }
    }

    /// Load the identity from `dir` (key in a file), creating it on first
    /// run, or anew (old certificate backed up) if key and certificate
    /// don't match.
    pub fn load_or_create(dir: &Path) -> io::Result<Self> {
        let (cert_path, key_path) = (dir.join(CERT_FILE), dir.join(KEY_FILE));
        if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
            let id = Self::from_der(cert, key);
            if id.is_consistent() {
                return Ok(id);
            }
            tracing::warn!("device key and certificate don't match; making a new identity");
        }
        Self::regenerate(dir, None).map_err(|e| match e {
            IdentityError::Io(e) => e,
            other => io::Error::other(other.to_string()),
        })
    }

    /// The key belongs to the certificate (TLS can be set up with them).
    pub fn is_consistent(&self) -> bool {
        crate::tls::endpoints(self).is_ok()
    }

    pub fn generate() -> io::Result<Self> {
        let err = |e: rcgen::Error| io::Error::other(e.to_string());
        let key = rcgen::KeyPair::generate().map_err(err)?;
        let mut params =
            rcgen::CertificateParams::new(vec!["fileporter.local".to_string()]).map_err(err)?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "FilePorter device");
        // Identity, not a CA: validity is long because pinning, not expiry,
        // is what makes it trustworthy.
        params.not_before = rcgen::date_time_ymd(2024, 1, 1);
        params.not_after = rcgen::date_time_ymd(2124, 1, 1);
        let cert = params.self_signed(&key).map_err(err)?;
        Ok(Self::from_der(cert.der().to_vec(), key.serialize_der()))
    }

    fn from_der(cert: Vec<u8>, key: Vec<u8>) -> Self {
        let device_id = device_id_of(&cert);
        Self {
            cert: CertificateDer::from(cert),
            key: PrivatePkcs8KeyDer::from(key),
            device_id,
        }
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        f.sync_all()
    }
    #[cfg(not(unix))]
    std::fs::write(path, bytes)
}

/// Device ID: first 16 bytes of the BLAKE3 hash of the certificate, as hex.
pub fn device_id_of(cert_der: &[u8]) -> String {
    hex(&blake3::hash(cert_der).as_bytes()[..16])
}

/// Short fingerprint for the device details panel: "3F9A 1C2B 77E0 4D11".
pub fn fingerprint_of(device_id: &str) -> String {
    device_id
        .chars()
        .take(16)
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|c| c.iter().collect::<String>().to_uppercase())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses the real OS keychain; run by hand:
    /// `cargo test -p fp-net keychain -- --ignored`.
    #[test]
    #[ignore]
    fn keychain_store_migrates_and_reloads() {
        let d = tempfile::tempdir().unwrap();
        let service = format!("FilePorter test {}", std::process::id());
        let ks = KeyStore::Keychain {
            service: service.clone(),
        };
        // An identity created before the keychain was used.
        let old = Identity::load_or_create(d.path()).unwrap();
        assert!(d.path().join(KEY_FILE).exists());
        let moved = Identity::load(d.path(), &ks).unwrap();
        assert_eq!(
            moved.device_id, old.device_id,
            "same identity after the move"
        );
        assert!(
            !d.path().join(KEY_FILE).exists(),
            "key file removed once in the keychain"
        );
        let again = Identity::load(d.path(), &ks).unwrap();
        assert_eq!(again.device_id, old.device_id);
        assert_eq!(again.key.secret_pkcs8_der(), old.key.secret_pkcs8_der());
        Identity::forget_keychain(&service);
    }

    #[test]
    fn created_once_then_reloaded_with_private_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let a = Identity::load_or_create(dir.path()).unwrap();
        let b = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(a.device_id, b.device_id);
        assert_eq!(a.device_id.len(), 32);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(KEY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert_ne!(Identity::generate().unwrap().device_id, a.device_id);
    }

    /// A fake keychain: `Err` = the user clicked Deny.
    struct Fake(std::cell::RefCell<Result<Option<Vec<u8>>, String>>);

    impl SecretStore for Fake {
        fn get(&self) -> Result<Option<Vec<u8>>, String> {
            self.0.borrow().clone()
        }
        fn set(&self, key: &[u8]) -> Result<(), String> {
            let mut v = self.0.borrow_mut();
            if v.is_err() {
                return Err("denied".into());
            }
            *v = Ok(Some(key.to_vec()));
            Ok(())
        }
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn keychain_denial_never_replaces_the_identity() {
        let d = tempfile::tempdir().unwrap();
        let kc = Fake(std::cell::RefCell::new(Ok(None)));
        let first = Identity::load_with(d.path(), &kc).unwrap();
        assert!(!d.path().join(KEY_FILE).exists(), "key in the keychain");
        let cert_before = std::fs::read(d.path().join(CERT_FILE)).unwrap();

        // The user clicks Deny on the next launch.
        let saved = kc.0.replace(Err("User canceled the operation.".into()));
        let err = Identity::load_with(d.path(), &kc)
            .err()
            .expect("an error, not a new identity");
        assert!(matches!(err, IdentityError::KeychainDenied(_)), "{err}");
        assert_eq!(
            std::fs::read(d.path().join(CERT_FILE)).unwrap(),
            cert_before,
            "certificate untouched"
        );
        assert_eq!(files_in(d.path()), [CERT_FILE]);

        // Allowed again: the same identity, pairings intact.
        let _ = kc.0.replace(saved);
        let again = Identity::load_with(d.path(), &kc).unwrap();
        assert_eq!(again.device_id, first.device_id);
    }

    #[test]
    fn mismatched_key_and_certificate_regenerate_with_a_backup() {
        // What an older build left behind after a Deny: the keychain's old
        // key with a newer certificate. Used to panic on every launch.
        let d = tempfile::tempdir().unwrap();
        let old = Identity::generate().unwrap();
        let newer = Identity::generate().unwrap();
        std::fs::write(d.path().join(CERT_FILE), newer.cert.as_ref()).unwrap();
        let kc = Fake(std::cell::RefCell::new(Ok(Some(
            old.key.secret_pkcs8_der().to_vec(),
        ))));
        let id = Identity::load_with(d.path(), &kc).unwrap();
        assert!(id.is_consistent());
        assert!(crate::tls::endpoints(&id).is_ok());
        assert_ne!(id.device_id, newer.device_id);
        assert!(
            files_in(d.path())
                .iter()
                .any(|f| f.starts_with("identity-cert.der.bak-")),
            "old certificate kept: {:?}",
            files_in(d.path())
        );
        // Stable from then on.
        assert_eq!(
            Identity::load_with(d.path(), &kc).unwrap().device_id,
            id.device_id
        );

        // The same with the key in a file.
        let f = tempfile::tempdir().unwrap();
        std::fs::write(f.path().join(CERT_FILE), newer.cert.as_ref()).unwrap();
        write_private(&f.path().join(KEY_FILE), old.key.secret_pkcs8_der()).unwrap();
        let id = Identity::load_or_create(f.path()).unwrap();
        assert!(id.is_consistent());
        assert_eq!(
            Identity::load_or_create(f.path()).unwrap().device_id,
            id.device_id
        );
        // A key file from an earlier keychain fallback still works when the
        // keychain refuses.
        let denied = Fake(std::cell::RefCell::new(Err("denied".into())));
        assert_eq!(
            Identity::load_with(f.path(), &denied).unwrap().device_id,
            id.device_id
        );
    }

    #[test]
    fn mismatched_identity_is_detected() {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        assert!(a.is_consistent());
        let mixed = Identity::from_der(a.cert.to_vec(), b.key.secret_pkcs8_der().to_vec());
        assert!(!mixed.is_consistent());
        assert!(
            crate::tls::endpoints(&mixed).is_err(),
            "an error, not a panic"
        );
    }

    #[test]
    fn fingerprint_format() {
        assert_eq!(
            fingerprint_of("3f9a1c2b77e04d11ffff"),
            "3F9A 1C2B 77E0 4D11"
        );
    }
}
