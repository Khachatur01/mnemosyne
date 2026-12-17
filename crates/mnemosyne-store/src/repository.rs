use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use git2::{IndexAddOption, Oid, Repository, Signature};
use mnemosyne_core::LifecycleStatus;
use mnemosyne_okf::{Document, OkfError};

use crate::entry_path::EntryPath;
use crate::error::StoreError;
use crate::forget::{ForgetReport, hard_forget_in_repository};

pub(crate) const ROOT_INDEX: &str = "index.md";

/// Who git records as the author of the service's commits.
#[derive(Debug, Clone)]
pub struct Committer {
    pub name: String,
    pub email: String,
}

impl Default for Committer {
    fn default() -> Self {
        Self {
            name: "mnemosyne".to_owned(),
            email: "mnemosyne@localhost".to_owned(),
        }
    }
}

/// One change inside a logical multi-entry commit.
#[derive(Debug, Clone)]
pub enum BatchOperation {
    Write { path: EntryPath, document: Document },
    Remove { path: EntryPath },
}

/// The vault's git repository. All writes go through the internal lock, so
/// commits are made one at a time.
pub struct Vault {
    root: PathBuf,
    committer: Committer,
    repository: Mutex<Repository>,
}

impl Vault {
    /// Opens the repository at `root`, creating it (with a root `index.md`,
    /// which OKF requires) if the directory is empty or missing.
    pub fn init_or_open(root: &Path, committer: Committer) -> Result<Self, StoreError> {
        fs::create_dir_all(root)?;
        let repository = match Repository::open(root) {
            Ok(repository) => repository,
            Err(_) => Repository::init(root)?,
        };
        let vault = Self {
            root: root.to_owned(),
            committer,
            repository: Mutex::new(repository),
        };
        if !root.join(ROOT_INDEX).exists() {
            fs::write(
                root.join(ROOT_INDEX),
                "---\ntitle: Knowledge vault\n---\n# Knowledge vault\n",
            )?;
            vault.commit_all("Create the vault index")?;
        }
        Ok(vault)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn read(&self, path: &EntryPath) -> Result<Document, StoreError> {
        let _guard = self.repository.lock().expect("repository lock poisoned");
        self.read_unlocked(path)
    }

    /// Writes (creating or replacing) an entry and commits it. Returns the
    /// commit id, or `None` when the file already had exactly this content.
    pub fn write(
        &self,
        path: &EntryPath,
        document: &Document,
        message: &str,
    ) -> Result<Option<Oid>, StoreError> {
        let guard = self.repository.lock().expect("repository lock poisoned");
        self.write_file(path, &document.render()?)?;
        self.commit_all_locked(&guard, message)
    }

    /// Applies multiple writes/removals as a single atomic git commit.
    pub fn apply_batch(
        &self,
        operations: &[BatchOperation],
        message: &str,
    ) -> Result<Option<Oid>, StoreError> {
        if operations.is_empty() {
            return Ok(None);
        }
        // Render all documents up front so a serialization error never leaves partial writes.
        let mut rendered_writes = Vec::new();
        for operation in operations {
            match operation {
                BatchOperation::Write { path, document } => {
                    rendered_writes.push(Some((path, document.render()?)));
                }
                BatchOperation::Remove { path } => {
                    if path.as_str() == ROOT_INDEX {
                        return Err(StoreError::InvalidPath(
                            path.to_string(),
                            "the root index cannot be removed",
                        ));
                    }
                    rendered_writes.push(None);
                }
            }
        }

        let guard = self.repository.lock().expect("repository lock poisoned");
        for (operation, rendered) in operations.iter().zip(rendered_writes) {
            match (operation, rendered) {
                (_, Some((path, content))) => self.write_file(path, &content)?,
                (BatchOperation::Remove { path }, None) => {
                    let full_path = self.root.join(path.to_path_buf());
                    if full_path.exists() {
                        fs::remove_file(&full_path)?;
                    }
                    self.remove_empty_folders(&full_path);
                }
                _ => unreachable!("zipped with matching operations"),
            }
        }
        self.commit_all_locked(&guard, message)
    }

    /// Removes the folders a removed file leaves empty, up to the vault root:
    /// git keeps no empty folders, and tools that show the files (Obsidian)
    /// would show them. A folder that cannot go stays.
    fn remove_empty_folders(&self, removed_file: &Path) {
        let mut folder = removed_file.parent();
        while let Some(current) = folder {
            if current == self.root || !current.starts_with(&self.root) {
                break;
            }
            if fs::remove_dir(current).is_err() {
                break;
            }
            folder = current.parent();
        }
    }

    /// Moves an entry under `archive/`, marking it `archived`, in one commit.
    pub fn archive(&self, path: &EntryPath, message: &str) -> Result<Option<Oid>, StoreError> {
        let target = path.archived()?;
        if target == *path {
            return Err(StoreError::InvalidPath(
                path.to_string(),
                "entry is already under archive/",
            ));
        }
        let guard = self.repository.lock().expect("repository lock poisoned");
        let mut document = self.read_unlocked(path)?;
        // An entry archived before under the same name keeps its place.
        let mut target = target;
        let stem = target
            .as_str()
            .strip_suffix(".md")
            .unwrap_or(target.as_str())
            .to_owned();
        let mut number = 1;
        while self.root.join(target.to_path_buf()).exists() {
            number += 1;
            target = EntryPath::new(&format!("{stem}-{number}.md"))?;
        }
        document.frontmatter.status = Some(LifecycleStatus::Archived.to_string());
        self.write_file(&target, &document.render()?)?;
        fs::remove_file(self.root.join(path.to_path_buf()))?;
        self.commit_all_locked(&guard, message)
    }

    /// Permanently erases an entry (and its `archive/` counterpart) from the
    /// working tree, git commit history, reflogs and object database.
    pub fn hard_forget(&self, path: &EntryPath) -> Result<ForgetReport, StoreError> {
        let mut guard = self.repository.lock().expect("repository lock poisoned");
        let report = hard_forget_in_repository(&self.root, &guard, path)?;
        *guard = Repository::open(&self.root)?;
        Ok(report)
    }

    /// Every Markdown file path in the vault, excluding the root index, sorted.
    pub fn list(&self) -> Result<Vec<EntryPath>, StoreError> {
        let _guard = self.repository.lock().expect("repository lock poisoned");
        self.list_unlocked()
    }

    /// Reads every valid OKF entry in the vault, permissively skipping
    /// non-entry Markdown files (such as a `README.md` with no `type`).
    pub fn read_all_entries(&self) -> Result<Vec<(EntryPath, Document)>, StoreError> {
        let _guard = self.repository.lock().expect("repository lock poisoned");
        let mut entries = Vec::new();
        for path in self.list_unlocked()? {
            match self.read_unlocked(&path) {
                Ok(document) => entries.push((path, document)),
                Err(StoreError::Okf(OkfError::MissingFrontmatter | OkfError::MissingType)) => {
                    continue;
                }
                Err(other) => return Err(other),
            }
        }
        Ok(entries)
    }

    /// Commit messages, newest first.
    pub fn history(&self) -> Result<Vec<String>, StoreError> {
        let repository = self.repository.lock().expect("repository lock poisoned");
        let mut walk = repository.revwalk()?;
        walk.push_head()?;
        let mut messages = Vec::new();
        for oid in walk {
            let commit = repository.find_commit(oid?)?;
            messages.push(commit.message().unwrap_or_default().to_owned());
        }
        Ok(messages)
    }

    /// Current `HEAD` commit hex string, useful for index watermark tracking.
    pub fn head_revision(&self) -> Result<String, StoreError> {
        let repository = self.repository.lock().expect("repository lock poisoned");
        let commit = repository.head()?.peel_to_commit()?;
        Ok(commit.id().to_string())
    }

    fn read_unlocked(&self, path: &EntryPath) -> Result<Document, StoreError> {
        let text = match fs::read_to_string(self.root.join(path.to_path_buf())) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound(path.to_string()));
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Document::parse(&text)?)
    }

    fn list_unlocked(&self) -> Result<Vec<EntryPath>, StoreError> {
        let mut found = Vec::new();
        collect_markdown(&self.root, &self.root, &mut found)?;
        found.retain(|path| path.as_str() != ROOT_INDEX);
        found.sort();
        Ok(found)
    }

    /// Writes through a temporary file in the same folder and renames it, so
    /// a crash never leaves a half-written entry.
    fn write_file(&self, path: &EntryPath, content: &str) -> Result<(), StoreError> {
        let destination = self.root.join(path.to_path_buf());
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = destination.with_extension("md.tmp");
        fs::write(&temporary, content)?;
        fs::rename(&temporary, &destination)?;
        Ok(())
    }

    fn commit_all(&self, message: &str) -> Result<(), StoreError> {
        let guard = self.repository.lock().expect("repository lock poisoned");
        self.commit_all_locked(&guard, message)?;
        Ok(())
    }

    fn commit_all_locked(
        &self,
        repository: &Repository,
        message: &str,
    ) -> Result<Option<Oid>, StoreError> {
        let mut index = repository.index()?;
        index.add_all(["*"].iter(), IndexAddOption::DEFAULT, None)?;
        index.update_all(["*"].iter(), None)?;
        index.write()?;
        let tree_id = index.write_tree()?;
        let parent = match repository.head() {
            Ok(head) => Some(head.peel_to_commit()?),
            Err(_) => None,
        };
        if parent
            .as_ref()
            .is_some_and(|commit| commit.tree_id() == tree_id)
        {
            return Ok(None);
        }
        let tree = repository.find_tree(tree_id)?;
        let signature = Signature::now(&self.committer.name, &self.committer.email)?;
        let parents: Vec<&git2::Commit<'_>> = parent.iter().collect();
        let commit_id = repository.commit(
            Some("HEAD"),
            &signature,
            &signature,
            message,
            &tree,
            &parents,
        )?;
        Ok(Some(commit_id))
    }
}

