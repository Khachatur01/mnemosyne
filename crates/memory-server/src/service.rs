use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use chrono::{NaiveDate, Utc};
use memory_core::{ClaimAttribution, EntryKind, LifecycleStatus, SpaceId};
use memory_index::{IndexStorage, SearchQuery, TextEmbedder, TursoIndex};
use memory_okf::{Document, Frontmatter, OkfError};
use memory_policy::{Operation, PolicyStorage, PrincipalKind, TursoPolicyStore};
use memory_store::{BatchOperation, EntryPath, SpaceRepository, StoreError};

use crate::api_types::{
    CommitmentView, EntryView, InboxItemView, ListCommitmentsResponse, ListInboxResponse,
    ReviewDecision, ReviewInboxRequest, ReviewInboxResponse, SearchHitView, SearchRequest,
    SearchResponse, WriteInboxRequest, WriteInboxResponse,
};
use crate::config::ServerConfig;
use crate::error::ServerError;

const DEFAULT_SEARCH_LIMIT: usize = 20;
const MAX_SEARCH_LIMIT: usize = 200;
const TARGET_PATH_EXTRA_KEY: &str = "x-target-path";
const ATTRIBUTION_EXTRA_KEY: &str = "attribution";
const DUE_EXTRA_KEY: &str = "due";
const REVIEWED_BY_EXTRA_KEY: &str = "reviewed_by";

/// Core access-controlled operations shared by REST endpoints and MCP tools.
pub struct MemoryService {
    spaces: BTreeMap<SpaceId, Arc<SpaceRepository>>,
    configured_space_ids: Vec<SpaceId>,
    index: Arc<dyn IndexStorage>,
    policy: Arc<dyn PolicyStorage>,
    embedder: Option<Arc<dyn TextEmbedder>>,
}

impl MemoryService {
    pub fn new(
        spaces: BTreeMap<SpaceId, Arc<SpaceRepository>>,
        index: Arc<dyn IndexStorage>,
        policy: Arc<dyn PolicyStorage>,
        embedder: Option<Arc<dyn TextEmbedder>>,
    ) -> Self {
        let configured_space_ids = spaces.keys().cloned().collect();
        Self {
            spaces,
            configured_space_ids,
            index,
            policy,
            embedder,
        }
    }

