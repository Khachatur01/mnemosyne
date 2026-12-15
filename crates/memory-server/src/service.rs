use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, Utc};
use memory_core::{ClaimAttribution, EntryKind, LifecycleStatus, SpaceId};
use memory_index::{IndexStorage, SearchQuery, TextEmbedder, TursoIndex};
use memory_ingest::inbox::{
    ARCHIVE_FOLDER, INBOX_FOLDER, RESERVED_KEYS, default_folder_for_type, keys,
    validate_promoted_path,
};
use memory_ingest::{
    IndexEmbedder, IngestOptions, IngestPipeline, Proposal, SourceInput, SpaceTarget,
};
use memory_llm::ModelRouter;
use memory_notify::{
    CommitmentDue, DeliveryChannel, DeliveryReport, DeliverySettings, NotificationPreference,
    NotifyStorage, PreferenceSource, TursoNotifyStore, assignee_matches, build_channels,
    deliver_pending, plan_reminder,
};
use memory_okf::{Document, Frontmatter, OkfError};
use memory_policy::{
    AuthenticatedToken, Operation, PolicyStorage, PrincipalKind, TursoPolicyStore,
};
use memory_store::{BatchOperation, EntryPath, RawArchive, SpaceRepository, StoreError};
use serde_yaml_ng::Value as YamlValue;

use crate::api_types::{
    CommitmentView, CompleteCommitmentRequest, CompleteCommitmentResponse, EntryView,
    InboxItemView, IngestRequest, IngestResponse, ListCommitmentsOptions, ListCommitmentsResponse,
    ListInboxResponse, ListRemindersResponse, NotificationPreferenceUpdate,
    NotificationPreferenceView, PreferenceOrigin, ProposalOutcome, ReviewDecision,
    ReviewInboxRequest, ReviewInboxResponse, SearchHitView, SearchRequest, SearchResponse,
    WriteInboxRequest, WriteInboxResponse,
};
use crate::config::ServerConfig;
use crate::error::ServerError;

const DEFAULT_SEARCH_LIMIT: usize = 20;
const MAX_SEARCH_LIMIT: usize = 200;
const DEFAULT_REMINDER_LIMIT: usize = 50;
const MAX_REMINDER_LIMIT: usize = 500;

/// Per-space settings that shape ingestion.
#[derive(Debug, Clone, Default)]
pub struct SpaceProfile {
    pub sensitive: bool,
    pub owner_names: Vec<String>,
}

/// Core access-controlled operations shared by REST endpoints and MCP tools.
pub struct MemoryService {
    spaces: BTreeMap<SpaceId, Arc<SpaceRepository>>,
    profiles: BTreeMap<SpaceId, SpaceProfile>,
    configured_space_ids: Vec<SpaceId>,
    index: Arc<dyn IndexStorage>,
    policy: Arc<dyn PolicyStorage>,
    embedder: Option<Arc<dyn TextEmbedder>>,
    pipeline: IngestPipeline,
    notify: Option<NotifyRuntime>,
}

/// Reminder state and delivery, present when `[notify] db_path` is set.
struct NotifyRuntime {
    store: Arc<dyn NotifyStorage>,
    channels: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    settings: DeliverySettings,
    tick_period: std::time::Duration,
}

/// What one scheduler tick did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReminderTickReport {
    /// Reminders recorded for the first time on this tick.
    pub new_reminders: usize,
    pub delivery: DeliveryReport,
}

impl MemoryService {
    pub async fn from_config(config: &ServerConfig) -> Result<Self, ServerError> {
        let router = ModelRouter::from_config(&config.llm)
            .map_err(|error| ServerError::Config(error.to_string()))?;
        Self::from_config_with_models(config, router).await
    }

    /// Like [`Self::from_config`], with the models supplied by the caller
    /// instead of built from `[llm]` (tests, embedded use).
    pub async fn from_config_with_models(
        config: &ServerConfig,
        router: ModelRouter,
    ) -> Result<Self, ServerError> {
        Self::from_config_with_channels(config, router, BTreeMap::new()).await
    }

    /// Like [`Self::from_config_with_models`]; `channels` replace configured
    /// delivery channels of the same name (tests, custom channels).
    pub async fn from_config_with_channels(
        config: &ServerConfig,
        router: ModelRouter,
        channels: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    ) -> Result<Self, ServerError> {
        config.validate()?;

        let policy_store = TursoPolicyStore::open(&config.policy_db_path).await?;
        policy_store.migrate().await?;

        for principal_cfg in &config.principals {
            policy_store
                .upsert_principal(&principal_cfg.to_principal())
                .await?;
        }
        for membership_cfg in &config.memberships {
            policy_store
                .set_membership(
                    &membership_cfg.space,
                    &membership_cfg.principal,
                    membership_cfg.role,
                )
                .await?;
        }
        for token_cfg in &config.tokens {
            let resolved = token_cfg.resolve_new_token()?;
            policy_store.sync_bootstrap_token(&resolved).await?;
        }

        let index_store: Arc<dyn IndexStorage> =
            Arc::new(TursoIndex::open(&config.index_db_path).await?);
        index_store.migrate().await?;
        let embedder: Option<Arc<dyn TextEmbedder>> = router
            .embedder()
            .map(|model| Arc::new(IndexEmbedder::new(model)) as Arc<dyn TextEmbedder>);

        let committer = config.committer();
        let mut spaces = BTreeMap::new();
        let mut profiles = BTreeMap::new();
        for space_cfg in &config.spaces {
            let repository = Arc::new(SpaceRepository::init_or_open(
                &space_cfg.path,
                committer.clone(),
            )?);
            let head_revision = repository.head_revision()?;
            let needs_rebuild = match index_store.watermark(&space_cfg.id).await? {
                Some(watermark) => watermark.head_revision != head_revision,
                None => true,
            };
            if needs_rebuild {
                index_store
                    .rebuild_space(&space_cfg.id, &repository, embedder.as_deref())
                    .await?;
            }
            spaces.insert(space_cfg.id.clone(), repository);
            profiles.insert(
                space_cfg.id.clone(),
                SpaceProfile {
                    sensitive: space_cfg.sensitive,
                    owner_names: space_cfg.owner_names.clone(),
                },
            );
        }

        let raw_archive = match &config.raw_archive_path {
            Some(path) => Some(Arc::new(RawArchive::open(path)?)),
            None => None,
        };
        let pipeline = IngestPipeline::new(
            raw_archive,
            router,
            index_store.clone(),
            config.ingest.clone(),
        );
        let notify = match &config.notify.db_path {
            Some(path) => {
                let store = TursoNotifyStore::open(path).await?;
                store.migrate().await?;
                for preference in &config.notify.preferences {
                    store
                        .seed_preference(&preference.clone().normalize()?)
                        .await?;
                }
                let mut all_channels = build_channels(&config.notify.channels)?;
                all_channels.extend(channels);
                Some(NotifyRuntime {
                    store: Arc::new(store),
                    channels: all_channels,
                    settings: config.notify.delivery_settings(),
                    tick_period: std::time::Duration::from_secs(config.notify.tick_seconds),
                })
            }
            None => None,
        };

        let configured_space_ids = spaces.keys().cloned().collect();
        Ok(Self {
            spaces,
            profiles,
            configured_space_ids,
            index: index_store,
            policy: Arc::new(policy_store),
            embedder,
            pipeline,
            notify,
        })
    }

