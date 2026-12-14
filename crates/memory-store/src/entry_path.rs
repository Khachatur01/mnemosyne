use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::error::StoreError;

/// A location of an entry inside a space: relative, `/`-separated, ending in
/// `.md`, with no `..`, no hidden components and no escape from the space.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntryPath(String);

impl EntryPath {
    pub fn new(text: &str) -> Result<Self, StoreError> {
        let invalid = |reason| StoreError::InvalidPath(text.to_owned(), reason);
        if !text.ends_with(".md") {
            return Err(invalid("must end in .md"));
        }
        if text.contains('\\') || text.contains('\0') {
            return Err(invalid("contains a forbidden character"));
        }
        for component in Path::new(text).components() {
            match component {
                Component::Normal(name) => {
                    if name.to_string_lossy().starts_with('.') {
                        return Err(invalid("hidden components are not allowed"));
                    }
                }
                _ => return Err(invalid("must be relative with no `.` or `..`")),
            }
        }
        Ok(Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn to_path_buf(&self) -> PathBuf {
        PathBuf::from(&self.0)
    }

    /// The same entry under the `archive/` folder.
    pub fn archived(&self) -> Result<Self, StoreError> {
        Self::new(&format!("archive/{}", self.0))
    }
}

impl fmt::Display for EntryPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_nested_markdown_paths() {
        assert!(EntryPath::new("people/sam.md").is_ok());
    }

    #[test]
    fn rejects_escapes_and_oddities() {
        for bad in [
            "../outside.md",
            "/etc/passwd.md",
            "a/../b.md",
            "./a.md",
            ".git/config.md",
            "notes.txt",
            "a\\b.md",
            "",
        ] {
            assert!(EntryPath::new(bad).is_err(), "{bad} should be rejected");
        }
    }
}
