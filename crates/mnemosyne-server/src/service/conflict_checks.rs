//! Conflict checks after the fact: an entry written by a person or agent
//! reaches the inbox at once, marked `conflict_check: pending`, and this
//! worker asks the chat model afterwards whether it contradicts or adds to
//! an existing entry. The mark lives in the entry, so checks interrupted by
//! a restart run when the worker starts.

use std::sync::Arc;
use std::time::Duration;

use mnemosyne_ingest::inbox::{INBOX_FOLDER, keys};

use super::MnemosyneService;
use crate::error::ServerError;

/// An idle checker looks for pending marks at least this often.
const IDLE_CHECK: Duration = Duration::from_secs(600);

impl MnemosyneService {
    /// Runs every pending conflict check, space by space. Returns how many
    /// proposals were checked. A failed check keeps its mark for next time.
    pub async fn run_pending_conflict_checks(&self) -> Result<usize, ServerError> {
        let mut checked = 0;
        let runtime = self.runtime();
        for (space_id, repository) in &runtime.spaces {
            let pending: Vec<_> = repository
                .read_all_entries()?
                .into_iter()
                .filter(|(path, document)| {
                    path.as_str().starts_with(INBOX_FOLDER)
                        && document
                            .frontmatter
                            .extra
                            .contains_key(keys::CONFLICT_CHECK)
                })
                .map(|(path, _)| path)
                .collect();
            let target = self.space_target(space_id, repository);
            for path in pending {
                match self.pipeline.check_conflicts(&target, &path).await {
                    Ok(Some(_)) => checked += 1,
                    Ok(None) => {}
                    Err(error) => eprintln!("conflict check of {space_id}/{path}: {error}"),
                }
            }
        }
        Ok(checked)
    }
}

/// Runs conflict checks until the task is dropped, waking when a proposal
/// is written for later checking.
pub async fn run_conflict_checker(service: Arc<MnemosyneService>) {
    loop {
        if let Err(error) = service.run_pending_conflict_checks().await {
            eprintln!("conflict checker: {error}");
        }
        tokio::select! {
            () = service.conflict_checks.notified() => {}
            () = tokio::time::sleep(IDLE_CHECK) => {}
        }
    }
}