    /// How often the reminder scheduler should tick; `None` when reminders
    /// are not configured.
    pub fn reminder_tick_period(&self) -> Option<std::time::Duration> {
        self.notify.as_ref().map(|runtime| runtime.tick_period)
    }

    pub fn policy(&self) -> &Arc<dyn PolicyStorage> {
        &self.policy
    }

    pub fn index(&self) -> &Arc<dyn IndexStorage> {
        &self.index
    }

    pub fn space_repository(&self, space_id: &SpaceId) -> Option<&Arc<SpaceRepository>> {
        self.spaces.get(space_id)
    }

    pub async fn search(
        &self,
        raw_token: Option<&str>,
        request: SearchRequest,
    ) -> Result<SearchResponse, ServerError> {
        let first_requested_space = request.spaces.first();
        let target_summary = format!("query:{}", request.query);
        let authenticated = self
            .policy
            .authenticate(
                raw_token,
                Operation::Search,
                first_requested_space,
                Some(&target_summary),
            )
            .await?;

        let explicit_spaces = (!request.spaces.is_empty()).then_some(request.spaces.as_slice());
        let authorized_spaces = self
            .policy
            .authorize_spaces(
                &authenticated,
                explicit_spaces,
                &self.configured_space_ids,
                Operation::Search,
                Some(&target_summary),
            )
            .await?;

        let as_of_date = request
            .as_of_date
            .unwrap_or_else(|| Utc::now().date_naive());
        let limit = request
            .limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);

        // An unavailable embedder degrades search to lexical-only.
        let query_embedding = match (&self.embedder, request.query.trim().is_empty()) {
            (Some(provider), false) => provider.embed(&request.query).await.ok(),
            _ => None,
        };

        let mut search_query =
            SearchQuery::new(authorized_spaces.clone(), request.query, as_of_date);
        search_query.query_embedding = query_embedding;
        search_query.entry_types = request.entry_types;
        search_query.include_inbox = request.include_inbox;
        search_query.include_archived = request.include_archived;
        search_query.limit = limit;

        let raw_hits = self.index.search(&search_query).await?;
        let hits = raw_hits
            .into_iter()
            .map(|hit| SearchHitView {
                space_id: hit.space_id,
                path: hit.path.to_string(),
                entry_type: hit.entry_type,
                title: hit.title,
                status: hit.status,
                stale_after: hit.stale_after,
                snippet: hit.snippet,
                score: hit.score,
            })
            .collect();

