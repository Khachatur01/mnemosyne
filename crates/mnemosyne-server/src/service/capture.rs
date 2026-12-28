//! Channel-agnostic Capture and atomic `ChangeSet` lifecycle service methods.

use chrono::Utc;
use mnemosyne_core::{ChangeSet, ChangeSetId};
use mnemosyne_ingest::CaptureInput;

use super::MnemosyneService;
use crate::api_types::{
    CaptureRequest, CommitChangeSetRequest, DEFAULT_PAGE_SIZE, ListChangeSetsQuery,
    ListChangeSetsResponse, RejectChangeSetRequest, ResolveChangeSetRequest,
};
use crate::error::ServerError;
use crate::paging::Page;

impl MnemosyneService {
    pub async fn capture(
        &self,
        raw_token: Option<&str>,
        request: CaptureRequest,
    ) -> Result<ChangeSet, ServerError> {
        self.authenticate(raw_token)?;
        let runtime = self.runtime();
        let owner_names = if request.owner_names.is_empty() {
            runtime.settings.owner_names.clone()
        } else {
            request.owner_names.into_iter().map(String::from).collect()
        };
        let input = CaptureInput {
            source_kind: request.source_kind.to_string(),
            source_reference: request.source_reference.to_string(),
            format: request.format,
            payload: request.content.into_string().into_bytes(),
            attachment_refs: request.attachment_refs,
            captured_at: request.captured_at.unwrap_or_else(Utc::now),
            owner_names,
            instructions: runtime.settings.instructions.extraction.clone(),
            sensitive: request.sensitive.unwrap_or(false),
            auto_apply_hint: None,
        };
        Ok(self.capture_pipeline.capture(input).await?)
    }

    pub async fn list_changesets(
        &self,
        raw_token: Option<&str>,
        query: ListChangeSetsQuery,
    ) -> Result<ListChangeSetsResponse, ServerError> {
        self.authenticate(raw_token)?;
        let page = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE);
        let rows = self
            .memory
            .list_changesets(query.status, page.read_up_to(), 0)
            .await?;
        let (changesets, page) = page.cut(rows);
        Ok(ListChangeSetsResponse { changesets, page })
    }

    pub async fn get_changeset(
        &self,
        raw_token: Option<&str>,
        id: &ChangeSetId,
    ) -> Result<ChangeSet, ServerError> {
        self.authenticate(raw_token)?;
        Ok(self.memory.get_changeset(id).await?)
    }

    pub async fn resolve_changeset(
        &self,
        raw_token: Option<&str>,
        id: &ChangeSetId,
        request: ResolveChangeSetRequest,
    ) -> Result<ChangeSet, ServerError> {
        self.authenticate(raw_token)?;
        Ok(self
            .capture_pipeline
            .resolve_changeset(id, request.into_answers())
            .await?)
    }

    pub async fn commit_changeset(
        &self,
        raw_token: Option<&str>,
        id: &ChangeSetId,
        request: CommitChangeSetRequest,
    ) -> Result<ChangeSet, ServerError> {
        self.authenticate(raw_token)?;
        Ok(self
            .capture_pipeline
            .commit_changeset(id, request.edited_operations)
            .await?)
    }

    pub async fn reject_changeset(
        &self,
        raw_token: Option<&str>,
        id: &ChangeSetId,
        request: RejectChangeSetRequest,
    ) -> Result<ChangeSet, ServerError> {
        self.authenticate(raw_token)?;
        Ok(self
            .memory
            .reject_changeset(id, request.reason.as_ref().map(|line| line.as_str()))
            .await?)
    }

    pub async fn revert_changeset(
        &self,
        raw_token: Option<&str>,
        id: &ChangeSetId,
    ) -> Result<ChangeSet, ServerError> {
        self.authenticate(raw_token)?;
        Ok(self.memory.revert_changeset(id).await?)
    }
}
