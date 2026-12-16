use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, Utc};
use mnemosyne_config::{
    ConfigChange, ConfigStore, MasterKey, Revision, SecretChange, StoredConfiguration,
};
use mnemosyne_core::{
    ClaimAttribution, EntryTypeCatalog, LifecycleStatus, SpaceId, Text, resolve_link_target,
};
use mnemosyne_index::{IndexStorage, SearchQuery, TextEmbedder, TursoIndex, normalize_link_target};
use mnemosyne_ingest::inbox::{ARCHIVE_FOLDER, INBOX_FOLDER, keys, validate_promoted_path};
use mnemosyne_ingest::{
    ConflictCheck, IndexEmbedder, IngestPipeline, Proposal, SpaceTarget, TursoJobQueue,
};
use mnemosyne_llm::prompts::{self, OfferedEntry};
use mnemosyne_llm::{LlmTask, ModelRouter, ProviderConfig, TaskRoute};
use mnemosyne_notify::{
    CommitmentDue, DeliveryChannel, DeliveryReport, DeliverySettings, ManualReminderState,
    NotificationPreference, NotifyStorage, PreferenceSource, ScheduledEntry, TursoNotifyStore,
    assignee_matches, deliver_pending, manual_event, next_delivery_time, next_scheduled,
    plan_reminder, plan_scheduled,
};
use mnemosyne_okf::{Document, Frontmatter, OkfError, extract_links};
use mnemosyne_policy::{
    AuthenticatedToken, NewToken, Operation, PolicyStorage, Principal, PrincipalKind,
    TursoPolicyStore, generate_token_secret,
};
use mnemosyne_store::{BatchOperation, EntryPath, RawArchive, SpaceRepository, StoreError};
use serde_yaml_ng::Value as YamlValue;

use crate::api_types::{
    CommitmentChange, CommitmentView, CompleteCommitmentRequest, CompleteCommitmentResponse,
    DEFAULT_PAGE_SIZE, EntryEdits, EntryView, InboxItemView, ListCommitmentsOptions,
    ListCommitmentsResponse, ListInboxResponse, ListRemindersResponse, MergeDraftRequest,
    MergeDraftResponse, NotificationPreferenceUpdate, NotificationPreferenceView, PageQuery,
    PreferenceOrigin, ProposalOutcome, RemindersQueryParams, ReviewAction, ReviewInboxRequest,
    ReviewInboxResponse, SearchHitView, SearchRequest, SearchResponse, SessionSpaceView,
    SessionView, SpaceMemberView, WriteInboxRequest, WriteInboxResponse,
};
use crate::config::{ServerConfig, SpaceConfig};
use crate::error::ServerError;
use crate::paging::Page;
use crate::settings::{ServiceSettings, StatePaths};

mod chat_link;
mod conflict_checks;
pub use conflict_checks::run_conflict_checker;
mod ingest_jobs;
pub use ingest_jobs::run_ingest_worker;
mod reminders;

const DEFAULT_SEARCH_LIMIT: usize = 20;
/// How long sent reminders and stopped set reminders are kept.
const REMINDER_HISTORY_DAYS: i64 = 90;

/// The earlier of two optional times.
fn earliest(left: Option<DateTime<Utc>>, right: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (time, None) | (None, time) => time,
    }
}

/// Per-space settings that shape ingestion.
#[derive(Debug, Clone, Default)]
pub struct SpaceProfile {
    pub private: bool,
    pub owner_names: Vec<String>,
}

/// Spaces, models and channels built from one configuration revision.
/// Replaced as a whole when the configuration changes; each request works on
/// the snapshot it started with.
pub(crate) struct Runtime {
    pub(crate) revision: Revision,
    pub(crate) settings: ServiceSettings,
    pub(crate) spaces: BTreeMap<SpaceId, Arc<SpaceRepository>>,
    pub(crate) profiles: BTreeMap<SpaceId, SpaceProfile>,
    pub(crate) space_ids: Vec<SpaceId>,
    /// Embedding models of the `embed` and `private_embed` routes.
    pub(crate) embedder: Option<Arc<dyn TextEmbedder>>,
    pub(crate) private_embedder: Option<Arc<dyn TextEmbedder>>,
    pub(crate) router: ModelRouter,
    pub(crate) channels: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    pub(crate) catalog: EntryTypeCatalog,
    /// Parts of the configuration that could not be put to use at startup.
    pub(crate) problems: Vec<String>,
}

impl Runtime {
    pub(crate) fn is_private(&self, space_id: &SpaceId) -> bool {
        self.profiles
            .get(space_id)
            .is_some_and(|profile| profile.private)
    }

    /// The embedding model for a space's text: a private space never uses
    /// the ordinary one.
    pub(crate) fn embedder_for(&self, space_id: &SpaceId) -> Option<Arc<dyn TextEmbedder>> {
        if self.is_private(space_id) {
            self.private_embedder.clone()
        } else {
            self.embedder.clone()
        }
    }
}

/// Core access-controlled operations shared by REST endpoints and MCP tools.
pub struct MnemosyneService {
    pub(crate) paths: StatePaths,
    pub(crate) index: Arc<dyn IndexStorage>,
    pub(crate) policy: Arc<dyn PolicyStorage>,
    pub(crate) config_store: ConfigStore,
    pub(crate) pipeline: IngestPipeline,
    pub(crate) notify_store: Option<Arc<dyn NotifyStorage>>,
    router_override: Option<ModelRouter>,
    channel_overrides: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    runtime: std::sync::RwLock<Arc<Runtime>>,
    reconfigure_lock: tokio::sync::Mutex<()>,
    /// Woken when a set reminder is added, changed or cancelled, so the
    /// scheduler can wake for it on time.
    pub(crate) reminder_changes: tokio::sync::Notify,
    /// The ingest queue, and a signal that it has new work.
    pub(crate) jobs: Arc<TursoJobQueue>,
    pub(crate) job_changes: tokio::sync::Notify,
    /// Woken when a proposal waits for the conflict judge.
    pub(crate) conflict_checks: tokio::sync::Notify,
    /// The revision in force; changes wake whoever waits on it (the scheduler).
    revision_changes: tokio::sync::watch::Sender<i64>,
    /// When wrong link codes were last tried, to pause guessing.
    link_failures: std::sync::Mutex<Vec<std::time::Instant>>,
}

/// Reminder state and delivery for one request or tick.
struct NotifyRuntime {
    store: Arc<dyn NotifyStorage>,
    channels: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    settings: DeliverySettings,
}

/// What one scheduler tick did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReminderTickReport {
    /// Reminders recorded for the first time on this tick.
    pub new_reminders: usize,
    /// When something next comes due: a set reminder or an entry's schedule.
    pub next_wake: Option<DateTime<Utc>>,
    pub delivery: DeliveryReport,
}

/// Replacements for configured parts, for tests and embedded use.
#[derive(Default)]
pub struct ServiceOptions {
    /// Models to use instead of the configured ones.
    pub router: Option<ModelRouter>,
    /// Channels that replace configured ones of the same name.
    pub channels: BTreeMap<String, Arc<dyn DeliveryChannel>>,
}

/// How [`build_runtime`] treats parts that fail: refuse the configuration
/// (an admin change) or log and continue without them (startup, so a bad
/// setting can still be fixed through the admin API).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Strictness {
    Strict,
    Lenient,
}

pub(crate) const SYSTEM_ACTOR: &str = "system";
pub(crate) const BOOTSTRAP_ADMIN_ID: &str = "admin";
const BOOTSTRAP_TOKEN_ID: &str = "admin";