        Ok(SearchResponse {
            spaces_searched: authorized_spaces,
            hits,
        })
    }

    pub async fn read_entry(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
        raw_entry_path: &str,
    ) -> Result<EntryView, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        self.authorize(raw_token, &space_id, Operation::Read, raw_entry_path)
            .await?;

        let entry_path = EntryPath::new(raw_entry_path)?;
        let repository = self.require_space(&space_id)?;
        let document = read_entry_or_index_file(repository, &entry_path)?;
        let neighborhood = self.index.neighborhood(&space_id, &entry_path).await?;

        Ok(document_to_entry_view(
            space_id,
            &entry_path,
            document,
            neighborhood.outgoing_targets,
            neighborhood
                .backlink_sources
                .into_iter()
                .map(|path| path.to_string())
                .collect(),
        ))
    }

    /// Proposes one entry (REST inbox write, MCP `remember`). Exact and
    /// near-duplicates are reported instead of written; contradictions with
    /// existing entries are marked on the proposal.
    pub async fn write_inbox(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
        request: WriteInboxRequest,
    ) -> Result<WriteInboxResponse, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        let audit_target = request.target_path.clone().unwrap_or_default();
        let authenticated = self
            .authorize(raw_token, &space_id, Operation::WriteInbox, &audit_target)
            .await?;
        let repository = self.require_space(&space_id)?;
        let principal_id = authenticated.principal.principal_id.clone();

        let attribution = request
            .attribution
            .unwrap_or(match authenticated.principal.kind {
                PrincipalKind::Agent => ClaimAttribution::AiInferred,
                PrincipalKind::User => ClaimAttribution::StatedByOwner,
            });
        let mut proposal =
            Proposal::new(request.entry_type, request.title, request.body, attribution);
        proposal.sources = request.sources;
        proposal.normalize_and_check()?;
        if proposal.sources.is_empty() {
            proposal.sources = vec![format!("api:{principal_id}")];
        }
        proposal.stale_after = request.stale_after;
        proposal.due = request.due;
        proposal.target_path = request.target_path;
        for (key, json_value) in request.extra {
            if RESERVED_KEYS.contains(&key.as_str()) {
                continue;
            }
            let yaml_value = serde_yaml_ng::to_value(&json_value).map_err(|error| {
                ServerError::BadRequest(format!("invalid frontmatter field `{key}`: {error}"))
            })?;
            proposal.extra.insert(key, yaml_value);
        }

        let commit_message = format!(
            "Inbox proposal ({}) by {principal_id}: {}",
            proposal.entry_type, proposal.title
        );
        let sources = proposal.sources.clone();
        let target = self.space_target(&space_id, repository);
        let report = self
            .pipeline
            .propose_batch(&target, &principal_id, vec![proposal], &commit_message)
            .await?;

        let mut response = WriteInboxResponse {
            space_id,
            outcome: ProposalOutcome::Proposed,
            inbox_path: None,
            target_path: None,
            attribution,
            sources,
            duplicate_of: None,
            duplicate_reason: None,
            conflicts_with: Vec::new(),
            refines: None,
            warnings: report.warnings,
        };
        if let Some(proposed) = report.proposed.into_iter().next() {
            response.inbox_path = Some(proposed.inbox_path);
            response.target_path = Some(proposed.target_path);
            response.conflicts_with = proposed.conflicts_with;
            response.refines = proposed.refines;
        } else if let Some(duplicate) = report.duplicates.into_iter().next() {
            response.outcome = ProposalOutcome::Duplicate;
            response.duplicate_of = Some(duplicate.existing_path);
            response.duplicate_reason = Some(duplicate.reason);
        }
        Ok(response)
    }

    /// Archives a raw source and extracts proposals from it into the inbox.
    pub async fn ingest(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
        request: IngestRequest,
    ) -> Result<IngestResponse, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        let source_kind = request.source_kind.trim().to_owned();
        let source_reference = request.source_reference.trim().to_owned();
        let audit_target = format!("ingest:{source_kind}:{source_reference}");
        let authenticated = self
            .authorize(raw_token, &space_id, Operation::WriteInbox, &audit_target)
            .await?;
        if source_kind.is_empty() || source_reference.is_empty() {
            return Err(ServerError::BadRequest(
                "`source_kind` and `source_reference` cannot be empty".to_owned(),
            ));
        }
        let repository = self.require_space(&space_id)?;
        let profile = self.profiles.get(&space_id).cloned().unwrap_or_default();
        let owner_names = if request.owner_names.is_empty() {
            profile.owner_names
        } else {
            request.owner_names
        };

        let source = SourceInput {
            source_kind,
            source_reference,
            format: request.format,
            payload: request.content.into_bytes(),
            captured_at: request.captured_at.unwrap_or_else(Utc::now),
        };
        let report = self
            .pipeline
            .ingest_source(
                &self.space_target(&space_id, repository),
                &authenticated.principal.principal_id,
                source,
                &IngestOptions {
                    owner_names,
                    force: request.force,
                },
            )
            .await?;
        Ok(IngestResponse { space_id, report })
    }

    pub async fn list_inbox(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
    ) -> Result<ListInboxResponse, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        self.authorize(raw_token, &space_id, Operation::ReviewInbox, INBOX_FOLDER)
            .await?;

        let repository = self.require_space(&space_id)?;
        let mut items = Vec::new();
        for (path, document) in repository.read_all_entries()? {
            if document.frontmatter.status.as_deref() != Some(LifecycleStatus::Inbox.as_str()) {
                continue;
            }
            let extra = &document.frontmatter.extra;
            items.push(InboxItemView {
                path: path.to_string(),
                target_path: extra_text(extra, keys::TARGET_PATH),
                entry_type: document.frontmatter.entry_type.clone(),
                title: document.frontmatter.title.clone(),
                attribution: extract_attribution(&document.frontmatter),
                author: document.frontmatter.author.clone(),
                sources: document.frontmatter.sources.clone(),
                stale_after: document.frontmatter.stale_after,
                due: extract_due_date(&document.frontmatter),
                quotes: extra_text_list(extra, keys::QUOTES),
                speaker: extra_text(extra, keys::SPEAKER),
                confidence: extra.get(keys::CONFIDENCE).and_then(YamlValue::as_f64),
                extracted_by: extra_text(extra, keys::EXTRACTED_BY),
                conflicts_with: extra_text_list(extra, keys::CONFLICTS_WITH),
                refines: extra_text(extra, keys::REFINES),
                body: document.body,
            });
        }

        Ok(ListInboxResponse { space_id, items })
    }

    pub async fn review_inbox(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
        request: ReviewInboxRequest,
    ) -> Result<ReviewInboxResponse, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        let authenticated = self
            .authorize(
                raw_token,
                &space_id,
                Operation::ReviewInbox,
                &request.inbox_path,
            )
            .await?;

        let inbox_path = EntryPath::new(&request.inbox_path)?;
        let repository = self.require_space(&space_id)?;
        // Reviews and proposals in one space never interleave.
        let space_lock = self.pipeline.space_lock(&space_id);
        let _guard = space_lock.lock().await;
        let document = repository.read(&inbox_path)?;

        let current_status: LifecycleStatus = document
            .frontmatter
            .status
            .as_deref()
            .unwrap_or(LifecycleStatus::Active.as_str())
            .parse()?;
        if current_status != LifecycleStatus::Inbox {
            return Err(ServerError::Conflict(format!(
                "entry `{inbox_path}` has status `{current_status}`, expected `inbox`"
            )));
        }

        let review = InboxReview {
            space_id,
            repository,
            inbox_path,
            document,
            reviewer: authenticated.principal.principal_id,
        };
        match request.decision {
            ReviewDecision::Accept => self.accept_inbox(review, request).await,
            ReviewDecision::Reject => self.reject_inbox(review).await,
            ReviewDecision::Edit => self.edit_inbox(review, request).await,
            ReviewDecision::Merge => self.merge_inbox(review, request).await,
        }
    }

    /// Promotes the entry to its target path. If it contradicts live entries,
    /// those become `contested` and so does the accepted entry: both are kept
    /// and point at each other until someone resolves the conflict.
    async fn accept_inbox(
        &self,
        review: InboxReview<'_>,
        request: ReviewInboxRequest,
    ) -> Result<ReviewInboxResponse, ServerError> {
        let InboxReview {
            space_id,
            repository,
            inbox_path,
            mut document,
            reviewer,
        } = review;
        apply_review_edits(&mut document, &request)?;

        let recorded_target = document
            .frontmatter
            .extra
            .remove(keys::TARGET_PATH)
            .and_then(|value| value.as_str().map(ToOwned::to_owned));
        let destination_path = if let Some(explicit) = &request.destination_path {
            validate_promoted_path(explicit)?
        } else if let Some(recorded) = recorded_target {
            validate_promoted_path(&recorded)?
        } else if let Some(stripped) = inbox_path.as_str().strip_prefix(INBOX_FOLDER) {
            let folder = default_folder_for_type(&document.frontmatter.entry_type);
            EntryPath::new(&format!("{folder}/{stripped}"))?
        } else {
            inbox_path.clone()
        };
        if destination_path != inbox_path && path_exists(repository, &destination_path) {
            return Err(ServerError::Conflict(format!(
                "destination path `{destination_path}` already exists in space `{space_id}`"
            )));
        }

        let mut contested = Vec::new();
        for raw_path in extra_text_list(&document.frontmatter.extra, keys::CONFLICTS_WITH) {
            let Ok(conflicting_path) = EntryPath::new(&raw_path) else {
                continue;
            };
            let Ok(mut conflicting) = repository.read(&conflicting_path) else {
                continue;
            };
            let status: LifecycleStatus = conflicting
                .frontmatter
                .status
                .as_deref()
                .unwrap_or(LifecycleStatus::Active.as_str())
                .parse()?;
            let next_status = match status {
                LifecycleStatus::Active => status.transition(LifecycleStatus::Contested)?,
                LifecycleStatus::Contested => status,
                _ => continue,
            };
            conflicting.frontmatter.status = Some(next_status.as_str().to_owned());
            push_unique_text(
                &mut conflicting.frontmatter.extra,
                keys::CONTESTED_BY,
                destination_path.as_str(),
            );
            contested.push((conflicting_path, conflicting));
        }

        let next_status = if contested.is_empty() {
            LifecycleStatus::Inbox.transition(LifecycleStatus::Active)?
        } else {
            LifecycleStatus::Inbox
                .transition(LifecycleStatus::Active)?
                .transition(LifecycleStatus::Contested)?
        };
        document.frontmatter.status = Some(next_status.as_str().to_owned());
        set_text(
            &mut document.frontmatter.extra,
            keys::REVIEWED_BY,
            &reviewer,
        );

        let mut operations = vec![BatchOperation::Write {
            path: destination_path.clone(),
            document: document.clone(),
        }];
        if destination_path != inbox_path {
            operations.push(BatchOperation::Remove {
                path: inbox_path.clone(),
            });
        }
        for (path, conflicting) in &contested {
            operations.push(BatchOperation::Write {
                path: path.clone(),
                document: conflicting.clone(),
            });
        }
        let mut commit_message =
            format!("Accept inbox entry `{inbox_path}` -> `{destination_path}` (by {reviewer})");
        if !contested.is_empty() {
            let contested_list: Vec<&str> =
                contested.iter().map(|(path, _)| path.as_str()).collect();
            commit_message.push_str(&format!("; contests {}", contested_list.join(", ")));
        }

        let mut reindex = vec![(destination_path.clone(), document)];
        reindex.extend(contested.iter().cloned());
        let embeddings = self.embed_documents(&reindex).await;
        repository.apply_batch(&operations, &commit_message)?;
        if destination_path != inbox_path {
            self.index.remove_entry(&space_id, &inbox_path).await?;
        }
        self.reindex(&space_id, &reindex, &embeddings).await?;

        Ok(ReviewInboxResponse {
            space_id,
            previous_path: inbox_path.to_string(),
            final_path: destination_path.to_string(),
            status: next_status.as_str().to_owned(),
            reviewed_by: reviewer,
            updated_paths: contested
                .into_iter()
                .map(|(path, _)| path.to_string())
                .collect(),
        })
    }

    async fn reject_inbox(
        &self,
        review: InboxReview<'_>,
    ) -> Result<ReviewInboxResponse, ServerError> {
        let InboxReview {
            space_id,
            repository,
            inbox_path,
            mut document,
            reviewer,
        } = review;
        let next_status = LifecycleStatus::Inbox.transition(LifecycleStatus::Archived)?;
        let archived_path = archived_path_for(repository, &inbox_path)?;

        document.frontmatter.extra.remove(keys::TARGET_PATH);
        document.frontmatter.status = Some(next_status.as_str().to_owned());
        set_text(
            &mut document.frontmatter.extra,
            keys::REVIEWED_BY,
            &reviewer,
        );

        let reindex = vec![(archived_path.clone(), document.clone())];
        let embeddings = self.embed_documents(&reindex).await;
        repository.apply_batch(
            &[
                BatchOperation::Write {
                    path: archived_path.clone(),
                    document,
                },
                BatchOperation::Remove {
                    path: inbox_path.clone(),
                },
            ],
            &format!("Reject inbox entry `{inbox_path}` -> `{archived_path}` (by {reviewer})"),
        )?;
        self.index.remove_entry(&space_id, &inbox_path).await?;
        self.reindex(&space_id, &reindex, &embeddings).await?;

        Ok(ReviewInboxResponse {
            space_id,
            previous_path: inbox_path.to_string(),
            final_path: archived_path.to_string(),
            status: next_status.as_str().to_owned(),
            reviewed_by: reviewer,
            updated_paths: Vec::new(),
        })
    }

    /// Changes a proposal in place; it stays in the inbox.
    async fn edit_inbox(
        &self,
        review: InboxReview<'_>,
        request: ReviewInboxRequest,
    ) -> Result<ReviewInboxResponse, ServerError> {
        let InboxReview {
            space_id,
            repository,
            inbox_path,
            mut document,
            reviewer,
        } = review;
        apply_review_edits(&mut document, &request)?;
        if let Some(destination) = &request.destination_path {
            let destination = validate_promoted_path(destination)?;
            set_text(
                &mut document.frontmatter.extra,
                keys::TARGET_PATH,
                destination.as_str(),
            );
        }

        let reindex = vec![(inbox_path.clone(), document.clone())];
        let embeddings = self.embed_documents(&reindex).await;
        repository.write(
            &inbox_path,
            &document,
            &format!("Edit inbox entry `{inbox_path}` (by {reviewer})"),
        )?;
        self.reindex(&space_id, &reindex, &embeddings).await?;

        Ok(ReviewInboxResponse {
            space_id,
            previous_path: inbox_path.to_string(),
            final_path: inbox_path.to_string(),
            status: LifecycleStatus::Inbox.as_str().to_owned(),
            reviewed_by: reviewer,
            updated_paths: Vec::new(),
        })
    }

    /// Folds a proposal into an existing entry: its body is appended (or the
    /// reviewer's merged `body` replaces both), sources and quotes are
    /// combined, and the proposal is archived with a `merged_into` pointer.
    async fn merge_inbox(
        &self,
        review: InboxReview<'_>,
        request: ReviewInboxRequest,
    ) -> Result<ReviewInboxResponse, ServerError> {
        let InboxReview {
            space_id,
            repository,
            inbox_path,
            mut document,
            reviewer,
        } = review;
        let raw_target = request.merge_into.as_deref().ok_or_else(|| {
            ServerError::BadRequest("`merge_into` is required to merge".to_owned())
        })?;
        let target_path = validate_promoted_path(raw_target)?;
        let mut target = repository.read(&target_path)?;
        if target.frontmatter.status.as_deref() == Some(LifecycleStatus::Archived.as_str()) {
            return Err(ServerError::Conflict(format!(
                "cannot merge into archived entry `{target_path}`"
            )));
        }

        target.body = match request.body {
            Some(mut merged_body) => {
                if !merged_body.is_empty() && !merged_body.ends_with('\n') {
                    merged_body.push('\n');
                }
                merged_body
            }
            None => format!("{}\n\n{}", target.body.trim_end(), document.body),
        };
        for source in &document.frontmatter.sources {
            if !target.frontmatter.sources.contains(source) {
                target.frontmatter.sources.push(source.clone());
            }
        }
        for quote in extra_text_list(&document.frontmatter.extra, keys::QUOTES) {
            push_unique_text(&mut target.frontmatter.extra, keys::QUOTES, &quote);
        }
        set_text(&mut target.frontmatter.extra, keys::REVIEWED_BY, &reviewer);

        let archived_path = archived_path_for(repository, &inbox_path)?;
        document.frontmatter.extra.remove(keys::TARGET_PATH);
        document.frontmatter.status = Some(LifecycleStatus::Archived.as_str().to_owned());
        set_text(
            &mut document.frontmatter.extra,
            keys::MERGED_INTO,
            target_path.as_str(),
        );
        set_text(
            &mut document.frontmatter.extra,
            keys::REVIEWED_BY,
            &reviewer,
        );

        let reindex = vec![
            (target_path.clone(), target.clone()),
            (archived_path.clone(), document.clone()),
        ];
        let embeddings = self.embed_documents(&reindex).await;
        repository.apply_batch(
            &[
                BatchOperation::Write {
                    path: target_path.clone(),
                    document: target.clone(),
                },
                BatchOperation::Write {
                    path: archived_path.clone(),
                    document,
                },
                BatchOperation::Remove {
                    path: inbox_path.clone(),
                },
            ],
            &format!("Merge inbox entry `{inbox_path}` into `{target_path}` (by {reviewer})"),
        )?;
        self.index.remove_entry(&space_id, &inbox_path).await?;
        self.reindex(&space_id, &reindex, &embeddings).await?;

        Ok(ReviewInboxResponse {
            space_id,
            previous_path: inbox_path.to_string(),
            final_path: target_path.to_string(),
            status: target
                .frontmatter
                .status
                .unwrap_or_else(|| LifecycleStatus::Active.as_str().to_owned()),
            reviewed_by: reviewer,
            updated_paths: vec![archived_path.to_string()],
        })
    }

    pub async fn list_commitments(
        &self,
        raw_token: Option<&str>,
        requested_spaces: Option<&[SpaceId]>,
        options: ListCommitmentsOptions,
    ) -> Result<ListCommitmentsResponse, ServerError> {
        let first_space = requested_spaces.and_then(|spaces| spaces.first());
        let authenticated = self
            .policy
            .authenticate(
                raw_token,
                Operation::ListCommitments,
                first_space,
                Some("type:commitment"),
            )
            .await?;
        let authorized_spaces = self
            .policy
            .authorize_spaces(
                &authenticated,
                requested_spaces,
                &self.configured_space_ids,
                Operation::ListCommitments,
                Some("type:commitment"),
            )
            .await?;

        let mut commitments = Vec::new();
        for space_id in &authorized_spaces {
            let repository = self.require_space(space_id)?;
            for (path, document) in repository.read_all_entries()? {
                if document.frontmatter.entry_type != EntryKind::Commitment.as_str() {
                    continue;
                }
                let status = document
                    .frontmatter
                    .status
                    .as_deref()
                    .unwrap_or(LifecycleStatus::Active.as_str())
                    .to_owned();
                if status == LifecycleStatus::Inbox.as_str() && !options.include_inbox {
                    continue;
                }
                if status == LifecycleStatus::Archived.as_str() && !options.include_archived {
                    continue;
                }
                let completed = extract_date(&document.frontmatter, keys::COMPLETED);
                if completed.is_some() && !options.include_completed {
                    continue;
                }

                let due = extract_due_date(&document.frontmatter);
                let attribution = extract_attribution(&document.frontmatter);
                commitments.push(CommitmentView {
                    space_id: space_id.clone(),
                    path: path.to_string(),
                    title: document.frontmatter.title,
                    status,
                    due,
                    completed,
                    assignee: extra_text(&document.frontmatter.extra, keys::ASSIGNEE),
                    stale_after: document.frontmatter.stale_after,
                    attribution,
                    sources: document.frontmatter.sources,
                    body: document.body,
                });
            }
        }

        commitments.sort_by(|left, right| {
            left.due
                .is_none()
                .cmp(&right.due.is_none())
                .then_with(|| left.due.cmp(&right.due))
                .then_with(|| left.space_id.cmp(&right.space_id))
                .then_with(|| left.path.cmp(&right.path))
        });
        if let Some(max_items) = options.limit {
            commitments.truncate(max_items);
        }

        Ok(ListCommitmentsResponse {
            spaces: authorized_spaces,
            commitments,
        })
    }

    /// Marks a live commitment done on a date (default today, UTC), or
    /// reopens it. Done commitments drop out of reminders and of default
    /// commitment lists.
    pub async fn complete_commitment(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
        request: CompleteCommitmentRequest,
    ) -> Result<CompleteCommitmentResponse, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        let authenticated = self
            .authorize(
                raw_token,
                &space_id,
                Operation::UpdateCommitment,
                &request.path,
            )
            .await?;
        let path = EntryPath::new(&request.path)?;
        let repository = self.require_space(&space_id)?;
        let space_lock = self.pipeline.space_lock(&space_id);
        let _guard = space_lock.lock().await;
        let mut document = repository.read(&path)?;

        if document.frontmatter.entry_type != EntryKind::Commitment.as_str() {
            return Err(ServerError::BadRequest(format!(
                "entry `{path}` is a `{}`, not a commitment",
                document.frontmatter.entry_type
            )));
        }
        let status = document
            .frontmatter
            .status
            .as_deref()
            .unwrap_or(LifecycleStatus::Active.as_str());
        if status == LifecycleStatus::Inbox.as_str() || status == LifecycleStatus::Archived.as_str()
        {
            return Err(ServerError::Conflict(format!(
                "commitment `{path}` has status `{status}`; only live commitments can be completed"
            )));
        }

        let actor = authenticated.principal.principal_id;
        let previous = extract_date(&document.frontmatter, keys::COMPLETED);
        let (completed, message) = if request.reopen {
            document.frontmatter.extra.remove(keys::COMPLETED);
            (None, format!("Reopen commitment `{path}` (by {actor})"))
        } else {
            let completed_on = request
                .completed_on
                .unwrap_or_else(|| Utc::now().date_naive());
            set_text(
                &mut document.frontmatter.extra,
                keys::COMPLETED,
                &completed_on.to_string(),
            );
            (
                Some(completed_on),
                format!("Complete commitment `{path}` on {completed_on} (by {actor})"),
            )
        };

        if completed != previous {
            let reindex = vec![(path.clone(), document.clone())];
            let embeddings = self.embed_documents(&reindex).await;
            repository.write(&path, &document, &message)?;
            self.reindex(&space_id, &reindex, &embeddings).await?;
        }
        Ok(CompleteCommitmentResponse {
            space_id,
            path: path.to_string(),
            completed,
            updated_by: actor,
        })
    }

    /// The caller's reminder settings (defaults, switched off, when none are stored).
    pub async fn notification_preferences(
        &self,
        raw_token: Option<&str>,
    ) -> Result<NotificationPreferenceView, ServerError> {
        let (runtime, principal_id) = self.authorize_notifications(raw_token, None).await?;
        self.preference_view(runtime, &principal_id).await
    }

    /// Applies the given changes to the caller's reminder settings.
    pub async fn update_notification_preferences(
        &self,
        raw_token: Option<&str>,
        update: NotificationPreferenceUpdate,
    ) -> Result<NotificationPreferenceView, ServerError> {
        let (runtime, principal_id) = self
            .authorize_notifications(raw_token, Some("preferences"))
            .await?;
        // A first save starts from enabled defaults: changing anything opts in.
        let mut preference = match runtime.store.get_preference(&principal_id).await? {
            Some(stored) => stored.preference,
            None => NotificationPreference::new(&principal_id),
        };
        if let Some(enabled) = update.enabled {
            preference.enabled = enabled;
        }
        if let Some(channels) = update.channels {
            preference.channels = channels;
        }
        if let Some(lead_days) = update.lead_days {
            preference.lead_days = lead_days;
        }
        if let Some(remind_on_due_date) = update.remind_on_due_date {
            preference.remind_on_due_date = remind_on_due_date;
        }
        if let Some(overdue_repeat_days) = update.overdue_repeat_days {
            preference.overdue_repeat_days = overdue_repeat_days;
        }
        if let Some(overdue_horizon_days) = update.overdue_horizon_days {
            preference.overdue_horizon_days = overdue_horizon_days;
        }
        if let Some(deliver_at) = update.deliver_at {
            preference.deliver_at = deliver_at;
        }
        if let Some(timezone) = update.timezone {
            preference.timezone = timezone;
        }
        if let Some(spaces) = update.spaces {
            preference.spaces = spaces;
        }
        let preference = preference.normalize()?;
        if let Some(unknown) = preference
            .channels
            .iter()
            .find(|name| !runtime.channels.contains_key(name.as_str()))
        {
            return Err(ServerError::BadRequest(format!(
                "unknown channel `{unknown}`; available: {}",
                runtime
                    .channels
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if let Some(unknown) = preference
            .spaces
            .iter()
            .find(|space_id| !self.spaces.contains_key(*space_id))
        {
            return Err(ServerError::BadRequest(format!(
                "space `{unknown}` is not configured"
            )));
        }
        runtime.store.set_preference(&preference).await?;
        self.preference_view(runtime, &principal_id).await
    }

    /// The caller's most recent reminders, newest first, limited to spaces
    /// the token and the caller's current memberships still cover.
    pub async fn list_reminders(
        &self,
        raw_token: Option<&str>,
        limit: Option<usize>,
    ) -> Result<ListRemindersResponse, ServerError> {
        let authenticated = self
            .policy
            .authenticate(raw_token, Operation::ManageNotifications, None, None)
            .await?;
        self.policy
            .authorize_personal(&authenticated, Operation::ManageNotifications, None)
            .await?;
        let runtime = self.notify_runtime()?;
        let principal_id = &authenticated.principal.principal_id;
        let limit = limit
            .unwrap_or(DEFAULT_REMINDER_LIMIT)
            .clamp(1, MAX_REMINDER_LIMIT);

        let mut readable_spaces = BTreeMap::new();
        let mut reminders = Vec::new();
        for record in runtime.store.list_reminders(principal_id, limit).await? {
            let space_id = record.event.space_id.clone();
            let readable = match readable_spaces.get(&space_id) {
                Some(readable) => *readable,
                None => {
                    let readable = authenticated.allowed_spaces.contains(&space_id)
                        && self
                            .member_may_list_commitments(&space_id, principal_id)
                            .await?;
                    readable_spaces.insert(space_id, readable);
                    readable
                }
            };
            if readable {
                reminders.push(record);
            }
        }
        Ok(ListRemindersResponse { reminders })
    }

    /// One scheduler pass: plans the reminders every subscribed user is owed
    /// about open commitments in spaces they can still read, records new
    /// ones, then delivers everything outstanding.
    pub async fn run_reminder_tick(
        &self,
        now: DateTime<Utc>,
    ) -> Result<ReminderTickReport, ServerError> {
        let runtime = self.notify_runtime()?;
        let mut open_commitments: BTreeMap<SpaceId, Vec<CommitmentDue>> = BTreeMap::new();
        let mut new_reminders = 0;

        for stored in runtime.store.list_preferences().await? {
            let preference = stored.preference;
            if !preference.enabled {
                continue;
            }
            let Some(principal) = self.policy.get_principal(&preference.principal_id).await? else {
                continue;
            };
            if principal.kind != PrincipalKind::User {
                continue;
            }
            for space_id in &self.configured_space_ids {
                if !preference.covers_space(space_id)
                    || !self
                        .member_may_list_commitments(space_id, &principal.principal_id)
                        .await?
                {
                    continue;
                }
                if !open_commitments.contains_key(space_id) {
                    let commitments = self.open_commitments(space_id)?;
                    open_commitments.insert(space_id.clone(), commitments);
                }
                for commitment in &open_commitments[space_id] {
                    if !assignee_matches(
                        commitment.assignee.as_deref(),
                        &principal.principal_id,
                        &principal.display_name,
                    ) {
                        continue;
                    }
                    if let Some(event) = plan_reminder(commitment, &preference, now)
                        && runtime
                            .store
                            .record_event(&event, &preference.channels)
                            .await?
                    {
                        new_reminders += 1;
                    }
                }
            }
        }

        let delivery = deliver_pending(
            runtime.store.as_ref(),
            &runtime.channels,
            runtime.settings,
            now,
        )
        .await?;
        Ok(ReminderTickReport {
            new_reminders,
            delivery,
        })
    }

    fn notify_runtime(&self) -> Result<&NotifyRuntime, ServerError> {
        self.notify.as_ref().ok_or_else(|| {
            ServerError::NotConfigured("reminders need `[notify] db_path`".to_owned())
        })
    }

    async fn authorize_notifications(
        &self,
        raw_token: Option<&str>,
        target: Option<&str>,
    ) -> Result<(&NotifyRuntime, String), ServerError> {
        let authenticated = self
            .policy
            .authenticate(raw_token, Operation::ManageNotifications, None, target)
            .await?;
        self.policy
            .authorize_personal(&authenticated, Operation::ManageNotifications, target)
            .await?;
        Ok((self.notify_runtime()?, authenticated.principal.principal_id))
    }

    async fn preference_view(
        &self,
        runtime: &NotifyRuntime,
        principal_id: &str,
    ) -> Result<NotificationPreferenceView, ServerError> {
        let available_channels = runtime.channels.keys().cloned().collect();
        Ok(match runtime.store.get_preference(principal_id).await? {
            Some(stored) => NotificationPreferenceView {
                preference: stored.preference,
                source: match stored.source {
                    PreferenceSource::Config => PreferenceOrigin::Config,
                    PreferenceSource::User => PreferenceOrigin::User,
                },
                updated_at: Some(stored.updated_at),
                available_channels,
            },
            None => NotificationPreferenceView {
                preference: NotificationPreference {
                    enabled: false,
                    ..NotificationPreference::new(principal_id)
                },
                source: PreferenceOrigin::Default,
                updated_at: None,
                available_channels,
            },
        })
    }

    async fn member_may_list_commitments(
        &self,
        space_id: &SpaceId,
        principal_id: &str,
    ) -> Result<bool, ServerError> {
        Ok(self
            .policy
            .get_membership(space_id, principal_id)
            .await?
            .is_some_and(|role| role.allows(Operation::ListCommitments)))
    }

    /// Live, not yet completed commitments with a due date.
    fn open_commitments(&self, space_id: &SpaceId) -> Result<Vec<CommitmentDue>, ServerError> {
        let repository = self.require_space(space_id)?;
        let mut commitments = Vec::new();
        for (path, document) in repository.read_all_entries()? {
            let frontmatter = &document.frontmatter;
            if frontmatter.entry_type != EntryKind::Commitment.as_str() {
                continue;
            }
            let status = frontmatter
                .status
                .as_deref()
                .unwrap_or(LifecycleStatus::Active.as_str());
            if status == LifecycleStatus::Inbox.as_str()
                || status == LifecycleStatus::Archived.as_str()
                || extract_date(frontmatter, keys::COMPLETED).is_some()
            {
                continue;
            }
            let Some(due) = extract_due_date(frontmatter) else {
                continue;
            };
            commitments.push(CommitmentDue {
                space_id: space_id.clone(),
                entry_path: path.to_string(),
                title: frontmatter
                    .title
                    .clone()
                    .unwrap_or_else(|| path.to_string()),
                due,
                assignee: extra_text(&frontmatter.extra, keys::ASSIGNEE),
            });
        }
        Ok(commitments)
    }

    /// Authenticates the token and checks one space; both steps are audited.
    async fn authorize(
        &self,
        raw_token: Option<&str>,
        space_id: &SpaceId,
        operation: Operation,
        target: &str,
    ) -> Result<AuthenticatedToken, ServerError> {
        let target = (!target.is_empty()).then_some(target);
        let authenticated = self
            .policy
            .authenticate(raw_token, operation, Some(space_id), target)
            .await?;
        self.policy
            .authorize_space(&authenticated, space_id, operation, target)
            .await?;
        Ok(authenticated)
    }

    fn require_space(&self, space_id: &SpaceId) -> Result<&Arc<SpaceRepository>, ServerError> {
        self.spaces
            .get(space_id)
            .ok_or_else(|| ServerError::NotFound(format!("space `{space_id}` is not configured")))
    }

    fn space_target<'a>(
        &self,
        space_id: &'a SpaceId,
        repository: &'a SpaceRepository,
    ) -> SpaceTarget<'a> {
        SpaceTarget {
            space_id,
            repository,
            sensitive: self
                .profiles
                .get(space_id)
                .is_some_and(|profile| profile.sensitive),
        }
    }

    /// Embeds documents before a commit; a failing embedder only costs the
    /// vectors (the entries stay lexically searchable until the next rebuild).
    async fn embed_documents(&self, documents: &[(EntryPath, Document)]) -> Vec<Option<Vec<f32>>> {
        let mut embeddings = Vec::with_capacity(documents.len());
        for (_, document) in documents {
            let vector = match &self.embedder {
                Some(provider) => {
                    let input = format!(
                        "{}\n\n{}",
                        document.frontmatter.title.as_deref().unwrap_or_default(),
                        document.body
                    );
                    provider.embed(&input).await.ok()
                }
                None => None,
            };
            embeddings.push(vector);
        }
        embeddings
    }

    async fn reindex(
        &self,
        space_id: &SpaceId,
        documents: &[(EntryPath, Document)],
        embeddings: &[Option<Vec<f32>>],
    ) -> Result<(), ServerError> {
        for ((path, document), embedding) in documents.iter().zip(embeddings) {
            self.index
                .index_entry(space_id, path, document, embedding.as_deref())
                .await?;
        }
        Ok(())
    }
}

/// An inbox entry under review, already loaded and checked to be `inbox`.
struct InboxReview<'a> {
    space_id: SpaceId,
    repository: &'a SpaceRepository,
    inbox_path: EntryPath,
    document: Document,
    reviewer: String,
}

