use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use mnemosyne_config::{
    ConfigChange, ConfigStore, MasterKey, Revision, SecretChange, StoredConfiguration,
};
use mnemosyne_core::EntryTypeCatalog;
use mnemosyne_ingest::{CapturePipeline, IndexEmbedder, IngestPipeline, TursoJobQueue};
use mnemosyne_llm::ModelRouter;
use mnemosyne_notify::{
    Deadline, DeliveryChannel, DeliveryReport, DeliverySettings, ManualReminderState,
    NotificationPreference, NotifyStorage, PreferenceSource, TursoNotifyStore, deliver_pending,
    manual_event, next_delivery_time, plan_reminder,
};
use mnemosyne_store::{AttachmentStore, MemoryStore, RawArchive, SearchQuery, TextEmbedder};

use crate::api_types::{
    DEFAULT_PAGE_SIZE, ListRemindersResponse, NotificationPreferenceUpdate,
    NotificationPreferenceView, PreferenceOrigin, RemindersQueryParams, SearchHitView,
    SearchRequest, SearchResponse, SessionView,
};
use crate::auth::OwnerToken;
use crate::config::ServerConfig;
use crate::error::ServerError;
use crate::paging::Page;
use crate::settings::{ServiceSettings, StatePaths};

mod analyze;
pub use analyze::is_sensitive_data_present;
mod capture;
mod converse;
mod entries;
mod export;
mod files;
mod ingest_jobs;
pub use files::{
    FileUpload, IngestFileParams, IngestFileResponse, MAX_FILE_BYTES, TranscribeParams,
    TranscribeResponse,
};
pub use ingest_jobs::run_ingest_worker;
mod reminders;
mod tables;
mod triggers;
pub use triggers::TriggerTickReport;

const DEFAULT_SEARCH_LIMIT: usize = 20;
const REMINDER_HISTORY_DAYS: i64 = 90;

pub(crate) const OWNER: &str = "owner";
pub(crate) const SYSTEM_ACTOR: &str = "system";

fn earliest(left: Option<DateTime<Utc>>, right: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (time, None) | (None, time) => time,
    }
}

pub(crate) struct Runtime {
    pub(crate) revision: Revision,
    pub(crate) settings: ServiceSettings,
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
    #[allow(dead_code)]
    pub(crate) paths: StatePaths,
    pub(crate) memory: Arc<MemoryStore>,
    pub(crate) attachments: Arc<AttachmentStore>,
    owner_token: OwnerToken,
    pub(crate) config_store: ConfigStore,
    pub(crate) pipeline: IngestPipeline,
    pub(crate) capture_pipeline: CapturePipeline,
    pub(crate) notify_store: Option<Arc<dyn NotifyStorage>>,
    router_override: Option<ModelRouter>,
    channel_overrides: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    runtime: std::sync::RwLock<Arc<Runtime>>,
    reconfigure_lock: tokio::sync::Mutex<()>,
    pub(crate) reminder_changes: tokio::sync::Notify,
    pub(crate) jobs: Arc<TursoJobQueue>,
    pub(crate) job_changes: tokio::sync::Notify,
    revision_changes: tokio::sync::watch::Sender<i64>,
}

struct NotifyRuntime {
    store: Arc<dyn NotifyStorage>,
    channels: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    settings: DeliverySettings,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReminderTickReport {
    pub new_reminders: usize,
    pub next_wake: Option<DateTime<Utc>>,
    pub delivery: DeliveryReport,
}

#[derive(Default)]
pub struct ServiceOptions {
    pub router: Option<ModelRouter>,
    pub channels: BTreeMap<String, Arc<dyn DeliveryChannel>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Strictness {
    Strict,
    Lenient,
}

impl MnemosyneService {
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

    pub async fn reset_admin_token(state_dir: &Path) -> Result<PathBuf, ServerError> {
        let paths = StatePaths::in_directory(state_dir);
        OwnerToken::write(&paths.admin_token, &crate::auth::generate_secret()?)?;
        Ok(paths.admin_token)
    }

    pub async fn from_config(config: &ServerConfig) -> Result<Self, ServerError> {
        Self::from_config_with_options(config, ServiceOptions::default()).await
    }

    pub async fn from_config_with_models(
        config: &ServerConfig,
        router: ModelRouter,
    ) -> Result<Self, ServerError> {
        Self::from_config_with_channels(config, router, BTreeMap::new()).await
    }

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
        let master_key = MasterKey::load_or_create(&paths.master_key)?;
        let config_store = ConfigStore::open(&paths.config_db, master_key).await?;
        config_store.migrate().await?;

        let memory = Arc::new(MemoryStore::open(&paths.memory_db).await?);
        memory.migrate().await?;
        let attachments = Arc::new(AttachmentStore::open(&paths.attachments_dir)?);

        let jobs = Arc::new(TursoJobQueue::open(&paths.jobs_db).await?);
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
            && let Some(preference) = &config.notify.preference
        {
            let normalized = preference.clone().normalize()?;
            if let Some(store) = &notify_store {
                store.seed_preference(&normalized).await?;
            }
            memory.seed_owner_preference(&normalized).await?;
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
                        settings.validate()?;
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
                router_override: options.router.as_ref(),
                channel_overrides: &options.channels,
                strictness: Strictness::Lenient,
            },
            stored.revision,
            stored.document,
            &secrets,
        )?;
        for problem in &runtime.problems {
            eprintln!("configuration problem: {problem}");
        }