    pub async fn from_config(config: &ServerConfig) -> Result<Self, ServerError> {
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

        let index_store = TursoIndex::open(&config.index_db_path).await?;
        index_store.migrate().await?;

        let committer = config.committer();
        let mut spaces = BTreeMap::new();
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
                    .rebuild_space(&space_cfg.id, &repository, None)
                    .await?;
            }
            spaces.insert(space_cfg.id.clone(), repository);
        }

        Ok(Self::new(
            spaces,
            Arc::new(index_store),
            Arc::new(policy_store),
            None,
        ))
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

        let query_embedding = match (&self.embedder, request.query.trim().is_empty()) {
            (Some(provider), false) => Some(provider.embed(&request.query)?),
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
        let authenticated = self
            .policy
            .authenticate(
                raw_token,
                Operation::Read,
                Some(&space_id),
                Some(raw_entry_path),
            )
            .await?;
        self.policy
            .authorize_space(
                &authenticated,
                &space_id,
                Operation::Read,
                Some(raw_entry_path),
            )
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

    pub async fn write_inbox(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
        request: WriteInboxRequest,
    ) -> Result<WriteInboxResponse, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        let authenticated = self
            .policy
            .authenticate(
                raw_token,
                Operation::WriteInbox,
                Some(&space_id),
                request.target_path.as_deref(),
            )
            .await?;
        self.policy
            .authorize_space(
                &authenticated,
                &space_id,
                Operation::WriteInbox,
                request.target_path.as_deref(),
            )
            .await?;

        let entry_type = request.entry_type.trim();
        if entry_type.is_empty() {
            return Err(ServerError::BadRequest(
                "`entry_type` cannot be empty".to_owned(),
            ));
        }
        let title = request.title.trim();
        if title.is_empty() {
            return Err(ServerError::BadRequest(
                "`title` cannot be empty".to_owned(),
            ));
        }

        let repository = self.require_space(&space_id)?;
        let target_path = resolve_target_path(entry_type, title, request.target_path.as_deref())?;
        let inbox_path = allocate_inbox_path(repository, &target_path)?;

        let attribution = request
            .attribution
            .unwrap_or(match authenticated.principal.kind {
                PrincipalKind::Agent => ClaimAttribution::AiInferred,
                PrincipalKind::User => ClaimAttribution::StatedByOwner,
            });
        let sources: Vec<String> = request
            .sources
            .into_iter()
            .map(|source| source.trim().to_owned())
            .filter(|source| !source.is_empty())
            .collect();
        let sources = if sources.is_empty() {
            vec![format!("api:{}", authenticated.principal.principal_id)]
        } else {
            sources
        };

        let mut extra = BTreeMap::new();
        for (key, json_value) in request.extra {
            if matches!(
                key.as_str(),
                "type" | "title" | "status" | "stale_after" | "sources" | "author"
            ) {
                continue;
            }
            let yaml_value = serde_yaml_ng::to_value(&json_value).map_err(|error| {
                ServerError::BadRequest(format!("invalid frontmatter field `{key}`: {error}"))
            })?;
            extra.insert(key, yaml_value);
        }
        extra.insert(
            ATTRIBUTION_EXTRA_KEY.to_owned(),
            serde_yaml_ng::Value::String(attribution.as_str().to_owned()),
        );
        extra.insert(
            TARGET_PATH_EXTRA_KEY.to_owned(),
            serde_yaml_ng::Value::String(target_path.to_string()),
        );
        if let Some(due_date) = request.due {
            extra.insert(
                DUE_EXTRA_KEY.to_owned(),
                serde_yaml_ng::Value::String(due_date.to_string()),
            );
        }

        let frontmatter = Frontmatter {
            entry_type: entry_type.to_owned(),
            title: Some(title.to_owned()),
            status: Some(LifecycleStatus::Inbox.as_str().to_owned()),
            stale_after: request.stale_after,
            sources: sources.clone(),
            author: Some(authenticated.principal.principal_id.clone()),
            extra,
        };
        let mut body = request.body;
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        let document = Document::new(frontmatter, body);

        let commit_message = format!(
            "Inbox proposal ({}) by {}: {}",
            entry_type, authenticated.principal.principal_id, title
        );
        repository.write(&inbox_path, &document, &commit_message)?;

        let embedding = self.embed_document(&document)?;
        self.index
            .index_entry(&space_id, &inbox_path, &document, embedding.as_deref())
            .await?;

        Ok(WriteInboxResponse {
            space_id,
            inbox_path: inbox_path.to_string(),
            target_path: target_path.to_string(),
            status: LifecycleStatus::Inbox.as_str().to_owned(),
            attribution,
            sources,
        })
    }

    pub async fn list_inbox(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
    ) -> Result<ListInboxResponse, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        let authenticated = self
            .policy
            .authenticate(
                raw_token,
                Operation::ReviewInbox,
                Some(&space_id),
                Some("inbox/"),
            )
            .await?;
        self.policy
            .authorize_space(
                &authenticated,
                &space_id,
                Operation::ReviewInbox,
                Some("inbox/"),
            )
            .await?;

        let repository = self.require_space(&space_id)?;
        let all_entries = repository.read_all_entries()?;
        let mut items = Vec::new();
        for (path, document) in all_entries {
            if document.frontmatter.status.as_deref() == Some(LifecycleStatus::Inbox.as_str()) {
                let target_path = document
                    .frontmatter
                    .extra
                    .get(TARGET_PATH_EXTRA_KEY)
                    .and_then(serde_yaml_ng::Value::as_str)
                    .map(ToOwned::to_owned);
                let attribution = extract_attribution(&document.frontmatter);
                items.push(InboxItemView {
                    path: path.to_string(),
                    target_path,
                    entry_type: document.frontmatter.entry_type,
                    title: document.frontmatter.title,
                    attribution,
                    author: document.frontmatter.author,
                    sources: document.frontmatter.sources,
                    stale_after: document.frontmatter.stale_after,
                    body: document.body,
                });
            }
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
            .policy
            .authenticate(
                raw_token,
                Operation::ReviewInbox,
                Some(&space_id),
                Some(&request.inbox_path),
            )
            .await?;
        self.policy
            .authorize_space(
                &authenticated,
                &space_id,
                Operation::ReviewInbox,
                Some(&request.inbox_path),
            )
            .await?;

        let inbox_path = EntryPath::new(&request.inbox_path)?;
        let repository = self.require_space(&space_id)?;
        let mut document = repository.read(&inbox_path)?;

        let current_status_raw = document
            .frontmatter
            .status
            .as_deref()
            .unwrap_or(LifecycleStatus::Active.as_str());
        let current_status: LifecycleStatus = current_status_raw.parse()?;
        if current_status != LifecycleStatus::Inbox {
            return Err(ServerError::Conflict(format!(
                "entry `{inbox_path}` has status `{current_status}`, expected `inbox`"
            )));
        }

        let reviewer = authenticated.principal.principal_id.clone();

        match request.decision {
            ReviewDecision::Accept => {
                let next_status = current_status.transition(LifecycleStatus::Active)?;
                if let Some(edited_type) = request.entry_type {
                    let trimmed = edited_type.trim();
                    if trimmed.is_empty() {
                        return Err(ServerError::BadRequest(
                            "edited `entry_type` cannot be empty".to_owned(),
                        ));
                    }
                    document.frontmatter.entry_type = trimmed.to_owned();
                }
                if let Some(edited_title) = request.title {
                    let trimmed = edited_title.trim();
                    if trimmed.is_empty() {
                        return Err(ServerError::BadRequest(
                            "edited `title` cannot be empty".to_owned(),
                        ));
                    }
                    document.frontmatter.title = Some(trimmed.to_owned());
                }
                if let Some(mut edited_body) = request.body {
                    if !edited_body.is_empty() && !edited_body.ends_with('\n') {
                        edited_body.push('\n');
                    }
                    document.body = edited_body;
                }
                if let Some(edited_stale_after) = request.stale_after {
                    document.frontmatter.stale_after = Some(edited_stale_after);
                }

                let recorded_target = document
                    .frontmatter
                    .extra
                    .remove(TARGET_PATH_EXTRA_KEY)
                    .and_then(|value| value.as_str().map(ToOwned::to_owned));

                let destination_path = if let Some(explicit_dest) = request.destination_path {
                    validate_promoted_path(&explicit_dest)?
                } else if let Some(stored_dest) = recorded_target {
                    validate_promoted_path(&stored_dest)?
                } else if let Some(stripped) = inbox_path.as_str().strip_prefix("inbox/") {
                    let folder = default_folder_for_type(&document.frontmatter.entry_type);
                    EntryPath::new(&format!("{folder}/{stripped}"))?
                } else {
                    inbox_path.clone()
                };

                if destination_path != inbox_path
                    && repository
                        .root()
                        .join(destination_path.to_path_buf())
                        .exists()
                {
                    return Err(ServerError::Conflict(format!(
                        "destination path `{destination_path}` already exists in space `{space_id}`"
                    )));
                }

                document.frontmatter.status = Some(next_status.as_str().to_owned());
                document.frontmatter.extra.insert(
                    REVIEWED_BY_EXTRA_KEY.to_owned(),
                    serde_yaml_ng::Value::String(reviewer.clone()),
                );

                let commit_message = format!(
                    "Accept inbox entry `{inbox_path}` -> `{destination_path}` (by {reviewer})"
                );
                let operations = if destination_path == inbox_path {
                    vec![BatchOperation::Write {
                        path: destination_path.clone(),
                        document: document.clone(),
                    }]
                } else {
                    vec![
                        BatchOperation::Write {
                            path: destination_path.clone(),
                            document: document.clone(),
                        },
                        BatchOperation::Remove {
                            path: inbox_path.clone(),
                        },
                    ]
                };
                repository.apply_batch(&operations, &commit_message)?;

                if destination_path != inbox_path {
                    self.index.remove_entry(&space_id, &inbox_path).await?;
                }
                let embedding = self.embed_document(&document)?;
                self.index
                    .index_entry(
                        &space_id,
                        &destination_path,
                        &document,
                        embedding.as_deref(),
                    )
                    .await?;

                Ok(ReviewInboxResponse {
                    space_id,
                    previous_path: inbox_path.to_string(),
                    final_path: destination_path.to_string(),
                    status: next_status.as_str().to_owned(),
                    reviewed_by: reviewer,
                })
            }
            ReviewDecision::Reject => {
                let next_status = current_status.transition(LifecycleStatus::Archived)?;
                let archived_path = inbox_path.archived()?;
                if archived_path == inbox_path {
                    return Err(ServerError::Conflict(format!(
                        "entry `{inbox_path}` is already under archive/"
                    )));
                }
                if repository.root().join(archived_path.to_path_buf()).exists() {
                    return Err(ServerError::Conflict(format!(
                        "archived path `{archived_path}` already exists"
                    )));
                }

                document.frontmatter.extra.remove(TARGET_PATH_EXTRA_KEY);
                document.frontmatter.status = Some(next_status.as_str().to_owned());
                document.frontmatter.extra.insert(
                    REVIEWED_BY_EXTRA_KEY.to_owned(),
                    serde_yaml_ng::Value::String(reviewer.clone()),
                );

                let commit_message = format!(
                    "Reject inbox entry `{inbox_path}` -> `{archived_path}` (by {reviewer})"
                );
                repository.apply_batch(
                    &[
                        BatchOperation::Write {
                            path: archived_path.clone(),
                            document: document.clone(),
                        },
                        BatchOperation::Remove {
                            path: inbox_path.clone(),
                        },
                    ],
                    &commit_message,
                )?;

                self.index.remove_entry(&space_id, &inbox_path).await?;
                let embedding = self.embed_document(&document)?;
                self.index
                    .index_entry(&space_id, &archived_path, &document, embedding.as_deref())
                    .await?;

                Ok(ReviewInboxResponse {
                    space_id,
                    previous_path: inbox_path.to_string(),
                    final_path: archived_path.to_string(),
                    status: next_status.as_str().to_owned(),
                    reviewed_by: reviewer,
                })
            }
        }
    }

    pub async fn list_commitments(
        &self,
        raw_token: Option<&str>,
        requested_spaces: Option<&[SpaceId]>,
        include_inbox: bool,
        include_archived: bool,
        limit: Option<usize>,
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
                if status == LifecycleStatus::Inbox.as_str() && !include_inbox {
                    continue;
                }
                if status == LifecycleStatus::Archived.as_str() && !include_archived {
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
        if let Some(max_items) = limit {
            commitments.truncate(max_items);
        }

        Ok(ListCommitmentsResponse {
            spaces: authorized_spaces,
            commitments,
        })
    }

    fn require_space(&self, space_id: &SpaceId) -> Result<&Arc<SpaceRepository>, ServerError> {
        self.spaces
            .get(space_id)
            .ok_or_else(|| ServerError::NotFound(format!("space `{space_id}` is not configured")))
    }

    fn embed_document(&self, document: &Document) -> Result<Option<Vec<f32>>, ServerError> {
        let Some(provider) = &self.embedder else {
            return Ok(None);
        };
        let input = match document.frontmatter.title.as_deref() {
            Some(title) => format!("{title}\n\n{}", document.body),
            None => document.body.clone(),
        };
        Ok(Some(provider.embed(&input)?))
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
            if let Ok(serde_yaml_ng::Value::Mapping(mapping)) =
                serde_yaml_ng::from_str::<serde_yaml_ng::Value>(yaml_block)
                && let Some(title) = mapping
                    .get(serde_yaml_ng::Value::String("title".to_owned()))
                    .and_then(serde_yaml_ng::Value::as_str)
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
        .get(ATTRIBUTION_EXTRA_KEY)
        .and_then(serde_yaml_ng::Value::as_str)
        .and_then(|raw| raw.parse().ok())
}

fn extract_due_date(frontmatter: &Frontmatter) -> Option<NaiveDate> {
    frontmatter
        .extra
        .get(DUE_EXTRA_KEY)
        .or_else(|| frontmatter.extra.get("x-due"))
        .and_then(serde_yaml_ng::Value::as_str)
        .and_then(|raw| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok())
}

fn default_folder_for_type(entry_type: &str) -> &'static str {
    match EntryKind::from_type_str(entry_type) {
        EntryKind::Commitment => "commitments",
        EntryKind::Decision => "decisions",
        EntryKind::Person => "people",
        EntryKind::Preference => "preferences",
        EntryKind::Project => "projects",
        EntryKind::Event => "events",
        EntryKind::Reference => "references",
        EntryKind::Concept => "concepts",
        EntryKind::Sensitive => "sensitive",
        EntryKind::Custom(_) => "notes",
    }
}

