//! Secrets in the bot's state (its Telegram token, the owner token it uses
//! to reach the service, the attention push secret) are sealed with AES-256-GCM
//! under a key kept in its own file next to the state, readable by the bot's
//! user only. A copy of the state alone does not give them away.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};

use crate::state::StateError;

const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;

pub struct Sealer {
    cipher: Aes256Gcm,
}

impl Sealer {
    /// Reads the key, or makes one when there is none yet.
    pub fn load_or_create(path: &Path) -> Result<Self, StateError> {
        let io_error = |source| StateError::Io {
            path: path.to_owned(),
            source,
        };
        let key = match fs::read(path) {
            Ok(key) => key,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut key = vec![0u8; KEY_BYTES];
                getrandom::fill(&mut key).expect("the system has a source of randomness");
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)
                    .map_err(io_error)?;
                file.write_all(&key).map_err(io_error)?;
                file.sync_all().map_err(io_error)?;
                key
            }
            Err(source) => return Err(io_error(source)),
        };
        if key.len() != KEY_BYTES {
            return Err(StateError::Secret(format!(
                "the key file `{}` does not hold a key",
                path.display()
            )));
        }
        Ok(Self {
            cipher: Aes256Gcm::new_from_slice(&key).expect("a 32-byte key"),
        })
    }

    pub fn seal(&self, secret: &str) -> String {
        let mut nonce = [0u8; NONCE_BYTES];
        getrandom::fill(&mut nonce).expect("the system has a source of randomness");
        let sealed = self
            .cipher
            .encrypt(Nonce::from_slice(&nonce), secret.as_bytes())
            .expect("sealing cannot fail");
        let mut bytes = nonce.to_vec();
        bytes.extend(sealed);
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    pub fn open(&self, sealed: &str) -> Result<String, StateError> {
        let refused =
            || StateError::Secret("a sealed secret does not open with this key".to_owned());
        if !sealed.len().is_multiple_of(2) || sealed.len() < NONCE_BYTES * 2 {
            return Err(refused());
        }
        let bytes = (0..sealed.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&sealed[index..index + 2], 16))
            .collect::<Result<Vec<u8>, _>>()
            .map_err(|_| refused())?;
        let (nonce, sealed) = bytes.split_at(NONCE_BYTES);
        let plain = self
            .cipher
            .decrypt(Nonce::from_slice(nonce), sealed)
            .map_err(|_| refused())?;
        String::from_utf8(plain).map_err(|_| refused())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_open_only_with_their_key() {
        let directory = tempfile::tempdir().unwrap();
        let sealer = Sealer::load_or_create(&directory.path().join("key")).unwrap();
        let sealed = sealer.seal("123:ABC");
        assert!(!sealed.contains("ABC"));
        assert_eq!(sealer.open(&sealed).unwrap(), "123:ABC");
        assert_ne!(sealer.seal("123:ABC"), sealed, "a fresh nonce each time");
        let reloaded = Sealer::load_or_create(&directory.path().join("key")).unwrap();
        assert_eq!(reloaded.open(&sealed).unwrap(), "123:ABC");
        let other = Sealer::load_or_create(&directory.path().join("other")).unwrap();
        assert!(other.open(&sealed).is_err());
        assert!(sealer.open("zz").is_err());
    }
}