impl MnemosyneService {
    /// Opens the service in `state_dir`. Its configuration lives in the
    /// state's databases and changes only through the admin API. On first
    /// start, creates an admin principal and writes its token to
    /// `admin.token`; the returned path says when that happened.
    pub async fn open(
        state_dir: &Path,
        options: ServiceOptions,
    ) -> Result<(Self, Option<PathBuf>), ServerError> {
        std::fs::create_dir_all(state_dir).map_err(|error| {
            ServerError::Config(format!(
                "cannot create state directory `{}`: {error}",
                state_dir.display()
            ))
        })?;
        let service = Self::assemble(StatePaths::in_directory(state_dir), options, None).await?;
        let admin_token = service.ensure_admin().await?;
        Ok((service, admin_token))
    }

    /// Issues a fresh admin token into `admin.token`, creating an admin
    /// principal if none is left. For recovery while the server is stopped.
    pub async fn reset_admin_token(state_dir: &Path) -> Result<PathBuf, ServerError> {
        let paths = StatePaths::in_directory(state_dir);
        let policy = TursoPolicyStore::open(&paths.policy_db).await?;
        policy.migrate().await?;
        let admin_id = match policy
            .list_principals()
            .await?
            .into_iter()
            .find(|principal| principal.admin && principal.kind == PrincipalKind::User)
        {
            Some(principal) => principal.principal_id,
            None => {
                policy
                    .upsert_principal(
                        &Principal::new(BOOTSTRAP_ADMIN_ID, "Administrator", PrincipalKind::User)
                            .with_admin(true),
                    )
                    .await?;
                BOOTSTRAP_ADMIN_ID.to_owned()
            }
        };
        write_admin_token(&policy, &paths.admin_token, &admin_id).await?;
        Ok(paths.admin_token)
    }

    /// Opens the service from a [`ServerConfig`] (tests, embedding): its
    /// access lists are loaded into the policy database and its settings
    /// become the configuration revision in force.
    pub async fn from_config(config: &ServerConfig) -> Result<Self, ServerError> {
        Self::from_config_with_options(config, ServiceOptions::default()).await
    }

    /// Like [`Self::from_config`], with the models supplied by the caller.
    pub async fn from_config_with_models(
        config: &ServerConfig,
        router: ModelRouter,
    ) -> Result<Self, ServerError> {
        Self::from_config_with_channels(config, router, BTreeMap::new()).await
    }

    /// Like [`Self::from_config_with_models`]; `channels` replace configured
    /// delivery channels of the same name.
    pub async fn from_config_with_channels(
        config: &ServerConfig,
        router: ModelRouter,
        channels: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    ) -> Result<Self, ServerError> {
        Self::from_config_with_options(
            config,
            ServiceOptions {
                router: Some(router),
                channels,
            },
        )
        .await
    }

    pub async fn from_config_with_options(
        config: &ServerConfig,
        options: ServiceOptions,
    ) -> Result<Self, ServerError> {
        config.validate()?;
        Self::assemble(StatePaths::for_server_config(config), options, Some(config)).await
    }

    async fn assemble(
        paths: StatePaths,
        options: ServiceOptions,
        seed: Option<&ServerConfig>,
    ) -> Result<Self, ServerError> {
        let master_key = MasterKey::load_or_create(&paths.master_key)?;
        let config_store = ConfigStore::open(&paths.config_db, master_key).await?;
        config_store.migrate().await?;

        let policy_store = TursoPolicyStore::open(&paths.policy_db).await?;
        policy_store.migrate().await?;

        let index_store: Arc<dyn IndexStorage> = Arc::new(TursoIndex::open(&paths.index_db).await?);
        index_store.migrate().await?;

        let jobs = Arc::new(TursoJobQueue::open(&paths.jobs_db).await?);
        // Jobs running when the server stopped start again from the top.
        let interrupted = jobs.requeue_interrupted().await?;
        if interrupted > 0 {
            eprintln!("ingest: {interrupted} interrupted jobs queued again");
        }

        let notify_store: Option<Arc<dyn NotifyStorage>> = match &paths.notify_db {
            Some(path) => {
                let store = TursoNotifyStore::open(path).await?;
                store.migrate().await?;
                Some(Arc::new(store))
            }
            None => None,
        };

        if let Some(config) = seed {
            import_access(&policy_store, config).await?;
            if let Some(store) = &notify_store {
                for preference in &config.notify.preferences {
                    store
                        .seed_preference(&preference.clone().normalize()?)
                        .await?;
                }
            }
        }

        let stored = config_store.latest::<ServiceSettings>().await?;
        let stored = match (stored, seed) {
            (Some(stored), None) => stored,
            (stored, seed) => {
                let settings = match seed {
                    Some(config) => ServiceSettings::from_server_config(config)?,
                    None => ServiceSettings {
                        spaces: existing_space_repositories(&paths),
                        ..ServiceSettings::default()
                    },
                };
                let unchanged = stored.as_ref().is_some_and(|stored| {
                    serde_json::to_value(&stored.document).ok()
                        == serde_json::to_value(&settings).ok()
                });
                match stored {
                    Some(stored) if unchanged => stored,
                    stored => {
                        settings.validate(&paths)?;
                        let revision = config_store
                            .commit(ConfigChange {
                                based_on: stored.map(|stored| stored.revision.revision),
                                document: &settings,
                                secrets: &BTreeMap::new(),
                                actor: SYSTEM_ACTOR,
                                summary: if seed.is_some() {
                                    "Loaded from the server configuration"
                                } else if settings.spaces.is_empty() {
                                    "Initial configuration"
                                } else {
                                    "Initial configuration, adopting the repositories in `spaces/`"
                                },
                            })
                            .await?;
                        StoredConfiguration {
                            revision,
                            document: settings,
                        }
                    }
                }
            }
        };

        let stored = adopt_moved_spaces(&config_store, &paths, stored).await?;

        let secrets = config_store.secrets().await?;
        let runtime = build_runtime(
            RuntimeInputs {
                index: &index_store,
                paths: &paths,
                router_override: options.router.as_ref(),
                channel_overrides: &options.channels,
                strictness: Strictness::Lenient,
            },
            stored.revision,
            stored.document,
            &secrets,
            None,
        )
        .await?;
        for problem in &runtime.problems {
            eprintln!("configuration problem: {problem}");
        }

        let raw_archive = match &paths.raw_archive {
            Some(path) => Some(Arc::new(RawArchive::open(path)?)),
            None => None,
        };
        let pipeline = IngestPipeline::new(
            raw_archive,
            runtime.router.clone(),
            index_store.clone(),
            runtime.settings.ingest.clone(),
        );
        pipeline.reconfigure(
            runtime.router.clone(),
            runtime.settings.ingest.clone(),
            runtime.catalog.clone(),
        );

        let service = Self {
            paths,
            index: index_store,
            policy: Arc::new(policy_store),
            config_store,
            pipeline,
            notify_store,
            router_override: options.router,
            channel_overrides: options.channels,
            revision_changes: tokio::sync::watch::Sender::new(runtime.revision.revision),
            runtime: std::sync::RwLock::new(Arc::new(runtime)),
            reconfigure_lock: tokio::sync::Mutex::new(()),
            reminder_changes: tokio::sync::Notify::new(),
            jobs,
            job_changes: tokio::sync::Notify::new(),
            conflict_checks: tokio::sync::Notify::new(),
            link_failures: std::sync::Mutex::new(Vec::new()),
        };
        // Links written before the server stored them in full get upgraded
        // once; afterwards every write stores them in full.
        let upgraded = service.write_short_links_in_full().await?;
        if upgraded > 0 {
            eprintln!("wrote the links of {upgraded} entries in full ([[space/path]])");
        }
        Ok(service)
    }