fn apply_review_edits(
    document: &mut Document,
    request: &ReviewInboxRequest,
) -> Result<(), ServerError> {
    if let Some(edited_type) = &request.entry_type {
        let trimmed = edited_type.trim();
        if trimmed.is_empty() {
            return Err(ServerError::BadRequest(
                "edited `entry_type` cannot be empty".to_owned(),
            ));
        }
        document.frontmatter.entry_type = trimmed.to_owned();
    }
    if let Some(edited_title) = &request.title {
        let trimmed = edited_title.trim();
        if trimmed.is_empty() {
            return Err(ServerError::BadRequest(
                "edited `title` cannot be empty".to_owned(),
            ));
        }
        document.frontmatter.title = Some(trimmed.to_owned());
    }
    if let Some(edited_body) = &request.body {
        let mut edited_body = edited_body.clone();
        if !edited_body.is_empty() && !edited_body.ends_with('\n') {
            edited_body.push('\n');
        }
        document.body = edited_body;
    }
    if let Some(edited_stale_after) = request.stale_after {
        document.frontmatter.stale_after = Some(edited_stale_after);
    }
    Ok(())
}

fn path_exists(repository: &SpaceRepository, path: &EntryPath) -> bool {
    repository.root().join(path.to_path_buf()).exists()
}

