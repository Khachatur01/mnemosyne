use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, Utc};
use mnemosyne_config::{
    ConfigChange, ConfigStore, MasterKey, Revision, SecretChange, StoredConfiguration,
};
use mnemosyne_core::{ClaimAttribution, EntryTypeCatalog, LifecycleStatus, Text};
use mnemosyne_index::{IndexStorage, SearchQuery, TextEmbedder, TursoIndex, normalize_link_target};
use mnemosyne_ingest::inbox::{ARCHIVE_FOLDER, INBOX_FOLDER, keys, validate_promoted_path};
use mnemosyne_ingest::{ConflictCheck, IndexEmbedder, IngestPipeline, Proposal, TursoJobQueue};
use mnemosyne_llm::prompts::{self, OfferedEntry};
use mnemosyne_llm::{LlmTask, ModelRouter, ProviderConfig, TaskRoute};
use mnemosyne_notify::{
    CommitmentDue, DeliveryChannel, DeliveryReport, DeliverySettings, ManualReminderState,
    NotificationPreference, NotifyStorage, PreferenceSource, TursoNotifyStore, deliver_pending,
    manual_event, next_delivery_time, next_scheduled, plan_reminder, plan_scheduled,
};
use mnemosyne_okf::{Document, Frontmatter, OkfError, extract_links};
use mnemosyne_store::{BatchOperation, EntryPath, RawArchive, StoreError, Vault};
use serde_yaml_ng::Value as YamlValue;

use crate::api_types::{
    CommitmentChange, CommitmentView, CompleteCommitmentRequest, CompleteCommitmentResponse,
    DEFAULT_PAGE_SIZE, EntryEdits, EntryView, InboxItemView, ListCommitmentsOptions,
    ListCommitmentsResponse, ListInboxResponse, ListRemindersResponse, MergeDraftRequest,
    MergeDraftResponse, NotificationPreferenceUpdate, NotificationPreferenceView, PageQuery,
    PreferenceOrigin, ProposalOutcome, RemindersQueryParams, ReviewAction, ReviewInboxRequest,
    ReviewInboxResponse, SearchHitView, SearchRequest, SearchResponse, SessionView,
    WriteInboxRequest, WriteInboxResponse,
};
use crate::auth::OwnerToken;
use crate::config::ServerConfig;
use crate::error::ServerError;
use crate::paging::Page;
use crate::restructure::{LinkTargets, adopt_space_as_vault};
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

/// Who the service's commits and reviews name: the one person it serves.
pub(crate) const OWNER: &str = "owner";
pub(crate) const SYSTEM_ACTOR: &str = "system";

/// The earlier of two optional times.
fn earliest(left: Option<DateTime<Utc>>, right: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (time, None) | (None, time) => time,
    }
}

/// The vault, models and channels built from one configuration revision.
/// Replaced as a whole when the configuration changes; each request works on
/// the snapshot it started with.
pub(crate) struct Runtime {
    pub(crate) revision: Revision,
    pub(crate) settings: ServiceSettings,
    pub(crate) vault: Arc<Vault>,
    /// The embedding model of the `embed` route.
    pub(crate) embedder: Option<Arc<dyn TextEmbedder>>,
    pub(crate) router: ModelRouter,
    pub(crate) channels: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    pub(crate) catalog: EntryTypeCatalog,
    /// Parts of the configuration that could not be put to use at startup.
    pub(crate) problems: Vec<String>,
}

/// The operations REST endpoints and MCP tools share, for the one owner.
pub struct MnemosyneService {
    pub(crate) paths: StatePaths,
    pub(crate) index: Arc<dyn IndexStorage>,
    owner_token: OwnerToken,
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

impl MnemosyneService {
    /// Opens the service in `state_dir`. Its configuration lives in the
    /// state's databases and changes only through the admin API. On first
    /// start, writes the owner token to `admin.token`; the returned path says
    /// when that happened.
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
        let paths = StatePaths::in_directory(state_dir);
        let (owner_token, written) = OwnerToken::load_or_create(&paths.admin_token)?;
        let admin_token = written.then(|| paths.admin_token.clone());
        let service = Self::assemble(paths, owner_token, options, None).await?;
        Ok((service, admin_token))
    }

