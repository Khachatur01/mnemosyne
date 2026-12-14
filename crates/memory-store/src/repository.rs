use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use git2::{IndexAddOption, Oid, Repository, Signature};
use memory_core::LifecycleStatus;
use memory_okf::Document;

use crate::entry_path::EntryPath;
use crate::error::StoreError;

const ROOT_INDEX: &str = "index.md";

/// Who git records as the author of the service's commits.
#[derive(Debug, Clone)]
pub struct Committer {
    pub name: String,
    pub email: String,
}

impl Default for Committer {
    fn default() -> Self {
        Self {
            name: "memory-service".to_owned(),
            email: "memory@localhost".to_owned(),
        }
    }
}

/// One space's repository. All writes go through the internal lock, so
/// commits are made one at a time.
pub struct SpaceRepository {
    root: PathBuf,
    committer: Committer,
    repository: Mutex<Repository>,
}

impl SpaceRepository {
    /// Opens the repository at `root`, creating it (with a root `index.md`,
    /// which OKF requires) if the directory is empty or missing.
    pub fn init_or_open(root: &Path, committer: Committer) -> Result<Self, StoreError> {
        fs::create_dir_all(root)?;
        let repository = match Repository::open(root) {
            Ok(repository) => repository,
            Err(_) => Repository::init(root)?,
        };
        let space = Self {
            root: root.to_owned(),
            committer,
            repository: Mutex::new(repository),
        };
        if !root.join(ROOT_INDEX).exists() {
            fs::write(
                root.join(ROOT_INDEX),
                "---\ntitle: Knowledge space\n---\n# Knowledge space\n",
            )?;
            space.commit_all("Create the space index")?;
        }
        Ok(space)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn read(&self, path: &EntryPath) -> Result<Document, StoreError> {
        let text = match fs::read_to_string(self.root.join(path.to_path_buf())) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound(path.to_string()));
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Document::parse(&text)?)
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

    /// Moves an entry under `archive/`, marking it `archived`, in one commit.
    pub fn archive(&self, path: &EntryPath, message: &str) -> Result<Option<Oid>, StoreError> {
        let target = path.archived()?;
        let mut document = self.read(path)?;
        if self.root.join(target.to_path_buf()).exists() {
            return Err(StoreError::AlreadyExists(target.to_string()));
        }
        document.frontmatter.status = Some(LifecycleStatus::Archived.to_string());
        let guard = self.repository.lock().expect("repository lock poisoned");
        self.write_file(&target, &document.render()?)?;
        fs::remove_file(self.root.join(path.to_path_buf()))?;
        self.commit_all_locked(&guard, message)
    }

    /// Every entry in the space, excluding the root index, sorted by path.
    pub fn list(&self) -> Result<Vec<EntryPath>, StoreError> {
        let mut found = Vec::new();
        collect_markdown(&self.root, &self.root, &mut found)?;
        found.retain(|path| path.as_str() != ROOT_INDEX);
        found.sort();
        Ok(found)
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
    use memory_okf::Frontmatter;

    use super::*;

    fn open_space() -> (tempfile::TempDir, SpaceRepository) {
        let directory = tempfile::tempdir().unwrap();
        let space =
            SpaceRepository::init_or_open(&directory.path().join("space"), Committer::default())
                .unwrap();
        (directory, space)
    }

    fn sample(title: &str) -> Document {
        let mut frontmatter = Frontmatter::new("note");
        frontmatter.title = Some(title.to_owned());
        frontmatter.status = Some("active".to_owned());
        Document::new(frontmatter, "Body text.\n")
    }

    #[test]
    fn a_new_space_has_an_index_and_one_commit() {
        let (_directory, space) = open_space();
        assert!(space.root().join("index.md").exists());
        assert_eq!(space.history().unwrap().len(), 1);
    }

    #[test]
    fn written_entries_can_be_read_back_and_listed() {
        let (_directory, space) = open_space();
        let path = EntryPath::new("people/sam.md").unwrap();
        space.write(&path, &sample("Sam"), "Add Sam").unwrap();
        assert_eq!(space.read(&path).unwrap(), sample("Sam"));
        assert_eq!(space.list().unwrap(), [path]);
        assert_eq!(space.history().unwrap()[0], "Add Sam");
    }

    #[test]
    fn rewriting_identical_content_makes_no_commit() {
        let (_directory, space) = open_space();
        let path = EntryPath::new("a.md").unwrap();
        assert!(space.write(&path, &sample("A"), "first").unwrap().is_some());
        assert!(space.write(&path, &sample("A"), "again").unwrap().is_none());
        assert_eq!(space.history().unwrap().len(), 2);
    }

    #[test]
    fn archiving_moves_the_entry_and_marks_it() {
        let (_directory, space) = open_space();
        let path = EntryPath::new("a.md").unwrap();
        space.write(&path, &sample("A"), "add").unwrap();
        space.archive(&path, "archive a").unwrap();
        assert!(matches!(space.read(&path), Err(StoreError::NotFound(_))));
        let archived = space.read(&path.archived().unwrap()).unwrap();
        assert_eq!(archived.frontmatter.status.as_deref(), Some("archived"));
    }

    #[test]
    fn reading_a_missing_entry_is_not_found() {
        let (_directory, space) = open_space();
        let path = EntryPath::new("nope.md").unwrap();
        assert!(matches!(space.read(&path), Err(StoreError::NotFound(_))));
    }

    #[test]
    fn reopening_keeps_the_history() {
        let (directory, space) = open_space();
        let path = EntryPath::new("a.md").unwrap();
        space.write(&path, &sample("A"), "add").unwrap();
        let root = space.root().to_owned();
        drop(space);
        let reopened = SpaceRepository::init_or_open(&root, Committer::default()).unwrap();
        assert_eq!(reopened.history().unwrap().len(), 2);
        drop(directory);
    }
}