fn collect_markdown(
    root: &Path,
    directory: &Path,
    found: &mut Vec<EntryPath>,
) -> Result<(), StoreError> {
    for item in fs::read_dir(directory)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = item.path();
        if item.file_type()?.is_dir() {
            collect_markdown(root, &path, found)?;
        } else if name.ends_with(".md") {
            let relative = path.strip_prefix(root).expect("path is under the root");
            let text = relative.to_string_lossy().replace('\\', "/");
            found.push(EntryPath::new(&text)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use mnemosyne_okf::Frontmatter;

    use super::*;

    fn open_vault() -> (tempfile::TempDir, Vault) {
        let directory = tempfile::tempdir().unwrap();
        let vault =
            Vault::init_or_open(&directory.path().join("vault"), Committer::default()).unwrap();
        (directory, vault)
    }

    fn sample(title: &str) -> Document {
        let mut frontmatter = Frontmatter::new("note");
        frontmatter.title = Some(title.to_owned());
        frontmatter.status = Some("active".to_owned());
        Document::new(frontmatter, "Body text.\n")
    }

    #[test]
    fn a_new_vault_has_an_index_and_one_commit() {
        let (_directory, vault) = open_vault();
        assert!(vault.root().join("index.md").exists());
        assert_eq!(vault.history().unwrap().len(), 1);
    }

    #[test]
    fn written_entries_can_be_read_back_and_listed() {
        let (_directory, vault) = open_vault();
        let path = EntryPath::new("people/sam.md").unwrap();
        vault.write(&path, &sample("Sam"), "Add Sam").unwrap();
        assert_eq!(vault.read(&path).unwrap(), sample("Sam"));
        assert_eq!(vault.list().unwrap(), [path]);
        assert_eq!(vault.history().unwrap()[0], "Add Sam");
    }

    #[test]
    fn rewriting_identical_content_makes_no_commit() {
        let (_directory, vault) = open_vault();
        let path = EntryPath::new("a.md").unwrap();
        assert!(vault.write(&path, &sample("A"), "first").unwrap().is_some());
        assert!(vault.write(&path, &sample("A"), "again").unwrap().is_none());
        assert_eq!(vault.history().unwrap().len(), 2);
    }

    #[test]
    fn archiving_moves_the_entry_and_marks_it() {
        let (_directory, vault) = open_vault();
        let path = EntryPath::new("a.md").unwrap();
        vault.write(&path, &sample("A"), "add").unwrap();
        vault.archive(&path, "archive a").unwrap();
        assert!(matches!(vault.read(&path), Err(StoreError::NotFound(_))));
        let archived = vault.read(&path.archived().unwrap()).unwrap();
        assert_eq!(archived.frontmatter.status.as_deref(), Some("archived"));
    }

    #[test]
    fn batch_operations_produce_a_single_commit() {
        let (_directory, vault) = open_vault();
        let sam = EntryPath::new("people/sam.md").unwrap();
        let atlas = EntryPath::new("projects/atlas.md").unwrap();
        vault
            .apply_batch(
                &[
                    BatchOperation::Write {
                        path: sam.clone(),
                        document: sample("Sam"),
                    },
                    BatchOperation::Write {
                        path: atlas.clone(),
                        document: sample("Atlas"),
                    },
                ],
                "Promote inbox batch",
            )
            .unwrap();
        assert_eq!(vault.history().unwrap().len(), 2);
        assert_eq!(vault.list().unwrap(), [sam, atlas]);
    }

    #[test]
    fn read_all_entries_skips_plain_markdown_files() {
        let (_directory, vault) = open_vault();
        let valid = EntryPath::new("concepts/okf.md").unwrap();
        vault.write(&valid, &sample("OKF"), "Add concept").unwrap();
        fs::write(
            vault.root().join("README.md"),
            "# Human notes without frontmatter\n",
        )
        .unwrap();

        let entries = vault.read_all_entries().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, valid);
    }

    #[test]
    fn hard_forget_erases_entry_from_history_archive_and_git_objects() {
        let (_directory, vault) = open_vault();
        let secret_phrase = "SUPER-SECRET-PASSPHRASE-99412";
        let secret_path = EntryPath::new("sensitive/credentials.md").unwrap();
        let sibling_path = EntryPath::new("people/sam.md").unwrap();

        let mut secret_doc = sample("Credentials");
        secret_doc.body = format!("Never leak {secret_phrase} anywhere.\n");

        // 1. Standalone commit adding secret.
        vault
            .write(&secret_path, &secret_doc, "Add sensitive/credentials.md")
            .unwrap();
        // 2. Standalone commit adding a sibling entry.
        vault
            .write(&sibling_path, &sample("Sam"), "Add people/sam.md")
            .unwrap();
        // 3. Shared batch commit touching BOTH the secret and another entry.
        let mut updated_secret = secret_doc.clone();
        updated_secret.body = format!("Rotated {secret_phrase} v2.\n");
        let project_path = EntryPath::new("projects/atlas.md").unwrap();
        vault
            .apply_batch(
                &[
                    BatchOperation::Write {
                        path: secret_path.clone(),
                        document: updated_secret,
                    },
                    BatchOperation::Write {
                        path: project_path.clone(),
                        document: sample("Atlas"),
                    },
                ],
                "Batch update sensitive/credentials.md and projects/atlas.md",
            )
            .unwrap();
        // 4. Archive the secret entry (moves it to archive/sensitive/credentials.md).
        vault
            .archive(&secret_path, "Archive sensitive/credentials.md")
            .unwrap();

        // Force a git packfile beforehand so we prove packed objects are purged too.
        {
            let repo = Repository::open(vault.root()).unwrap();
            let mut walk = repo.revwalk().unwrap();
            walk.push_head().unwrap();
            let mut packbuilder = repo.packbuilder().unwrap();
            packbuilder.insert_walk(&mut walk).unwrap();
            packbuilder
                .write(&repo.path().join("objects/pack"), 0)
                .unwrap();
        }

        let report = vault.hard_forget(&secret_path).unwrap();
        assert_eq!(report.commits_elided, 2); // commit 1 (add) and commit 4 (archive)
        assert_eq!(report.commits_rewritten, 2); // commit 2 (Sam) and commit 3 (batch)
        assert_eq!(report.trees_cleaned, 4); // commits 1..=4 all held the file in their snapshot trees

        // Working tree and active/archived reads are gone; siblings remain.
        assert!(matches!(
            vault.read(&secret_path),
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            vault.read(&secret_path.archived().unwrap()),
            Err(StoreError::NotFound(_))
        ));
        assert_eq!(vault.read(&sibling_path).unwrap(), sample("Sam"));
        assert_eq!(vault.read(&project_path).unwrap(), sample("Atlas"));

        // Commit history no longer mentions the forgotten path.
        let history = vault.history().unwrap();
        assert_eq!(history.len(), 3); // root index + Sam + redacted batch commit
        for message in &history {
            assert!(
                !message.contains("credentials.md"),
                "history leaked path in `{message}`"
            );
        }

        // Inspect EVERY object physically present in the git ODB (loose or packed).
        let reopened = Repository::open(vault.root()).unwrap();
        let odb = reopened.odb().unwrap();
        let mut inspected_objects = 0usize;
        odb.foreach(|oid| {
            let object = odb.read(*oid).unwrap();
            let text = String::from_utf8_lossy(object.data());
            assert!(
                !text.contains(secret_phrase),
                "git object {oid} still contains forgotten secret"
            );
            assert!(
                !text.contains("credentials.md"),
                "git object {oid} still mentions forgotten filename"
            );
            inspected_objects += 1;
            true
        })
        .unwrap();
        assert!(inspected_objects > 0);
        assert!(!reopened.path().join("logs").exists());
    }

    #[test]
    fn reading_a_missing_entry_is_not_found() {
        let (_directory, vault) = open_vault();
        let path = EntryPath::new("nope.md").unwrap();
        assert!(matches!(vault.read(&path), Err(StoreError::NotFound(_))));
    }

    #[test]
    fn reopening_keeps_the_history() {
        let (directory, vault) = open_vault();
        let path = EntryPath::new("a.md").unwrap();
        vault.write(&path, &sample("A"), "add").unwrap();
        let root = vault.root().to_owned();
        drop(vault);
        let reopened = Vault::init_or_open(&root, Committer::default()).unwrap();
        assert_eq!(reopened.history().unwrap().len(), 2);
        drop(directory);
    }
}
