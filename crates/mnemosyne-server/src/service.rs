use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use mnemosyne_capture::{CaptureJobStore, CapturePipeline};
use mnemosyne_config::{
    ConfigChange, ConfigStore, MasterKey, Revision, SecretChange, StoredConfiguration,
};
use mnemosyne_core::EntryTypeCatalog;
use mnemosyne_llm::{EmbeddingModel, ModelRouter};
use mnemosyne_notify::DeliveryChannel;
use mnemosyne_store::{AttachmentStore, MemoryStore, RawArchive, SearchQuery};

use crate::api_types::{SearchHitView, SearchRequest, SearchResponse, SessionView};
use crate::auth::OwnerToken;
use crate::config::ServerConfig;
use crate::error::ServerError;
use crate::paging::Page;
use crate::settings::{ServiceSettings, StatePaths};

mod analyze;
pub use analyze::is_sensitive_data_present;
mod capture;
mod capture_jobs;
pub use capture_jobs::run_capture_worker;
mod converse;
mod entries;
mod export;
mod files;
pub use files::{
    CaptureFileParams, CaptureFileResponse, FileUpload, MAX_FILE_BYTES, TranscribeParams,
    TranscribeResponse,
};
mod tables;
mod triggers;
pub use triggers::TriggerTickReport;

const DEFAULT_SEARCH_LIMIT: usize = 20;

pub(crate) const OWNER: &str = "owner";
pub(crate) const SYSTEM_ACTOR: &str = "system";

pub(crate) fn earliest(
    left: Option<DateTime<Utc>>,
    right: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (time, None) | (None, time) => time,
    }
}

pub(crate) struct Runtime {
    pub(crate) revision: Revision,
    pub(crate) settings: ServiceSettings,
    pub(crate) router: ModelRouter,
    pub(crate) channels: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    pub(crate) catalog: EntryTypeCatalog,
    /// Parts of the configuration that could not be put to use at startup.
    pub(crate) problems: Vec<String>,
}

pub(crate) async fn embed_text_with_router(
    router: &ModelRouter,
    text: &str,
    sensitive: bool,
) -> Option<Vec<f32>> {
    if text.trim().is_empty() {
        return None;
    }
    let embedder = router.embed_for(sensitive).ok()?;
    embedder
        .embed_batch(&[text.to_owned()])
        .await
        .ok()
        .and_then(|mut vectors| vectors.pop())
}

/// The operations REST endpoints and MCP tools share, for the one owner.
pub struct MnemosyneService {
    #[allow(dead_code)]
    pub(crate) paths: StatePaths,
    pub(crate) memory: Arc<MemoryStore>,
    pub(crate) attachments: Arc<AttachmentStore>,
    owner_token: OwnerToken,
    pub(crate) config_store: ConfigStore,
    pub(crate) capture_pipeline: CapturePipeline,
    router_override: Option<ModelRouter>,
    channel_overrides: BTreeMap<String, Arc<dyn DeliveryChannel>>,
    runtime: std::sync::RwLock<Arc<Runtime>>,
    reconfigure_lock: tokio::sync::Mutex<()>,
    pub(crate) trigger_changes: tokio::sync::Notify,
    pub(crate) jobs: Arc<CaptureJobStore>,
    pub(crate) job_changes: tokio::sync::Notify,
    revision_changes: tokio::sync::watch::Sender<i64>,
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

        let jobs = Arc::new(CaptureJobStore::new(memory.clone()));
        let interrupted = jobs.requeue_interrupted().await?;
        if interrupted > 0 {
            eprintln!("capture: {interrupted} interrupted job(s) queued again");
        }

        if let Some(config) = seed
            && let Some(preference) = &config.notify.preference
        {
            let normalized = preference.clone().normalize()?;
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
        let capture_pipeline = CapturePipeline::new(
            raw_archive,
            runtime.router.clone(),
            memory.clone(),
            runtime.settings.capture.clone(),
            runtime.catalog.clone(),
        );

        Ok(Self {
            paths,
            memory,
            attachments,
            owner_token,
            config_store,
            capture_pipeline,
            router_override: options.router,
            channel_overrides: options.channels,
            revision_changes: tokio::sync::watch::Sender::new(runtime.revision.revision),
            runtime: std::sync::RwLock::new(Arc::new(runtime)),
            reconfigure_lock: tokio::sync::Mutex::new(()),
            trigger_changes: tokio::sync::Notify::new(),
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
        self.capture_pipeline.reconfigure(
            next.router.clone(),
            next.settings.capture.clone(),
            next.catalog.clone(),
        );
        *self.runtime.write().expect("runtime lock poisoned") = Arc::new(next);
        self.revision_changes.send_replace(revision.revision);
        Ok(revision)
    }

    pub fn watch_revisions(&self) -> tokio::sync::watch::Receiver<i64> {
        self.revision_changes.subscribe()
    }

    pub fn trigger_tick_period(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.runtime().settings.triggers.tick_seconds.get())
    }

    pub async fn session(&self, raw_token: Option<&str>) -> Result<SessionView, ServerError> {
        self.authenticate(raw_token)?;
        Ok(SessionView {
            triggers_available: true,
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
        let query_embedding = embed_text_with_router(&runtime.router, &request.query, false).await;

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
    let mut channels = BTreeMap::new();
    for channel in &resolved.triggers.channels {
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
        router,
        channels,
        problems,
    })
}