    /// On first start (no admin user yet), creates the `admin` principal and
    /// writes a token covering every space and operation to `admin.token`.
    async fn ensure_admin(&self) -> Result<Option<PathBuf>, ServerError> {
        let has_admin = self
            .policy
            .list_principals()
            .await?
            .iter()
            .any(|principal| principal.admin && principal.kind == PrincipalKind::User);
        if has_admin {
            return Ok(None);
        }
        self.policy
            .upsert_principal(
                &Principal::new(BOOTSTRAP_ADMIN_ID, "Administrator", PrincipalKind::User)
                    .with_admin(true),
            )
            .await?;
        write_admin_token(
            self.policy.as_ref(),
            &self.paths.admin_token,
            BOOTSTRAP_ADMIN_ID,
        )
        .await?;
        Ok(Some(self.paths.admin_token.clone()))
    }

    /// The configuration snapshot in force.
    pub(crate) fn runtime(&self) -> Arc<Runtime> {
        self.runtime.read().expect("runtime lock poisoned").clone()
    }

    /// Applies `change` to the settings in force, checks the result, builds
    /// the spaces, models and channels it describes, and only then commits it
    /// (with `secret_changes`) as a new revision and puts it in force. One
    /// change at a time; requests keep running on the previous snapshot.
    pub(crate) async fn reconfigure(
        &self,
        actor: &str,
        summary: &str,
        secret_changes: BTreeMap<String, SecretChange>,
        change: impl FnOnce(&mut ServiceSettings) -> Result<(), ServerError>,
    ) -> Result<Revision, ServerError> {
        let _guard = self.reconfigure_lock.lock().await;
        let current = self.runtime();
        let mut settings = current.settings.clone();
        change(&mut settings)?;
        settings.validate(&self.paths)?;

        let mut secrets = self.config_store.secrets().await?;
        for (name, secret_change) in &secret_changes {
            match secret_change {
                SecretChange::Set(value) => {
                    secrets.insert(name.clone(), value.clone());
                }
                SecretChange::Remove => {
                    secrets.remove(name);
                }
            }
        }
        let mut next = build_runtime(
            RuntimeInputs {
                index: &self.index,
                paths: &self.paths,
                router_override: self.router_override.as_ref(),
                channel_overrides: &self.channel_overrides,
                strictness: Strictness::Strict,
            },
            current.revision.clone(),
            settings,
            &secrets,
            Some(&current),
        )
        .await?;

        let revision = self
            .config_store
            .commit(ConfigChange {
                based_on: Some(current.revision.revision),
                document: &next.settings,
                secrets: &secret_changes,
                actor,
                summary,
            })
            .await?;
        next.revision = revision.clone();
        self.pipeline.reconfigure(
            next.router.clone(),
            next.settings.ingest.clone(),
            next.catalog.clone(),
        );
        *self.runtime.write().expect("runtime lock poisoned") = Arc::new(next);
        self.revision_changes.send_replace(revision.revision);
        Ok(revision)
    }

    /// Fires whenever a new configuration revision is put in force.
    pub fn watch_revisions(&self) -> tokio::sync::watch::Receiver<i64> {
        self.revision_changes.subscribe()
    }

    /// How often the reminder scheduler should tick now; `None` when
    /// reminders are not available.
    pub fn reminder_tick_period(&self) -> Option<std::time::Duration> {
        self.notify_store.as_ref()?;
        Some(std::time::Duration::from_secs(
            self.runtime().settings.reminders.tick_seconds.get(),
        ))
    }

    pub fn policy(&self) -> &Arc<dyn PolicyStorage> {
        &self.policy
    }

    pub fn index(&self) -> &Arc<dyn IndexStorage> {
        &self.index
    }

    pub fn space_repository(&self, space_id: &SpaceId) -> Option<Arc<SpaceRepository>> {
        self.runtime().spaces.get(space_id).cloned()
    }

    /// Describes the caller's token: principal, spaces with their role, and
    /// the operations both the token and the role allow. Reveals nothing
    /// about spaces the caller is not a member of.
    pub async fn session(&self, raw_token: Option<&str>) -> Result<SessionView, ServerError> {
        let authenticated = self
            .policy
            .authenticate(raw_token, Operation::Read, None, Some("session"))
            .await?;
        let principal_id = &authenticated.principal.principal_id;
        let display_names: BTreeMap<String, String> = self
            .policy
            .list_principals()
            .await?
            .into_iter()
            .map(|principal| (principal.principal_id, principal.display_name))
            .collect();
        let mut spaces = Vec::new();
        for space_id in &self.runtime().space_ids {
            if !authenticated.covers_space(space_id) {
                continue;
            }
            let Some(role) = self.policy.get_membership(space_id, principal_id).await? else {
                continue;
            };
            let definition = self.policy.get_role(&role).await?;
            let operations = authenticated
                .allowed_operations
                .iter()
                .copied()
                .filter(|operation| {
                    definition
                        .as_ref()
                        .is_some_and(|definition| definition.allows(*operation))
                })
                .collect();
            let members = self
                .policy
                .list_memberships(Some(space_id))
                .await?
                .into_iter()
                .map(|membership| SpaceMemberView {
                    display_name: display_names
                        .get(&membership.principal_id)
                        .cloned()
                        .unwrap_or_else(|| membership.principal_id.clone()),
                    principal_id: membership.principal_id,
                    role: membership.role,
                })
                .collect();
            spaces.push(SessionSpaceView {
                space_id: space_id.clone(),
                role,
                operations,
                members,
            });
        }
        let is_admin = authenticated.principal.kind == PrincipalKind::User
            && authenticated.principal.admin
            && authenticated
                .allowed_operations
                .contains(&Operation::Administer);
        let personal_operations = if authenticated.principal.kind == PrincipalKind::User {
            authenticated
                .allowed_operations
                .iter()
                .copied()
                .filter(|operation| !operation.is_space_scoped())
                .filter(|operation| *operation != Operation::Administer || is_admin)
                .collect()
        } else {
            Default::default()
        };
        Ok(SessionView {
            principal: authenticated.principal,
            token_id: authenticated.token_id,
            token_operations: authenticated.allowed_operations,
            personal_operations,
            spaces,
            reminders_available: self.notify_store.is_some(),
            admin: is_admin,
            entry_types: self.runtime().catalog.types().to_vec(),
        })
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
                &self.runtime().space_ids,
                Operation::Search,
                Some(&target_summary),
            )
            .await?;

        let as_of_date = request
            .as_of_date
            .unwrap_or_else(|| Utc::now().date_naive());
        let page = Page::new(request.offset, request.limit, DEFAULT_SEARCH_LIMIT);

        // Private spaces are compared with a vector from the private model;
        // the query goes to a model only when a space searched uses it. An
        // unavailable embedder degrades search to lexical-only.
        let runtime = self.runtime();
        let private_spaces: BTreeSet<SpaceId> = authorized_spaces
            .iter()
            .filter(|space_id| runtime.is_private(space_id))
            .cloned()
            .collect();
        let has_text = !request.query.trim().is_empty();
        let embed_query = |embedder: &Option<Arc<dyn TextEmbedder>>, wanted: bool| {
            let embedder = embedder.clone().filter(|_| wanted && has_text);
            let query = request.query.clone();
            async move {
                match embedder {
                    Some(provider) => provider.embed(&query).await.ok(),
                    None => None,
                }
            }
        };
        let query_embedding = embed_query(
            &runtime.embedder,
            private_spaces.len() < authorized_spaces.len(),
        )
        .await;
        let private_query_embedding =
            embed_query(&runtime.private_embedder, !private_spaces.is_empty()).await;

