use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::error::StoreError;

/// A location of an entry inside the vault: relative, `/`-separated, ending in
/// `.md`, with no `..`, no empty segments, no hidden components and no escape
/// from the vault.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "String", into = "String")]
pub struct EntryPath(String);

impl EntryPath {
    pub fn new(text: &str) -> Result<Self, StoreError> {
        let invalid = |reason| StoreError::InvalidPath(text.to_owned(), reason);
        if !text.ends_with(".md") {
            return Err(invalid("must end in .md"));
        }
        if text.contains('\\') || text.contains('\0') || text.contains("//") {
            return Err(invalid("contains a forbidden character or empty segment"));
        }
        let mut component_count = 0usize;
        for component in Path::new(text).components() {
            match component {
                Component::Normal(name) => {
                    let name_text = name.to_string_lossy();
                    if name_text.starts_with('.') {
                        return Err(invalid("hidden components are not allowed"));
                    }
                    component_count += 1;
                }
                _ => return Err(invalid("must be relative with no `.` or `..`")),
            }
        }
        if component_count == 0 {
            return Err(invalid("must contain at least one path component"));
        }
        Ok(Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }

    pub fn to_path_buf(&self) -> PathBuf {
        PathBuf::from(&self.0)
    }

    /// The same entry under the `archive/` folder.
    pub fn archived(&self) -> Result<Self, StoreError> {
        if self.0.starts_with("archive/") {
            Ok(self.clone())
        } else {
            Self::new(&format!("archive/{}", self.0))
        }
    }

    /// If this path is inside `archive/`, returns its active counterpart.
    pub fn unarchived(&self) -> Option<Self> {
        self.0
            .strip_prefix("archive/")
            .and_then(|rest| Self::new(rest).ok())
    }
}

impl TryFrom<String> for EntryPath {
    type Error = StoreError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<EntryPath> for String {
    fn from(path: EntryPath) -> Self {
        path.0
    }
}

impl fmt::Display for EntryPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn accepts_nested_markdown_paths() {
        let path = EntryPath::new("people/sam.md").unwrap();
        assert_eq!(path.archived().unwrap().as_str(), "archive/people/sam.md");
        assert_eq!(path.archived().unwrap().unarchived(), Some(path));
    }

    #[test]
    fn rejects_escapes_and_oddities() {
        for bad in [
            "../outside.md",
            "/etc/passwd.md",
            "a/../b.md",
            "./a.md",
            "a//b.md",
            ".git/config.md",
            ".md",
            "notes.txt",
            "a\\b.md",
            "",
        ] {
            assert!(EntryPath::new(bad).is_err(), "{bad} should be rejected");
        }
    }

    proptest! {
        #[test]
        fn accepted_paths_never_escape_the_vault_root(candidate in "\\PC{0,80}") {
            if let Ok(entry_path) = EntryPath::new(&candidate) {
                let root = Path::new("/vault/root");
                let joined = root.join(entry_path.to_path_buf());
                prop_assert!(joined.starts_with(root));
                for segment in entry_path.segments() {
                    prop_assert!(!segment.is_empty());
                    prop_assert!(!segment.starts_with('.'));
                    prop_assert_ne!(segment, "..");
                }
            }
        }
    }
}