    /// Writes a new owner token to `admin.token`; every client must use it
    /// from then on. For when the old one leaked; stop the server first.
    pub async fn reset_admin_token(state_dir: &Path) -> Result<PathBuf, ServerError> {
        let paths = StatePaths::in_directory(state_dir);
        OwnerToken::write(&paths.admin_token, &crate::auth::generate_secret()?)?;
        Ok(paths.admin_token)
    }

    /// Opens the service from a [`ServerConfig`] (tests, embedding): its
    /// settings become the configuration revision in force, and its
    /// `owner_token`, when given, the token.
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
        let paths = StatePaths::for_server_config(config);
        let owner_token = match &config.owner_token {
            Some(secret) => OwnerToken::write(&paths.admin_token, secret)?,
            None => OwnerToken::load_or_create(&paths.admin_token)?.0,
        };
        Self::assemble(paths, owner_token, options, Some(config)).await
    }

    async fn assemble(
        paths: StatePaths,
        owner_token: OwnerToken,
        options: ServiceOptions,
        seed: Option<&ServerConfig>,
    ) -> Result<Self, ServerError> {
        if let Some(upgrade) = adopt_space_as_vault(&paths)? {
            eprintln!("upgrade: {upgrade}");
        }

        let master_key = MasterKey::load_or_create(&paths.master_key)?;
        let config_store = ConfigStore::open(&paths.config_db, master_key).await?;
        config_store.migrate().await?;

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

        if let Some(config) = seed
            && let Some(store) = &notify_store
            && let Some(preference) = &config.notify.preference
        {
            store
                .seed_preference(&preference.clone().normalize()?)
                .await?;
        }

        let stored = config_store.latest::<ServiceSettings>().await?;
        let stored = match (stored, seed) {
            (Some(stored), None) => stored,
            (stored, seed) => {
                let settings = match seed {
                    Some(config) => ServiceSettings::from_server_config(config)?,
                    None => ServiceSettings::default(),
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
                                } else {
                                    "Initial configuration"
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

        Ok(Self {
            paths,
            index: index_store,
            owner_token,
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
        })
    }

    /// Accepts the owner token and nothing else.
    pub(crate) fn authenticate(&self, raw_token: Option<&str>) -> Result<(), ServerError> {
        self.owner_token.check(raw_token)
    }

    /// The configuration snapshot in force.
    pub(crate) fn runtime(&self) -> Arc<Runtime> {
        self.runtime.read().expect("runtime lock poisoned").clone()
    }

    /// The vault in force.
    pub fn vault(&self) -> Arc<Vault> {
        self.runtime().vault.clone()
    }

    /// Applies `change` to the settings in force, checks the result, builds
    /// the vault, models and channels it describes, and only then commits it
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

    pub fn index(&self) -> &Arc<dyn IndexStorage> {
        &self.index
    }

    /// What this server offers, for clients that adapt their UI.
    pub async fn session(&self, raw_token: Option<&str>) -> Result<SessionView, ServerError> {
        self.authenticate(raw_token)?;
        Ok(SessionView {
            reminders_available: self.notify_store.is_some(),
            entry_types: self.runtime().catalog.types().to_vec(),
        })
    }

    pub async fn search(
        &self,
        raw_token: Option<&str>,
        request: SearchRequest,
    ) -> Result<SearchResponse, ServerError> {
        self.authenticate(raw_token)?;
        let as_of_date = request
            .as_of_date
            .unwrap_or_else(|| Utc::now().date_naive());
        let page = Page::new(request.offset, request.limit, DEFAULT_SEARCH_LIMIT);

        // An unavailable embedder degrades search to lexical-only.
        let runtime = self.runtime();
        let query_embedding = match &runtime.embedder {
            Some(embedder) if !request.query.trim().is_empty() => {
                embedder.embed(&request.query).await.ok()
            }
            _ => None,
        };

        let mut search_query = SearchQuery::new(request.query, as_of_date);
        search_query.query_embedding = query_embedding;
        search_query.entry_types = request.entry_types.into_iter().map(String::from).collect();
        search_query.include_inbox = request.include_inbox;
        search_query.include_archived = request.include_archived;
        search_query.limit = page.read_up_to();

        let raw_hits = self.index.search(&search_query).await?;
        let hits: Vec<SearchHitView> = raw_hits
            .into_iter()
            .map(|hit| SearchHitView {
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
        Ok(SearchResponse { hits, page })
    }

    pub async fn read_entry(
        &self,
        raw_token: Option<&str>,
        raw_entry_path: &str,
    ) -> Result<EntryView, ServerError> {
        self.authenticate(raw_token)?;
        let entry_path = EntryPath::new(raw_entry_path)?;
        let vault = self.vault();
        let document = read_entry_or_index_file(&vault, &entry_path)?;
        let neighborhood = self.index.neighborhood(&entry_path).await?;
        let targets = LinkTargets::of(&vault.list()?);

        let mut links = BTreeMap::new();
        for written in extract_links(&document.body) {
            let leads_to = targets
                .resolve(&written)
                .unwrap_or_else(|| normalize_link_target(&written));
            links.insert(written.trim().to_owned(), format!("{leads_to}.md"));
        }
        let mut outgoing = Vec::new();
        for written in neighborhood.outgoing_targets {
            let leads_to = targets
                .resolve(&written)
                .unwrap_or_else(|| normalize_link_target(&written));
            if !outgoing.contains(&leads_to) {
                outgoing.push(leads_to);
            }
        }
        // Candidates name this entry by text; keep those that really lead here.
        let own = normalize_link_target(entry_path.as_str());
        let mut backlinks = Vec::new();
        for link in neighborhood.incoming {
            let source = link.source.to_string();
            if targets.resolve(&link.target).as_deref() == Some(own.as_str())
                && !backlinks.contains(&source)
            {
                backlinks.push(source);
            }
        }

        Ok(document_to_entry_view(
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
        request: WriteInboxRequest,
    ) -> Result<WriteInboxResponse, ServerError> {
        self.authenticate(raw_token)?;
        let fields = request.into_fields();
        let vault = self.vault();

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
        if fields.due.is_some()
            && !self
                .runtime()
                .catalog
                .has_due_dates(fields.entry_type.as_str())
        {
            return Err(ServerError::BadRequest(format!(
                "`due` needs an entry type with due dates; `{}` has none",
                fields.entry_type
            )));
        }
        let attribution = fields
            .attribution
            .unwrap_or(ClaimAttribution::StatedByOwner);
        let mut proposal = Proposal::new(
            fields.entry_type.to_string(),
            fields.title.to_string(),
            self.with_full_links(fields.body.as_str())?,
            attribution,
        );
        proposal.sources = fields.sources.into_iter().map(String::from).collect();
        proposal.normalize_and_check()?;
        if proposal.sources.is_empty() {
            proposal.sources = vec![format!("api:{OWNER}")];
        }
        proposal.stale_after = fields.stale_after;
        proposal.due = fields.due;
        proposal.target_path = fields.target_path.map(|path| path.to_string());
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
            "Inbox proposal ({}) by {OWNER}: {}",
            proposal.entry_type, proposal.title
        );
        let sources = proposal.sources.clone();
        let report = self
            .pipeline
            .propose_batch(
                &vault,
                OWNER,
                vec![proposal],
                &commit_message,
                ConflictCheck::Later,
            )
            .await?;

        let mut response = WriteInboxResponse {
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
        query: PageQuery,
    ) -> Result<ListInboxResponse, ServerError> {
        self.authenticate(raw_token)?;
        let repository = self.vault();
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
        Ok(ListInboxResponse { items, page })
    }

    pub async fn review_inbox(
        &self,
        raw_token: Option<&str>,
        request: ReviewInboxRequest,
    ) -> Result<ReviewInboxResponse, ServerError> {
        self.authenticate(raw_token)?;
        let (inbox_path, action) = request.into_action();
        if let ReviewAction::Edit(edits) = &action
            && edits.is_empty()
        {
            return Err(ServerError::BadRequest(
                "an edit needs at least one changed field".to_owned(),
            ));
        }

        let repository = self.vault();
        // Reviews and proposals never interleave.
        let write_lock = self.pipeline.write_lock();
        let _guard = write_lock.lock().await;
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
            repository: &repository,
            inbox_path,
            document,
            reviewer: OWNER.to_owned(),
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
                "destination path `{destination_path}` already exists"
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

        document.body = self.with_full_links(&document.body)?;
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
            self.index.remove_entry(&inbox_path).await?;
        }
        self.reindex(&reindex, &embeddings).await?;

        Ok(ReviewInboxResponse {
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
        self.index.remove_entry(&inbox_path).await?;
        self.reindex(&reindex, &embeddings).await?;

        Ok(ReviewInboxResponse {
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

        document.body = self.with_full_links(&document.body)?;
        let reindex = vec![(inbox_path.clone(), document.clone())];
        let embeddings = self.embed_documents(&reindex).await;
        repository.write(
            &inbox_path,
            &document,
            &format!("Edit inbox entry `{inbox_path}` (by {reviewer})"),
        )?;
        self.reindex(&reindex, &embeddings).await?;

        Ok(ReviewInboxResponse {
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
        target.body = self.with_full_links(&target.body)?;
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
        self.index.remove_entry(&inbox_path).await?;
        self.reindex(&reindex, &embeddings).await?;

        Ok(ReviewInboxResponse {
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

    /// Asks the chat model to combine an inbox proposal with an existing entry. Nothing is written:
    /// the draft is offered as the `body` of a later `merge` review.
    pub async fn draft_merge(
        &self,
        raw_token: Option<&str>,
        request: MergeDraftRequest,
    ) -> Result<MergeDraftResponse, ServerError> {
        self.authenticate(raw_token)?;
        let repository = self.vault();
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
        let model = runtime.router.chat_model()?;
        let chat_request = prompts::merge_request(
            &offered_entry(target_path.as_str(), &target),
            &offered_entry(request.inbox_path.as_str(), &proposal),
        );
        let response = model.complete(&chat_request).await?;
        let body = prompts::parse_merge_draft(&response.text)?;
        Ok(MergeDraftResponse {
            inbox_path: request.inbox_path.to_string(),
            merge_into: target_path.to_string(),
            body,
            drafted_by: format!("{}/{}", response.provider, response.model),
        })
    }

    pub async fn list_commitments(
        &self,
        raw_token: Option<&str>,
        options: ListCommitmentsOptions,
    ) -> Result<ListCommitmentsResponse, ServerError> {
        self.authenticate(raw_token)?;
        let catalog = self.runtime().catalog.clone();
        let mut commitments = Vec::new();
        {
            for (path, document) in self.vault().read_all_entries()? {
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
                    path: path.to_string(),
                    title: document.frontmatter.title,
                    status,
                    due,
                    completed,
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
                .then_with(|| left.path.cmp(&right.path))
        });
        let (commitments, page) = options.page.cut(commitments);

        Ok(ListCommitmentsResponse { commitments, page })
    }

    /// Marks a live commitment done on a date (default today, UTC), or
    /// reopens it. Done commitments drop out of reminders and of default
    /// commitment lists.
    pub async fn complete_commitment(
        &self,
        raw_token: Option<&str>,
        request: CompleteCommitmentRequest,
    ) -> Result<CompleteCommitmentResponse, ServerError> {
        self.authenticate(raw_token)?;
        let path = request.path;
        let repository = self.vault();
        let write_lock = self.pipeline.write_lock();
        let _guard = write_lock.lock().await;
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

        let actor = OWNER;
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
            let embeddings = self.embed_documents(&reindex).await;
            repository.write(&path, &document, &message)?;
            self.reindex(&reindex, &embeddings).await?;
        }
        Ok(CompleteCommitmentResponse {
            path: path.to_string(),
            completed,
        })
    }

    /// The owner's reminder settings (defaults, switched off, when none are stored).
    pub async fn notification_preferences(
        &self,
        raw_token: Option<&str>,
    ) -> Result<NotificationPreferenceView, ServerError> {
        self.authenticate(raw_token)?;
        self.preference_view(&self.notify_runtime()?).await
    }

    /// Applies the given changes to the owner's reminder settings.
    pub async fn update_notification_preferences(
        &self,
        raw_token: Option<&str>,
        update: NotificationPreferenceUpdate,
    ) -> Result<NotificationPreferenceView, ServerError> {
        self.authenticate(raw_token)?;
        let runtime = self.notify_runtime()?;
        // A first save starts from enabled defaults: changing anything opts in.
        let mut preference = match runtime.store.get_preference().await? {
            Some(stored) => stored.preference,
            None => NotificationPreference::default(),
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
        runtime.store.set_preference(&preference).await?;
        self.preference_view(&runtime).await
    }

    /// The most recent reminders, newest first.
    pub async fn list_reminders(
        &self,
        raw_token: Option<&str>,
        query: RemindersQueryParams,
    ) -> Result<ListRemindersResponse, ServerError> {
        self.authenticate(raw_token)?;
        let runtime = self.notify_runtime()?;
        let page = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE);
        let records = runtime.store.list_reminders(page.read_up_to()).await?;
        let (reminders, page) = page.cut(records);
        Ok(ListRemindersResponse { reminders, page })
    }

    /// One scheduler pass: plans the reminders the owner is owed about open
    /// commitments and entries' schedules, records new ones, fires set
    /// reminders that are due, then delivers everything outstanding.
    pub async fn run_reminder_tick(
        &self,
        now: DateTime<Utc>,
    ) -> Result<ReminderTickReport, ServerError> {
        let runtime = self.notify_runtime()?;
        let mut new_reminders = 0;
        let mut next_wake: Option<DateTime<Utc>> = None;
        let max_age = chrono::Duration::hours(i64::from(
            self.runtime()
                .settings
                .reminders
                .max_delivery_age_hours
                .get(),
        ));

        if let Some(stored) = runtime.store.get_preference().await?
            && stored.preference.enabled
        {
            let preference = stored.preference;
            let channels: Vec<String> = preference
                .channels
                .iter()
                .map(ToString::to_string)
                .collect();
            let commitments = self.open_commitments()?;
            for commitment in &commitments {
                if let Some(event) = plan_reminder(commitment, &preference, now)
                    && runtime.store.record_event(&event, &channels).await?
                {
                    new_reminders += 1;
                }
            }
            for entry in &self.scheduled_entries()? {
                if let Some(event) = plan_scheduled(entry, &preference, now, max_age)
                    && runtime.store.record_event(&event, &channels).await?
                {
                    new_reminders += 1;
                }
                next_wake = earliest(next_wake, next_scheduled(entry, preference.timezone, now));
            }
            // Commitment reminders open at the delivery time: wake for it.
            if !commitments.is_empty() {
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
    /// not pushed.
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
            let preference = runtime.store.get_preference().await?;
            let timezone = preference
                .as_ref()
                .map_or(chrono_tz::Tz::UTC, |stored| stored.preference.timezone);
            let event = manual_event(&reminder, due_at, timezone, now);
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

    async fn preference_view(
        &self,
        runtime: &NotifyRuntime,
    ) -> Result<NotificationPreferenceView, ServerError> {
        let available_channels = runtime.channels.keys().cloned().collect();
        Ok(match runtime.store.get_preference().await? {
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
                    ..NotificationPreference::default()
                },
                source: PreferenceOrigin::Default,
                updated_at: None,
                available_channels,
            },
        })
    }

    /// Live, not yet completed commitments with a due date.
    fn open_commitments(&self) -> Result<Vec<CommitmentDue>, ServerError> {
        let repository = self.vault();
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
                entry_path: path.to_string(),
                title: frontmatter
                    .title
                    .clone()
                    .unwrap_or_else(|| path.to_string()),
                due,
            });
        }
        Ok(commitments)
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

    /// Embeds documents before a commit; a failing embedder only costs the
    /// vectors (the entries stay lexically searchable until the next rebuild).
    async fn embed_documents(&self, documents: &[(EntryPath, Document)]) -> Vec<Option<Vec<f32>>> {
        let embedder = self.runtime().embedder.clone();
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
        documents: &[(EntryPath, Document)],
        embeddings: &[Option<Vec<f32>>],
    ) -> Result<(), ServerError> {
        for ((path, document), embedding) in documents.iter().zip(embeddings) {
            self.index
                .index_entry(path, document, embedding.as_deref())
                .await?;
        }
        Ok(())
    }
}

/// An inbox entry under review, already loaded and checked to be `inbox`.
struct InboxReview<'a> {
    repository: &'a Vault,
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

fn path_exists(repository: &Vault, path: &EntryPath) -> bool {
    repository.root().join(path.to_path_buf()).exists()
}

fn archived_path_for(repository: &Vault, inbox_path: &EntryPath) -> Result<EntryPath, ServerError> {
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
fn free_path(repository: &Vault, path: EntryPath) -> Result<EntryPath, ServerError> {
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
    repository: &Vault,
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
    entry_path: &EntryPath,
    document: Document,
    outgoing_links: Vec<String>,
    backlinks: Vec<String>,
    links: BTreeMap<String, String>,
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

struct RuntimeInputs<'a> {
    index: &'a Arc<dyn IndexStorage>,
    paths: &'a StatePaths,
    router_override: Option<&'a ModelRouter>,
    channel_overrides: &'a BTreeMap<String, Arc<dyn DeliveryChannel>>,
    strictness: Strictness,
}

/// The embedding route and its provider: when they change, stored vectors
/// no longer match new ones and the vault is indexed again.
fn embedder_signature(settings: &ServiceSettings) -> Option<(TaskRoute, Option<ProviderConfig>)> {
    let route = settings.llm.tasks.routes(LlmTask::Embed).first().cloned()?;
    let provider = settings.llm.providers.get(&route.provider).cloned();
    Some((route, provider))
}

/// Opens the vault, models and channels `settings` describes, reusing the
/// repository from `previous` when the committer did not change, and brings
/// the index up to date.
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
    let embedder = router
        .embedder()
        .map(|model| Arc::new(IndexEmbedder::new(model)) as Arc<dyn TextEmbedder>);

    let reused = previous
        .filter(|previous| {
            previous.settings.committer_name == settings.committer_name
                && previous.settings.committer_email == settings.committer_email
        })
        .map(|previous| previous.vault.clone());
    let vault = match reused {
        Some(vault) => vault,
        None => Arc::new(Vault::init_or_open(
            &inputs.paths.vault,
            settings.committer(),
        )?),
    };
    let vectors_changed = previous.is_some_and(|previous| {
        embedder_signature(&previous.settings) != embedder_signature(&settings)
    });
    let head_revision = vault.head_revision()?;
    let needs_rebuild = vectors_changed
        || match inputs.index.watermark().await? {
            Some(watermark) => watermark.head_revision != head_revision,
            None => true,
        };
    if needs_rebuild {
        inputs.index.rebuild(&vault, embedder.as_deref()).await?;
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
        catalog: EntryTypeCatalog::new(settings.entry_types.clone()),
        settings,
        vault,
        embedder,
        router,
        channels,
        problems,
    })
}
