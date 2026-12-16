//! The owner token: one secret, kept in `<state-dir>/admin.token`, that every
//! client presents (CLI, web, MCP, chat bots). Whoever holds it may do
//! everything; there is no other access.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::error::ServerError;

/// The token's hash; the secret itself is only in the file.
pub(crate) struct OwnerToken {
    hash: [u8; 32],
}

impl OwnerToken {
    /// The token in `path`, or a new one written there (mode 0640) when the
    /// file is missing or empty. Returns whether it was written.
    pub(crate) fn load_or_create(path: &Path) -> Result<(Self, bool), ServerError> {
        match std::fs::read_to_string(path) {
            Ok(secret) if !secret.trim().is_empty() => Ok((Self::of(secret.trim()), false)),
            Ok(_) => Ok((Self::write(path, &generate_secret()?)?, true)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok((Self::write(path, &generate_secret()?)?, true))
            }
            Err(error) => Err(ServerError::Config(format!(
                "cannot read the owner token at `{}`: {error}",
                path.display()
            ))),
        }
    }

    /// Writes `secret` to `path`, replacing what is there, readable by the
    /// owner and group only.
    pub(crate) fn write(path: &Path, secret: &str) -> Result<Self, ServerError> {
        let temporary = path.with_extension("token.tmp");
        let write = || -> std::io::Result<()> {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            let _ = std::fs::remove_file(&temporary);
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o640)
                .open(&temporary)?;
            writeln!(file, "{secret}")?;
            file.sync_all()?;
            // Explicitly, as the service umask would drop the group bit.
            std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o640))?;
            std::fs::rename(&temporary, path)
        };
        write().map_err(|error| {
            ServerError::Config(format!(
                "cannot write the owner token to `{}`: {error}",
                path.display()
            ))
        })?;
        Ok(Self::of(secret))
    }

    fn of(secret: &str) -> Self {
        Self {
            hash: Sha256::digest(secret.as_bytes()).into(),
        }
    }

    /// Accepts the owner token and nothing else.
    pub(crate) fn check(&self, raw_token: Option<&str>) -> Result<(), ServerError> {
        let Some(raw_token) = raw_token.map(str::trim).filter(|token| !token.is_empty()) else {
            return Err(ServerError::Unauthenticated(
                "send the owner token as `Authorization: Bearer <token>`".to_owned(),
            ));
        };
        let offered: [u8; 32] = Sha256::digest(raw_token.as_bytes()).into();
        // Compares hashes in full, so timing tells nothing about the token.
        let difference = offered
            .iter()
            .zip(self.hash)
            .fold(0u8, |difference, (left, right)| difference | (left ^ right));
        if difference == 0 {
            Ok(())
        } else {
            Err(ServerError::Unauthenticated(
                "this is not the owner token".to_owned(),
            ))
        }
    }
}

/// A fresh secret: `mnem_` and 64 hex digits.
pub(crate) fn generate_secret() -> Result<String, ServerError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| ServerError::Config(format!("cannot generate a token: {error}")))?;
    Ok(format!(
        "mnem_{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_is_kept_and_only_it_passes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("admin.token");
        let (token, written) = OwnerToken::load_or_create(&path).unwrap();
        assert!(written);
        let secret = std::fs::read_to_string(&path).unwrap();
        assert!(secret.starts_with("mnem_"));
        assert!(token.check(Some(secret.trim())).is_ok());
        assert!(token.check(Some("mnem_wrong")).is_err());
        assert!(token.check(None).is_err());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);

        let (again, written) = OwnerToken::load_or_create(&path).unwrap();
        assert!(!written, "an existing token is kept");
        assert!(again.check(Some(secret.trim())).is_ok());
    }
}