fn archived_path_for(
    repository: &SpaceRepository,
    inbox_path: &EntryPath,
) -> Result<EntryPath, ServerError> {
    let archived_path = inbox_path.archived()?;
    if archived_path.as_str() == inbox_path.as_str()
        || inbox_path.as_str().starts_with(ARCHIVE_FOLDER)
    {
        return Err(ServerError::Conflict(format!(
            "entry `{inbox_path}` is already under archive/"
        )));
    }
    if path_exists(repository, &archived_path) {
        return Err(ServerError::Conflict(format!(
            "archived path `{archived_path}` already exists"
        )));
    }
    Ok(archived_path)
}

fn set_text(extra: &mut BTreeMap<String, YamlValue>, key: &str, value: &str) {
    extra.insert(key.to_owned(), YamlValue::String(value.to_owned()));
}

/// Appends `value` to the string list at `key`, creating it if needed.
fn push_unique_text(extra: &mut BTreeMap<String, YamlValue>, key: &str, value: &str) {
    let mut values = extra_text_list(extra, key);
    if !values.iter().any(|existing| existing == value) {
        values.push(value.to_owned());
    }
    extra.insert(
        key.to_owned(),
        YamlValue::Sequence(values.into_iter().map(YamlValue::String).collect()),
    );
}