        let mut search_query =
            SearchQuery::new(authorized_spaces.clone(), request.query, as_of_date);
        search_query.query_embedding = query_embedding;
        search_query.private_query_embedding = private_query_embedding;
        search_query.private_spaces = private_spaces;
        search_query.entry_types = request.entry_types.into_iter().map(String::from).collect();
        search_query.include_inbox = request.include_inbox;
        search_query.include_archived = request.include_archived;
        search_query.limit = page.read_up_to();

        let raw_hits = self.index.search(&search_query).await?;
        let hits: Vec<SearchHitView> = raw_hits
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
        let (hits, page) = page.cut(hits);

        Ok(SearchResponse {
            spaces_searched: authorized_spaces,
            hits,
            page,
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
            .authorize(raw_token, &space_id, Operation::Read, raw_entry_path)
            .await?;

        let entry_path = EntryPath::new(raw_entry_path)?;
        let repository = self.require_space(&space_id)?;
        let document = read_entry_or_index_file(&repository, &entry_path)?;
        let neighborhood = self.index.neighborhood(&space_id, &entry_path).await?;

        // Links lead into other spaces only for readers of those spaces.
        let space_ids = self.runtime().space_ids.clone();
        let is_space = |candidate: &str| space_ids.iter().any(|known| known.as_str() == candidate);
        let mut readable = BTreeMap::from([(space_id.clone(), true)]);
        let mut links = BTreeMap::new();
        for written in extract_links(&document.body) {
            let target = resolve_link_target(&written, &space_id, is_space);
            let leads_to = self
                .may_read(&authenticated, &target.space, &mut readable)
                .await?
                .then(|| format!("{}/{}.md", target.space, normalize_link_target(target.path)));
            links.insert(written.trim().to_owned(), leads_to);
        }
        let mut outgoing = Vec::new();
        for written in neighborhood.outgoing_targets {
            let target = resolve_link_target(&written, &space_id, is_space);
            if self
                .may_read(&authenticated, &target.space, &mut readable)
                .await?
            {
                let full = format!("{}/{}", target.space, target.path);
                if !outgoing.contains(&full) {
                    outgoing.push(full);
                }
            }
        }
        // Candidates name this entry by text; keep those that really lead here.
        let relative = normalize_link_target(entry_path.as_str());
        let mut backlinks = Vec::new();
        for link in neighborhood.incoming {
            let target = resolve_link_target(&link.target, &link.space_id, is_space);
            let leads_here =
                target.space == space_id && normalize_link_target(target.path) == relative;
            if leads_here
                && self
                    .may_read(&authenticated, &link.space_id, &mut readable)
                    .await?
            {
                let full = format!("{}/{}", link.space_id, link.source);
                if !backlinks.contains(&full) {
                    backlinks.push(full);
                }
            }
        }

        Ok(document_to_entry_view(
            space_id,
            &entry_path,
            document,
            outgoing,
            backlinks,
            links,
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
        let fields = request.into_fields();
        let audit_target = fields
            .target_path
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        let authenticated = self
            .authorize(raw_token, &space_id, Operation::WriteInbox, &audit_target)
            .await?;
        let repository = self.require_space(&space_id)?;
        let principal_id = authenticated.principal.principal_id.clone();

        self.require_entry_type(fields.entry_type.as_str())?;
        if fields.remind.is_some()
            && !self
                .runtime()
                .catalog
                .has_schedules(fields.entry_type.as_str())
        {
            return Err(ServerError::BadRequest(format!(
                "`remind` needs an entry type with schedules; `{}` has none",
                fields.entry_type
            )));
        }
        if (fields.due.is_some() || fields.assignee.is_some())
            && !self
                .runtime()
                .catalog
                .has_due_dates(fields.entry_type.as_str())
        {
            return Err(ServerError::BadRequest(format!(
                "`due` and `assignee` need an entry type with due dates; `{}` has none",
                fields.entry_type
            )));
        }
        let attribution = fields
            .attribution
            .unwrap_or(match authenticated.principal.kind {
                PrincipalKind::Agent => ClaimAttribution::AiInferred,
                PrincipalKind::User => ClaimAttribution::StatedByOwner,
            });
        let mut proposal = Proposal::new(
            fields.entry_type.to_string(),
            fields.title.to_string(),
            self.with_full_links(&space_id, fields.body.as_str())?,
            attribution,
        );
        proposal.sources = fields.sources.into_iter().map(String::from).collect();
        proposal.normalize_and_check()?;
        if proposal.sources.is_empty() {
            proposal.sources = vec![format!("api:{principal_id}")];
        }
        proposal.stale_after = fields.stale_after;
        proposal.due = fields.due;
        proposal.target_path = fields.target_path.map(|path| path.to_string());
        if let Some(assignee) = fields.assignee {
            proposal.extra.insert(
                keys::ASSIGNEE.to_owned(),
                YamlValue::String(assignee.to_string()),
            );
        }
        if let Some(remind) = fields.remind {
            proposal.extra.insert(
                keys::REMIND.to_owned(),
                YamlValue::String(remind.to_string()),
            );
        }
        if let Some(until) = fields.remind_until {
            proposal.extra.insert(
                keys::REMIND_UNTIL.to_owned(),
                YamlValue::String(until.to_string()),
            );
        }
        for (key, json_value) in fields.extra {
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
        let target = self.space_target(&space_id, &repository);
        let report = self
            .pipeline
            .propose_batch(
                &target,
                &principal_id,
                vec![proposal],
                &commit_message,
                ConflictCheck::Later,
            )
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
            conflict_check_pending: false,
            warnings: report.warnings,
        };
        if let Some(proposed) = report.proposed.into_iter().next() {
            response.inbox_path = Some(proposed.inbox_path);
            response.target_path = Some(proposed.target_path);
            response.conflicts_with = proposed.conflicts_with;
            response.refines = proposed.refines;
            response.conflict_check_pending = proposed.conflict_check_pending;
            if proposed.conflict_check_pending {
                self.conflict_checks.notify_one();
            }
        } else if let Some(duplicate) = report.duplicates.into_iter().next() {
            response.outcome = ProposalOutcome::Duplicate;
            response.duplicate_of = Some(duplicate.existing_path);
            response.duplicate_reason = Some(duplicate.reason);
        }
        Ok(response)
    }

    /// Where Accept puts an inbox entry unless told otherwise: the path the
    /// proposal asked for, or its type's folder.
    fn default_destination(
        &self,
        inbox_path: &EntryPath,
        recorded_target: Option<&str>,
        entry_type: &str,
    ) -> Result<EntryPath, ServerError> {
        if let Some(recorded) = recorded_target {
            return Ok(validate_promoted_path(recorded)?);
        }
        Ok(match inbox_path.as_str().strip_prefix(INBOX_FOLDER) {
            Some(stripped) => {
                let folder = self.runtime().catalog.folder_for(entry_type).to_owned();
                EntryPath::new(&format!("{folder}/{stripped}"))?
            }
            None => inbox_path.clone(),
        })
    }

    pub async fn list_inbox(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
        query: PageQuery,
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
            let target_path = extra_text(extra, keys::TARGET_PATH);
            // Accept never overwrites: say so before anyone tries.
            let destination = self
                .default_destination(
                    &path,
                    target_path.as_deref(),
                    &document.frontmatter.entry_type,
                )
                .ok();
            let destination_exists = destination.as_ref().is_some_and(|destination| {
                *destination != path && path_exists(&repository, destination)
            });
            items.push(InboxItemView {
                path: path.to_string(),
                destination: destination.map(|destination| destination.to_string()),
                destination_exists,
                target_path,
                entry_type: document.frontmatter.entry_type.clone(),
                title: document.frontmatter.title.clone(),
                attribution: extract_attribution(&document.frontmatter),
                author: document.frontmatter.author.clone(),
                sources: document.frontmatter.sources.clone(),
                stale_after: document.frontmatter.stale_after,
                due: extract_due_date(&document.frontmatter),
                assignee: extra_text(extra, keys::ASSIGNEE),
                quotes: extra_text_list(extra, keys::QUOTES),
                speaker: extra_text(extra, keys::SPEAKER),
                confidence: extra.get(keys::CONFIDENCE).and_then(YamlValue::as_f64),
                extracted_by: extra_text(extra, keys::EXTRACTED_BY),
                conflicts_with: extra_text_list(extra, keys::CONFLICTS_WITH),
                refines: extra_text(extra, keys::REFINES),
                conflict_check_pending: extra.contains_key(keys::CONFLICT_CHECK),
                body: document.body,
            });
        }

        let (items, page) = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE).cut(items);
        Ok(ListInboxResponse {
            space_id,
            items,
            page,
        })
    }

    pub async fn review_inbox(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
        request: ReviewInboxRequest,
    ) -> Result<ReviewInboxResponse, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        let (inbox_path, action) = request.into_action();
        let authenticated = self
            .authorize(
                raw_token,
                &space_id,
                Operation::ReviewInbox,
                inbox_path.as_str(),
            )
            .await?;
        if let ReviewAction::Edit(edits) = &action
            && edits.is_empty()
        {
            return Err(ServerError::BadRequest(
                "an edit needs at least one changed field".to_owned(),
            ));
        }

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
            repository: &repository,
            inbox_path,
            document,
            reviewer: authenticated.principal.principal_id,
        };
        match action {
            ReviewAction::Accept(edits) => self.accept_inbox(review, edits).await,
            ReviewAction::Reject => self.reject_inbox(review).await,
            ReviewAction::Edit(edits) => self.edit_inbox(review, edits).await,
            ReviewAction::Merge { merge_into, body } => {
                self.merge_inbox(review, merge_into, body).await
            }
        }
    }

    /// Promotes the entry to its target path. If it contradicts live entries,
    /// those become `contested` and so does the accepted entry: both are kept
    /// and point at each other until someone resolves the conflict.
    async fn accept_inbox(
        &self,
        review: InboxReview<'_>,
        edits: EntryEdits,
    ) -> Result<ReviewInboxResponse, ServerError> {
        let InboxReview {
            space_id,
            repository,
            inbox_path,
            mut document,
            reviewer,
        } = review;
        self.apply_review_edits(&mut document, &edits)?;

        document.frontmatter.extra.remove(keys::CONFLICT_CHECK);
        let recorded_target = document
            .frontmatter
            .extra
            .remove(keys::TARGET_PATH)
            .and_then(|value| value.as_str().map(ToOwned::to_owned));
        let destination_path = if let Some(explicit) = &edits.destination_path {
            validate_promoted_path(explicit.as_str())?
        } else {
            self.default_destination(
                &inbox_path,
                recorded_target.as_deref(),
                &document.frontmatter.entry_type,
            )?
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

        document.body = self.with_full_links(&space_id, &document.body)?;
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
        let embeddings = self.embed_documents(&space_id, &reindex).await;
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
        document.frontmatter.extra.remove(keys::CONFLICT_CHECK);
        document.frontmatter.status = Some(next_status.as_str().to_owned());
        set_text(
            &mut document.frontmatter.extra,
            keys::REVIEWED_BY,
            &reviewer,
        );

        let reindex = vec![(archived_path.clone(), document.clone())];
        let embeddings = self.embed_documents(&space_id, &reindex).await;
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
        edits: EntryEdits,
    ) -> Result<ReviewInboxResponse, ServerError> {
        let InboxReview {
            space_id,
            repository,
            inbox_path,
            mut document,
            reviewer,
        } = review;
        self.apply_review_edits(&mut document, &edits)?;
        if let Some(destination) = &edits.destination_path {
            let destination = validate_promoted_path(destination.as_str())?;
            set_text(
                &mut document.frontmatter.extra,
                keys::TARGET_PATH,
                destination.as_str(),
            );
        }

        document.body = self.with_full_links(&space_id, &document.body)?;
        let reindex = vec![(inbox_path.clone(), document.clone())];
        let embeddings = self.embed_documents(&space_id, &reindex).await;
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
        merge_into: EntryPath,
        merged_body: Option<Text>,
    ) -> Result<ReviewInboxResponse, ServerError> {
        let InboxReview {
            space_id,
            repository,
            inbox_path,
            mut document,
            reviewer,
        } = review;
        let target_path = validate_promoted_path(merge_into.as_str())?;
        let mut target = repository.read(&target_path)?;
        if target.frontmatter.status.as_deref() == Some(LifecycleStatus::Archived.as_str()) {
            return Err(ServerError::Conflict(format!(
                "cannot merge into archived entry `{target_path}`"
            )));
        }

        target.body = match merged_body.map(Text::into_string) {
            Some(mut merged_body) => {
                if !merged_body.is_empty() && !merged_body.ends_with('\n') {
                    merged_body.push('\n');
                }
                merged_body
            }
            None => format!("{}\n\n{}", target.body.trim_end(), document.body),
        };
        target.body = self.with_full_links(&space_id, &target.body)?;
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
        document.frontmatter.extra.remove(keys::CONFLICT_CHECK);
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
        let embeddings = self.embed_documents(&space_id, &reindex).await;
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

    /// Asks the space's chat model (the private one for a private space) to
    /// combine an inbox proposal with an existing entry. Nothing is written:
    /// the draft is offered as the `body` of a later `merge` review.
    pub async fn draft_merge(
        &self,
        raw_token: Option<&str>,
        raw_space_id: &str,
        request: MergeDraftRequest,
    ) -> Result<MergeDraftResponse, ServerError> {
        let space_id = SpaceId::new(raw_space_id)?;
        self.authorize(
            raw_token,
            &space_id,
            Operation::ReviewInbox,
            request.inbox_path.as_str(),
        )
        .await?;
        let repository = self.require_space(&space_id)?;
        let proposal = repository.read(&request.inbox_path)?;
        if proposal.frontmatter.status.as_deref() != Some(LifecycleStatus::Inbox.as_str()) {
            return Err(ServerError::Conflict(format!(
                "entry `{}` is not waiting in the inbox",
                request.inbox_path
            )));
        }
        let target_path = validate_promoted_path(request.merge_into.as_str())?;
        let target = repository.read(&target_path)?;
        if target.frontmatter.status.as_deref() == Some(LifecycleStatus::Archived.as_str()) {
            return Err(ServerError::Conflict(format!(
                "cannot merge into archived entry `{target_path}`"
            )));
        }

        let runtime = self.runtime();
        let model = runtime.router.chat_model(runtime.is_private(&space_id))?;
        let chat_request = prompts::merge_request(
            &offered_entry(target_path.as_str(), &target),
            &offered_entry(request.inbox_path.as_str(), &proposal),
        );
        let response = model.complete(&chat_request).await?;
        let body = prompts::parse_merge_draft(&response.text)?;
        Ok(MergeDraftResponse {
            space_id,
            inbox_path: request.inbox_path.to_string(),
            merge_into: target_path.to_string(),
            body,
            drafted_by: format!("{}/{}", response.provider, response.model),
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
                &self.runtime().space_ids,
                Operation::ListCommitments,
                Some("type:commitment"),
            )
            .await?;

        let catalog = self.runtime().catalog.clone();
        let mut commitments = Vec::new();
        for space_id in &authorized_spaces {
            let repository = self.require_space(space_id)?;
            for (path, document) in repository.read_all_entries()? {
                if !catalog.has_due_dates(&document.frontmatter.entry_type) {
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
        let (commitments, page) = options.page.cut(commitments);

        Ok(ListCommitmentsResponse {
            spaces: authorized_spaces,
            commitments,
            page,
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
                request.path.as_str(),
            )
            .await?;
        let path = request.path;
        let repository = self.require_space(&space_id)?;
        let space_lock = self.pipeline.space_lock(&space_id);
        let _guard = space_lock.lock().await;
        let mut document = repository.read(&path)?;

        if !self
            .runtime()
            .catalog
            .has_due_dates(&document.frontmatter.entry_type)
        {
            return Err(ServerError::BadRequest(format!(
                "entry `{path}` is a `{}`, a type without due dates, so it cannot be completed",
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
        let (completed, message) = if let CommitmentChange::Complete { on } = request.change {
            let completed_on = on.unwrap_or_else(|| Utc::now().date_naive());
            set_text(
                &mut document.frontmatter.extra,
                keys::COMPLETED,
                &completed_on.to_string(),
            );
            (
                Some(completed_on),
                format!("Complete commitment `{path}` on {completed_on} (by {actor})"),
            )
        } else {
            document.frontmatter.extra.remove(keys::COMPLETED);
            (None, format!("Reopen commitment `{path}` (by {actor})"))
        };

        if completed != previous {
            let reindex = vec![(path.clone(), document.clone())];
            let embeddings = self.embed_documents(&space_id, &reindex).await;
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
        self.preference_view(&runtime, &principal_id).await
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
            .find(|space_id| !self.runtime().spaces.contains_key(*space_id))
        {
            return Err(ServerError::BadRequest(format!(
                "space `{unknown}` is not configured"
            )));
        }
        runtime.store.set_preference(&preference).await?;
        self.preference_view(&runtime, &principal_id).await
    }

    /// The caller's most recent reminders, newest first, limited to spaces
    /// the token and the caller's current memberships still cover.
    pub async fn list_reminders(
        &self,
        raw_token: Option<&str>,
        query: RemindersQueryParams,
    ) -> Result<ListRemindersResponse, ServerError> {
        // A user's own reminders, or those of the user an agent works for.
        let reminders::ReminderOwner {
            caller: authenticated,
            owner,
        } = self.reminder_owner(raw_token).await?;
        let runtime = self.notify_runtime()?;
        let principal_id = &owner.principal_id;
        let page = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE);

        // Reminders of spaces the caller can no longer read are left out, so
        // read further until the page is full or the log ends.
        let mut readable_spaces = BTreeMap::new();
        let mut read_up_to = page.read_up_to();
        let reminders = loop {
            let records = runtime
                .store
                .list_reminders(principal_id, read_up_to)
                .await?;
            let log_ended = records.len() < read_up_to;
            let mut reminders = Vec::new();
            for record in records {
                // Reminders about no entry are always the caller's own.
                let readable = match record.event.space_id.clone() {
                    None => true,
                    Some(space_id) => match readable_spaces.get(&space_id) {
                        Some(readable) => *readable,
                        None => {
                            let readable = authenticated.covers_space(&space_id)
                                && self
                                    .member_may_list_commitments(&space_id, principal_id)
                                    .await?;
                            readable_spaces.insert(space_id, readable);
                            readable
                        }
                    },
                };
                if readable {
                    reminders.push(record);
                }
            }
            if log_ended || reminders.len() >= page.read_up_to() {
                break reminders;
            }
            read_up_to *= 2;
        };
        let (reminders, page) = page.cut(reminders);
        Ok(ListRemindersResponse { reminders, page })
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
        let mut scheduled: BTreeMap<SpaceId, Vec<ScheduledEntry>> = BTreeMap::new();
        let mut new_reminders = 0;
        let mut next_wake: Option<DateTime<Utc>> = None;
        let max_age = chrono::Duration::hours(i64::from(
            self.runtime()
                .settings
                .reminders
                .max_delivery_age_hours
                .get(),
        ));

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
            let mut owes_commitments = false;
            for space_id in &self.runtime().space_ids {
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
                    owes_commitments = true;
                    if let Some(event) = plan_reminder(commitment, &preference, now)
                        && runtime
                            .store
                            .record_event(
                                &event,
                                &preference
                                    .channels
                                    .iter()
                                    .map(ToString::to_string)
                                    .collect::<Vec<_>>(),
                            )
                            .await?
                    {
                        new_reminders += 1;
                    }
                }
                if !scheduled.contains_key(space_id) {
                    let entries = self.scheduled_entries(space_id)?;
                    scheduled.insert(space_id.clone(), entries);
                }
                for entry in &scheduled[space_id] {
                    if !assignee_matches(
                        entry.assignee.as_deref(),
                        &principal.principal_id,
                        &principal.display_name,
                    ) {
                        continue;
                    }
                    if let Some(event) = plan_scheduled(entry, &preference, now, max_age)
                        && runtime
                            .store
                            .record_event(
                                &event,
                                &preference
                                    .channels
                                    .iter()
                                    .map(ToString::to_string)
                                    .collect::<Vec<_>>(),
                            )
                            .await?
                    {
                        new_reminders += 1;
                    }
                    next_wake =
                        earliest(next_wake, next_scheduled(entry, preference.timezone, now));
                }
            }
            // Commitment reminders open at the delivery time: wake for it.
            if owes_commitments {
                next_wake = earliest(next_wake, next_delivery_time(&preference, now));
            }
        }

        new_reminders += self.fire_set_reminders(&runtime, now, max_age).await?;
        next_wake = earliest(next_wake, runtime.store.next_set_reminder_at().await?);
        // Sent reminders and stopped set reminders are kept for 90 days.
        runtime
            .store
            .prune(now - chrono::Duration::days(REMINDER_HISTORY_DAYS))
            .await?;

        let delivery = deliver_pending(
            runtime.store.as_ref(),
            &runtime.channels,
            runtime.settings,
            now,
        )
        .await?;
        Ok(ReminderTickReport {
            new_reminders,
            next_wake,
            delivery,
        })
    }

    /// Fires set reminders that are due: one event each, on their own
    /// channels or the owner's; then the next firing, or finished. A
    /// reminder older than `max_age` (the server was down) is recorded but
    /// not pushed. A link stays only while the owner can still read it.
    async fn fire_set_reminders(
        &self,
        runtime: &NotifyRuntime,
        now: DateTime<Utc>,
        max_age: chrono::Duration,
    ) -> Result<usize, ServerError> {
        let mut fired = 0;
        for mut reminder in runtime.store.due_set_reminders(now).await? {
            let Some(due_at) = reminder.next_fire_at else {
                continue;
            };
            let owner = self.policy.get_principal(&reminder.principal_id).await?;
            if owner.is_none_or(|owner| owner.kind != PrincipalKind::User) {
                reminder.state = ManualReminderState::Cancelled;
                reminder.next_fire_at = None;
                runtime.store.put_set_reminder(&reminder).await?;
                continue;
            }
            let preference = runtime.store.get_preference(&reminder.principal_id).await?;
            let timezone = preference
                .as_ref()
                .map_or(chrono_tz::Tz::UTC, |stored| stored.preference.timezone);
            let mut event = manual_event(&reminder, due_at, timezone, now);
            if let Some(space_id) = event.space_id.clone()
                && !self
                    .member_may_read(&space_id, &reminder.principal_id)
                    .await?
            {
                event.space_id = None;
                event.entry_path = None;
            }
            let channels: Vec<String> = if now - due_at > max_age {
                Vec::new()
            } else if !reminder.channels.is_empty() {
                reminder.channels.iter().map(ToString::to_string).collect()
            } else {
                preference
                    .map(|stored| {
                        stored
                            .preference
                            .channels
                            .iter()
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            if runtime.store.record_event(&event, &channels).await? {
                fired += 1;
            }
            reminder.next_fire_at = reminder.schedule.next_after(now);
            if reminder.next_fire_at.is_none() {
                reminder.state = ManualReminderState::Finished;
            }
            runtime.store.put_set_reminder(&reminder).await?;
        }
        Ok(fired)
    }

    fn notify_runtime(&self) -> Result<NotifyRuntime, ServerError> {
        let store = self.notify_store.clone().ok_or_else(|| {
            ServerError::NotConfigured("reminders need a notify database".to_owned())
        })?;
        let runtime = self.runtime();
        Ok(NotifyRuntime {
            store,
            channels: runtime.channels.clone(),
            settings: runtime.settings.reminders.delivery_settings(),
        })
    }

    async fn authorize_notifications(
        &self,
        raw_token: Option<&str>,
        target: Option<&str>,
    ) -> Result<(NotifyRuntime, String), ServerError> {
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

    /// Whether the caller may read `space_id` (its token and its role), to
    /// decide which links to show. Remembered in `known` per request, and not
    /// audited: it filters what is shown and grants nothing.
    async fn may_read(
        &self,
        authenticated: &AuthenticatedToken,
        space_id: &SpaceId,
        known: &mut BTreeMap<SpaceId, bool>,
    ) -> Result<bool, ServerError> {
        if let Some(readable) = known.get(space_id) {
            return Ok(*readable);
        }
        let readable = authenticated.allowed_operations.contains(&Operation::Read)
            && authenticated.covers_space(space_id)
            && self.runtime().space_ids.contains(space_id)
            && match self
                .policy
                .get_membership(space_id, &authenticated.principal.principal_id)
                .await?
            {
                Some(role) => self
                    .policy
                    .get_role(&role)
                    .await?
                    .is_some_and(|definition| definition.allows(Operation::Read)),
                None => false,
            };
        known.insert(space_id.clone(), readable);
        Ok(readable)
    }

    async fn member_may_list_commitments(
        &self,
        space_id: &SpaceId,
        principal_id: &str,
    ) -> Result<bool, ServerError> {
        let Some(role) = self.policy.get_membership(space_id, principal_id).await? else {
            return Ok(false);
        };
        Ok(self
            .policy
            .get_role(&role)
            .await?
            .is_some_and(|definition| definition.allows(Operation::ListCommitments)))
    }

    /// Live, not yet completed commitments with a due date.
    fn open_commitments(&self, space_id: &SpaceId) -> Result<Vec<CommitmentDue>, ServerError> {
        let repository = self.require_space(space_id)?;
        let catalog = self.runtime().catalog.clone();
        let mut commitments = Vec::new();
        for (path, document) in repository.read_all_entries()? {
            let frontmatter = &document.frontmatter;
            if !catalog.has_due_dates(&frontmatter.entry_type) {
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

    /// Refuses entry types the server does not offer (see the type catalog).
    fn require_entry_type(&self, name: &str) -> Result<(), ServerError> {
        let runtime = self.runtime();
        if runtime.catalog.get(name).is_some() {
            return Ok(());
        }
        let offered: Vec<&str> = runtime
            .catalog
            .types()
            .iter()
            .map(|definition| definition.name.as_str())
            .collect();
        Err(ServerError::BadRequest(format!(
            "unknown entry type `{name}`; this server offers: {}",
            offered.join(", ")
        )))
    }

    /// Checks an edited type against the catalog, then applies the edits.
    fn apply_review_edits(
        &self,
        document: &mut Document,
        edits: &EntryEdits,
    ) -> Result<(), ServerError> {
        if let Some(entry_type) = &edits.entry_type {
            self.require_entry_type(entry_type.as_str())?;
        }
        apply_entry_edits(document, edits);
        Ok(())
    }

    pub(crate) fn require_space(
        &self,
        space_id: &SpaceId,
    ) -> Result<Arc<SpaceRepository>, ServerError> {
        self.runtime()
            .spaces
            .get(space_id)
            .cloned()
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
            private: self.runtime().is_private(space_id),
        }
    }

    /// Embeds documents before a commit; a failing embedder only costs the
    /// vectors (the entries stay lexically searchable until the next rebuild).
    async fn embed_documents(
        &self,
        space_id: &SpaceId,
        documents: &[(EntryPath, Document)],
    ) -> Vec<Option<Vec<f32>>> {
        let embedder = self.runtime().embedder_for(space_id);
        let mut embeddings = Vec::with_capacity(documents.len());
        for (_, document) in documents {
            let vector = match &embedder {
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

/// An entry as a prompt shows it; untitled entries go by their path.
fn offered_entry<'a>(path: &'a str, document: &'a Document) -> OfferedEntry<'a> {
    OfferedEntry {
        entry_type: &document.frontmatter.entry_type,
        title: document.frontmatter.title.as_deref().unwrap_or(path),
        body: &document.body,
    }
}

fn apply_entry_edits(document: &mut Document, edits: &EntryEdits) {
    if let Some(entry_type) = &edits.entry_type {
        document.frontmatter.entry_type = entry_type.to_string();
    }
    if let Some(title) = &edits.title {
        document.frontmatter.title = Some(title.to_string());
    }
    if let Some(body) = &edits.body {
        document.body = format!("{}\n", body.as_str());
    }
    if let Some(stale_after) = edits.stale_after {
        document.frontmatter.stale_after = Some(stale_after);
    }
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
    free_path(repository, archived_path)
}

/// `path`, or the first of `name-2.md`, `name-3.md`, … that is free: an
/// archived proposal never collides with one archived before under the
/// same name.
fn free_path(repository: &SpaceRepository, path: EntryPath) -> Result<EntryPath, ServerError> {
    if !path_exists(repository, &path) {
        return Ok(path);
    }
    let stem = path
        .as_str()
        .strip_suffix(".md")
        .unwrap_or(path.as_str())
        .to_owned();
    for number in 2.. {
        let candidate = EntryPath::new(&format!("{stem}-{number}.md"))?;
        if !path_exists(repository, &candidate) {
            return Ok(candidate);
        }
    }
    unreachable!("some numbered name is free")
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
    links: BTreeMap<String, Option<String>>,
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
        links,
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

/// Loads a [`ServerConfig`]'s principals, memberships and tokens into the
/// policy database. Tokens keep an earlier revocation.
async fn import_access(
    policy: &dyn PolicyStorage,
    config: &ServerConfig,
) -> Result<(), ServerError> {
    for principal in &config.principals {
        policy.upsert_principal(&principal.to_principal()).await?;
    }
    for membership in &config.memberships {
        policy
            .set_membership(
                &membership.space,
                &membership.principal,
                membership.role.clone(),
            )
            .await?;
    }
    for token in &config.tokens {
        policy
            .sync_bootstrap_token(&token.resolve_new_token()?)
            .await?;
    }
    Ok(())
}

/// Issues the `admin` token for `principal_id` (every space, every
/// operation) and writes its secret to `path`, readable by the owner and
/// group only.
async fn write_admin_token(
    policy: &dyn PolicyStorage,
    path: &Path,
    principal_id: &str,
) -> Result<(), ServerError> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let secret = generate_token_secret()?;
    let token = NewToken::from_raw_secret(
        BOOTSTRAP_TOKEN_ID,
        &secret,
        principal_id,
        std::collections::BTreeSet::new(),
        Operation::all(),
    )?
    .with_all_spaces(true)
    .with_description("Admin token from admin.token");

    let temporary = path.with_extension("token.tmp");
    let write = || -> std::io::Result<()> {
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
            "cannot write the admin token to `{}`: {error}",
            path.display()
        ))
    })?;
    policy.issue_token(&token).await?;
    Ok(())
}

struct RuntimeInputs<'a> {
    index: &'a Arc<dyn IndexStorage>,
    paths: &'a StatePaths,
    router_override: Option<&'a ModelRouter>,
    channel_overrides: &'a BTreeMap<String, Arc<dyn DeliveryChannel>>,
    strictness: Strictness,
}

/// An embedding route and its provider: when they change, stored vectors
/// no longer match new ones and every space using the route is indexed again.
fn embedder_signature(
    settings: &ServiceSettings,
    private: bool,
) -> Option<(TaskRoute, Option<ProviderConfig>)> {
    let route = settings
        .llm
        .tasks
        .routes(LlmTask::embed(private))
        .first()
        .cloned()?;
    let provider = settings.llm.providers.get(&route.provider).cloned();
    Some((route, provider))
}

/// Opens the spaces, models and channels `settings` describes, reusing
/// repositories from `previous` that did not move, and brings the index up
/// to date for each space.
async fn build_runtime(
    inputs: RuntimeInputs<'_>,
    revision: Revision,
    settings: ServiceSettings,
    secrets: &BTreeMap<String, String>,
    previous: Option<&Runtime>,
) -> Result<Runtime, ServerError> {
    let strict = inputs.strictness == Strictness::Strict;
    let mut problems = Vec::new();
    let resolved = settings.with_secrets(secrets);

    let router = match inputs.router_override {
        Some(router) => router.clone(),
        None => match ModelRouter::from_config(&resolved.llm) {
            Ok(router) => router,
            Err(error) if !strict => {
                problems.push(format!("models: {error}"));
                ModelRouter::default()
            }
            Err(error) => return Err(ServerError::BadRequest(format!("models: {error}"))),
        },
    };
    let index_embedder = |private: bool| {
        router
            .embedder(private)
            .map(|model| Arc::new(IndexEmbedder::new(model)) as Arc<dyn TextEmbedder>)
    };
    let embedder = index_embedder(false);
    let private_embedder = index_embedder(true);
    // A space is indexed again when its own embedding route changes, or
    // when it moves between private and ordinary.
    let vectors_changed = |space: &SpaceConfig| {
        previous.is_some_and(|previous| {
            let was_private = previous
                .settings
                .space(space.id.as_str())
                .is_some_and(|old| old.private);
            was_private != space.private
                || embedder_signature(&previous.settings, space.private)
                    != embedder_signature(&settings, space.private)
        })
    };

    let committer = settings.committer();
    let mut spaces = BTreeMap::new();
    let mut profiles = BTreeMap::new();
    for space in &settings.spaces {
        let reused = previous
            .filter(|previous| {
                previous.settings.committer_name == settings.committer_name
                    && previous.settings.committer_email == settings.committer_email
            })
            .filter(|previous| {
                previous
                    .settings
                    .space(space.id.as_str())
                    .is_some_and(|old| old.path == space.path)
            })
            .and_then(|previous| previous.spaces.get(&space.id).cloned());
        let repository = match reused {
            Some(repository) => repository,
            None => match SpaceRepository::init_or_open(
                &inputs.paths.resolve(&space.path),
                committer.clone(),
            ) {
                Ok(repository) => Arc::new(repository),
                Err(error) if !strict => {
                    problems.push(format!("space `{}`: {error}", space.id));
                    continue;
                }
                Err(error) => {
                    return Err(ServerError::BadRequest(format!(
                        "space `{}`: {error}",
                        space.id
                    )));
                }
            },
        };
        let head_revision = repository.head_revision()?;
        let needs_rebuild = vectors_changed(space)
            || match inputs.index.watermark(&space.id).await? {
                Some(watermark) => watermark.head_revision != head_revision,
                None => true,
            };
        if needs_rebuild {
            inputs
                .index
                .rebuild_space(
                    &space.id,
                    &repository,
                    if space.private {
                        private_embedder.as_deref()
                    } else {
                        embedder.as_deref()
                    },
                )
                .await?;
        }
        spaces.insert(space.id.clone(), repository);
        profiles.insert(
            space.id.clone(),
            SpaceProfile {
                private: space.private,
                owner_names: space.owner_names.clone(),
            },
        );
    }

    let mut channels = BTreeMap::new();
    for channel in &resolved.reminders.channels {
        match channel.build() {
            Ok(built) => {
                channels.insert(channel.name.clone(), built);
            }
            Err(error) if !strict => problems.push(format!("channel `{}`: {error}", channel.name)),
            Err(error) => {
                return Err(ServerError::BadRequest(format!(
                    "channel `{}`: {error}",
                    channel.name
                )));
            }
        }
    }
    for (name, channel) in inputs.channel_overrides {
        channels.insert(name.clone(), channel.clone());
    }

    Ok(Runtime {
        revision,
        space_ids: spaces.keys().cloned().collect(),
        catalog: EntryTypeCatalog::new(settings.entry_types.clone()),
        settings,
        spaces,
        profiles,
        embedder,
        private_embedder,
        router,
        channels,
        problems,
    })
}

/// Git repositories already in the spaces directory, as spaces: a state
/// directory from before configuration lived in the database keeps its
/// spaces (their memberships are still in the policy database).
/// Points spaces whose repository is gone at `spaces/<id>` in the state
/// directory when a repository is there: the state directory moved (older
/// revisions stored absolute paths). Paths inside the state directory are
/// stored relative from then on.
async fn adopt_moved_spaces(
    config_store: &ConfigStore,
    paths: &StatePaths,
    mut stored: StoredConfiguration<ServiceSettings>,
) -> Result<StoredConfiguration<ServiceSettings>, ServerError> {
    let mut moved = Vec::new();
    for space in &mut stored.document.spaces {
        let candidate = paths.spaces_dir.join(space.id.as_str());
        let current = paths.resolve(&space.path);
        if current != candidate && !current.join(".git").is_dir() && candidate.join(".git").is_dir()
        {
            moved.push(format!("`{}`", space.id));
            space.path = paths.portable(&candidate);
        }
    }
    if moved.is_empty() {
        return Ok(stored);
    }
    let summary = format!(
        "Found the repository of {} under `spaces/` after a move",
        moved.join(", ")
    );
    let revision = config_store
        .commit(ConfigChange {
            based_on: Some(stored.revision.revision),
            document: &stored.document,
            secrets: &BTreeMap::new(),
            actor: SYSTEM_ACTOR,
            summary: &summary,
        })
        .await?;
    eprintln!("{summary}");
    Ok(StoredConfiguration {
        revision,
        document: stored.document,
    })
}

fn existing_space_repositories(paths: &StatePaths) -> Vec<crate::config::SpaceConfig> {
    let Ok(entries) = fs::read_dir(&paths.spaces_dir) else {
        return Vec::new();
    };
    let mut spaces: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join(".git").exists())
        .filter_map(|entry| {
            let space_id = SpaceId::new(entry.file_name().to_str()?).ok()?;
            Some(crate::config::SpaceConfig {
                id: space_id,
                path: paths.portable(&entry.path()),
                private: false,
                owner_names: Vec::new(),
            })
        })
        .collect();
    spaces.sort_by(|left, right| left.id.cmp(&right.id));
    spaces
}