        let raw_archive = match &paths.raw_archive {
            Some(path) => Some(Arc::new(RawArchive::open(path)?)),
            None => None,
        };
        let pipeline = IngestPipeline::new(
            raw_archive.clone(),
            runtime.router.clone(),
            memory.clone(),
            runtime.settings.ingest.clone(),
        );
        pipeline.reconfigure(
            runtime.router.clone(),
            runtime.settings.ingest.clone(),
            runtime.catalog.clone(),
        );
        let capture_pipeline = CapturePipeline::new(
            raw_archive,
            runtime.router.clone(),
            memory.clone(),
            runtime.settings.ingest.clone(),
            runtime.catalog.clone(),
            runtime.embedder.clone(),
        );

        Ok(Self {
            paths,
            memory,
            attachments,
            owner_token,
            config_store,
            pipeline,
            capture_pipeline,
            notify_store,
            router_override: options.router,
            channel_overrides: options.channels,
            revision_changes: tokio::sync::watch::Sender::new(runtime.revision.revision),
            runtime: std::sync::RwLock::new(Arc::new(runtime)),
            reconfigure_lock: tokio::sync::Mutex::new(()),
            reminder_changes: tokio::sync::Notify::new(),
            jobs,
            job_changes: tokio::sync::Notify::new(),
        })
    }

    pub(crate) fn authenticate(&self, raw_token: Option<&str>) -> Result<(), ServerError> {
        self.owner_token.check(raw_token)
    }

    pub(crate) fn runtime(&self) -> Arc<Runtime> {
        self.runtime.read().expect("runtime lock poisoned").clone()
    }

    pub fn memory(&self) -> &Arc<MemoryStore> {
        &self.memory
    }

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
        settings.validate()?;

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
                router_override: self.router_override.as_ref(),
                channel_overrides: &self.channel_overrides,
                strictness: Strictness::Strict,
            },
            current.revision.clone(),
            settings,
            &secrets,
        )?;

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
        self.capture_pipeline.reconfigure(
            next.router.clone(),
            next.settings.ingest.clone(),
            next.catalog.clone(),
            next.embedder.clone(),
        );
        *self.runtime.write().expect("runtime lock poisoned") = Arc::new(next);
        self.revision_changes.send_replace(revision.revision);
        Ok(revision)
    }

    pub fn watch_revisions(&self) -> tokio::sync::watch::Receiver<i64> {
        self.revision_changes.subscribe()
    }

    pub fn trigger_tick_period(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.runtime().settings.reminders.tick_seconds.get())
    }

    pub fn reminder_tick_period(&self) -> Option<std::time::Duration> {
        self.notify_store.as_ref()?;
        Some(std::time::Duration::from_secs(
            self.runtime().settings.reminders.tick_seconds.get(),
        ))
    }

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
        search_query.is_entity = request.is_entity;
        search_query.include_archived = request.include_archived;
        search_query.limit = page.read_up_to();

        let raw_hits = self.memory.search(&search_query).await?;
        let hits: Vec<SearchHitView> = raw_hits
            .into_iter()
            .map(|hit| SearchHitView {
                entry_id: hit.entry_id,
                slug: hit.slug,
                entry_type: hit.entry_type,
                is_entity: hit.is_entity,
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

    pub async fn notification_preferences(
        &self,
        raw_token: Option<&str>,
    ) -> Result<NotificationPreferenceView, ServerError> {
        self.authenticate(raw_token)?;
        self.preference_view(&self.notify_runtime()?).await
    }

    pub async fn update_notification_preferences(
        &self,
        raw_token: Option<&str>,
        update: NotificationPreferenceUpdate,
    ) -> Result<NotificationPreferenceView, ServerError> {
        self.authenticate(raw_token)?;
        let runtime = self.notify_runtime()?;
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
        self.memory.set_owner_preference(&preference).await?;
        self.preference_view(&runtime).await
    }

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
            let deadlines: Vec<Deadline> = runtime
                .store
                .list_set_reminders(false)
                .await?
                .iter()
                .filter_map(Deadline::of)
                .collect();
            for deadline in &deadlines {
                if let Some(event) = plan_reminder(deadline, &preference, now)
                    && runtime.store.record_event(&event, &channels).await?
                {
                    new_reminders += 1;
                }
            }
            if !deadlines.is_empty() {
                next_wake = earliest(next_wake, next_delivery_time(&preference, now));
            }
        }

        new_reminders += self.fire_set_reminders(&runtime, now, max_age).await?;
        next_wake = earliest(next_wake, runtime.store.next_set_reminder_at().await?);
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
        let trigger_report = self.run_trigger_tick(now).await?;
        Ok(ReminderTickReport {
            new_reminders: new_reminders + trigger_report.fired_events,
            next_wake: earliest(next_wake, trigger_report.next_wake),
            delivery: DeliveryReport {
                delivered: delivery.delivered + trigger_report.delivered,
                failed: delivery.failed + trigger_report.failed,
                abandoned: delivery.abandoned + trigger_report.abandoned,
            },
        })
    }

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
}

struct RuntimeInputs<'a> {
    router_override: Option<&'a ModelRouter>,
    channel_overrides: &'a BTreeMap<String, Arc<dyn DeliveryChannel>>,
    strictness: Strictness,
}

fn build_runtime(
    inputs: RuntimeInputs<'_>,
    revision: Revision,
    settings: ServiceSettings,
    secrets: &BTreeMap<String, String>,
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
        embedder,
        router,
        channels,
        problems,
    })
}