fn extra_text(extra: &BTreeMap<String, YamlValue>, key: &str) -> Option<String> {
    extra
        .get(key)
        .and_then(YamlValue::as_str)
        .map(ToOwned::to_owned)
}

/// A string list from frontmatter; a single string counts as a list of one.
fn extra_text_list(extra: &BTreeMap<String, YamlValue>, key: &str) -> Vec<String> {
    match extra.get(key) {
        Some(YamlValue::Sequence(items)) => items
            .iter()
            .filter_map(YamlValue::as_str)
            .map(ToOwned::to_owned)
            .collect(),
        Some(YamlValue::String(single)) => vec![single.clone()],
        _ => Vec::new(),
    }
}

fn read_entry_or_index_file(
    repository: &SpaceRepository,
    entry_path: &EntryPath,
) -> Result<Document, ServerError> {
    match repository.read(entry_path) {
        Ok(document) => Ok(document),
        Err(StoreError::Okf(OkfError::MissingType | OkfError::MissingFrontmatter))
            if entry_path.as_str() == "index.md" || entry_path.as_str().ends_with("/index.md") =>
        {
            let full_path = repository.root().join(entry_path.to_path_buf());
            let raw_text = fs::read_to_string(full_path).map_err(StoreError::Io)?;
            let mut frontmatter = Frontmatter::new("index");
            frontmatter.status = Some(LifecycleStatus::Active.as_str().to_owned());
            let body = strip_untyped_frontmatter(&raw_text, &mut frontmatter);
            Ok(Document::new(frontmatter, body))
        }
        Err(other) => Err(ServerError::Store(other)),
    }
}