fn slugify(title: &str) -> String {
    let mut slug = String::new();
    let mut previous_was_dash = false;
    for character in title.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
            previous_was_dash = false;
        } else if !slug.is_empty() && !previous_was_dash {
            slug.push('-');
            previous_was_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "entry".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn validate_promoted_path(raw_path: &str) -> Result<EntryPath, ServerError> {
    let entry_path = EntryPath::new(raw_path)?;
    if entry_path.as_str() == "index.md"
        || entry_path.as_str().starts_with("inbox/")
        || entry_path.as_str().starts_with("archive/")
    {
        return Err(ServerError::BadRequest(format!(
            "target path `{entry_path}` cannot be `index.md` or inside `inbox/` or `archive/`"
        )));
    }
    Ok(entry_path)
}

fn resolve_target_path(
    entry_type: &str,
    title: &str,
    explicit_target: Option<&str>,
) -> Result<EntryPath, ServerError> {
    if let Some(raw_target) = explicit_target
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        return validate_promoted_path(raw_target);
    }
    let folder = default_folder_for_type(entry_type);
    let slug = slugify(title);
    Ok(EntryPath::new(&format!("{folder}/{slug}.md"))?)
}

fn allocate_inbox_path(
    repository: &SpaceRepository,
    target_path: &EntryPath,
) -> Result<EntryPath, ServerError> {
    let file_name = target_path
        .as_str()
        .rsplit('/')
        .next()
        .unwrap_or("entry.md");
    let stem = file_name.strip_suffix(".md").unwrap_or(file_name);

    let first_candidate = EntryPath::new(&format!("inbox/{stem}.md"))?;
    if !repository
        .root()
        .join(first_candidate.to_path_buf())
        .exists()
    {
        return Ok(first_candidate);
    }

    for suffix in 2..10_000usize {
        let candidate = EntryPath::new(&format!("inbox/{stem}-{suffix}.md"))?;
        if !repository.root().join(candidate.to_path_buf()).exists() {
            return Ok(candidate);
        }
    }
    Err(ServerError::Conflict(
        "unable to allocate unique inbox filename".to_owned(),
    ))
}