fn strip_untyped_frontmatter(raw_text: &str, frontmatter: &mut Frontmatter) -> String {
    let Some(after_open) = raw_text
        .strip_prefix("---\r\n")
        .or_else(|| raw_text.strip_prefix("---\n"))
    else {
        return raw_text.to_owned();
    };
    let mut offset = 0usize;
    for line in after_open.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            let yaml_block = &after_open[..offset];
            if let Ok(YamlValue::Mapping(mapping)) =
                serde_yaml_ng::from_str::<YamlValue>(yaml_block)
                && let Some(title) = mapping
                    .get(YamlValue::String("title".to_owned()))
                    .and_then(YamlValue::as_str)
            {
                frontmatter.title = Some(title.to_owned());
            }
            return after_open[offset + line.len()..].to_owned();
        }
        offset += line.len();
    }
    raw_text.to_owned()
}

fn document_to_entry_view(
    space_id: SpaceId,
    entry_path: &EntryPath,
    document: Document,
    outgoing_links: Vec<String>,
    backlinks: Vec<String>,
) -> EntryView {
    let frontmatter = document.frontmatter;
    let attribution = extract_attribution(&frontmatter);
    let status = frontmatter
        .status
        .unwrap_or_else(|| LifecycleStatus::Active.as_str().to_owned());

    let mut extra = BTreeMap::new();
    for (key, yaml_value) in frontmatter.extra {
        if let Ok(json_value) = serde_json::to_value(yaml_value) {
            extra.insert(key, json_value);
        }
    }

    EntryView {
        space_id,
        path: entry_path.to_string(),
        entry_type: frontmatter.entry_type,
        title: frontmatter.title,
        status,
        stale_after: frontmatter.stale_after,
        author: frontmatter.author,
        attribution,
        sources: frontmatter.sources,
        extra,
        body: document.body,
        outgoing_links,
        backlinks,
    }
}

fn extract_attribution(frontmatter: &Frontmatter) -> Option<ClaimAttribution> {
    frontmatter
        .extra
        .get(keys::ATTRIBUTION)
        .and_then(YamlValue::as_str)
        .and_then(|raw| raw.parse().ok())
}

fn extract_due_date(frontmatter: &Frontmatter) -> Option<NaiveDate> {
    extract_date(frontmatter, keys::DUE).or_else(|| extract_date(frontmatter, "x-due"))
}

fn extract_date(frontmatter: &Frontmatter, key: &str) -> Option<NaiveDate> {
    frontmatter
        .extra
        .get(key)
        .and_then(YamlValue::as_str)
        .and_then(|raw| NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d").ok())
}
