//! Unified Trigger CRUD, Evaluation, Delivery, and Briefing service methods.

use chrono::{DateTime, Duration, Utc};
use mnemosyne_core::{DeliveryMode, TriggerId};
use mnemosyne_notify::{
    AttemptStatus, AttentionEvent, BriefingReport, NewTrigger, NotificationPreference,
    PreferenceSource, Trigger, TriggerFilter,
};
use mnemosyne_store::{NewDeliveryAttempt, PendingDigestBatch, PendingPushDelivery};

use super::MnemosyneService;
use crate::api_types::{
    AttentionEventsQuery, BriefingQuery, CreateTriggerRequest, DEFAULT_PAGE_SIZE,
    ListAttentionEventsResponse, ListTriggersQuery, ListTriggersResponse,
    NotificationPreferenceUpdate, NotificationPreferenceView, PreferenceOrigin,
    SnoozeTriggerRequest, TriggerDetailView,
};
use crate::error::ServerError;
use crate::paging::Page;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriggerTickReport {
    pub fired_events: usize,
    pub delivered: usize,
    pub failed: usize,
    pub abandoned: usize,
    pub next_wake: Option<DateTime<Utc>>,
}

impl MnemosyneService {
    pub async fn create_trigger(
        &self,
        raw_token: Option<&str>,
        request: CreateTriggerRequest,
    ) -> Result<Trigger, ServerError> {
        self.authenticate(raw_token)?;
        let fields = request.into_fields();
        self.require_known_trigger_channels(&fields.channels)?;
        let new_trigger = NewTrigger {
            title: fields.title.to_string(),
            body: fields.body,
            condition: fields.condition,
            delivery_mode: fields.delivery_mode,
            linked_entities: fields.linked_entities,
            linked_row: fields.linked_row,
            context_entity_id: fields.context_entity_id,
            channels: fields.channels,
        };
        let created = self.memory.create_trigger(new_trigger).await?;
        self.trigger_changes.notify_one();
        Ok(created)
    }

    pub async fn list_triggers(
        &self,
        raw_token: Option<&str>,
        query: ListTriggersQuery,
    ) -> Result<ListTriggersResponse, ServerError> {
        self.authenticate(raw_token)?;
        let page = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE);
        let filter = TriggerFilter {
            state: query.state,
            condition_kind: query.condition_kind,
            context_entity_id: query.context_entity_id,
            limit: page.read_up_to(),
            offset: 0,
        };
        let triggers = self.memory.list_triggers(&filter).await?;
        let (triggers, page) = page.cut(triggers);
        Ok(ListTriggersResponse { triggers, page })
    }

    pub async fn get_trigger(
        &self,
        raw_token: Option<&str>,
        trigger_id: &TriggerId,
    ) -> Result<TriggerDetailView, ServerError> {
        self.authenticate(raw_token)?;
        let (trigger, events) = self.memory.get_trigger_with_events(trigger_id).await?;
        Ok(TriggerDetailView { trigger, events })
    }

    pub async fn done_trigger(
        &self,
        raw_token: Option<&str>,
        trigger_id: &TriggerId,
    ) -> Result<Trigger, ServerError> {
        self.authenticate(raw_token)?;
        let updated = self.memory.mark_trigger_done(trigger_id).await?;
        self.trigger_changes.notify_one();
        Ok(updated)
    }

    pub async fn snooze_trigger(
        &self,
        raw_token: Option<&str>,
        trigger_id: &TriggerId,
        request: SnoozeTriggerRequest,
    ) -> Result<Trigger, ServerError> {
        self.authenticate(raw_token)?;
        let until = request.resolve_until(Utc::now());
        let updated = self.memory.snooze_trigger(trigger_id, until).await?;
        self.trigger_changes.notify_one();
        Ok(updated)
    }

    pub async fn dismiss_trigger(
        &self,
        raw_token: Option<&str>,
        trigger_id: &TriggerId,
    ) -> Result<Trigger, ServerError> {
        self.authenticate(raw_token)?;
        let updated = self.memory.dismiss_trigger(trigger_id).await?;
        self.trigger_changes.notify_one();
        Ok(updated)
    }

    pub async fn notification_preferences(
        &self,
        raw_token: Option<&str>,
    ) -> Result<NotificationPreferenceView, ServerError> {
        self.authenticate(raw_token)?;
        self.preference_view().await
    }

    pub async fn update_notification_preferences(
        &self,
        raw_token: Option<&str>,
        update: NotificationPreferenceUpdate,
    ) -> Result<NotificationPreferenceView, ServerError> {
        self.authenticate(raw_token)?;
        let runtime = self.runtime();
        let mut preference = match self.memory.get_owner_preference().await? {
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
        self.memory.set_owner_preference(&preference).await?;
        self.trigger_changes.notify_one();
        self.preference_view().await
    }

    async fn preference_view(&self) -> Result<NotificationPreferenceView, ServerError> {
        let runtime = self.runtime();
        let available_channels = runtime.channels.keys().cloned().collect();
        Ok(match self.memory.get_owner_preference().await? {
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

    pub async fn list_attention_events(
        &self,
        raw_token: Option<&str>,
        query: AttentionEventsQuery,
    ) -> Result<ListAttentionEventsResponse, ServerError> {
        self.authenticate(raw_token)?;
        let page = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE);
        let events = self.memory.list_attention_events(page.read_up_to()).await?;
        let (events, page) = page.cut(events);
        Ok(ListAttentionEventsResponse { events, page })
    }

    pub async fn get_briefing(
        &self,
        raw_token: Option<&str>,
        query: BriefingQuery,
    ) -> Result<BriefingReport, ServerError> {
        self.authenticate(raw_token)?;
        Ok(self
            .memory
            .get_briefing(query.entity_id.as_ref(), query.scope, Utc::now())
            .await?)
    }

    pub async fn run_trigger_tick(
        &self,
        now: DateTime<Utc>,
    ) -> Result<TriggerTickReport, ServerError> {
        let eval_report = self.memory.evaluate_due_triggers(now).await?;
        let runtime = self.runtime();
        let settings = runtime.settings.triggers.delivery_settings();
        let max_age = Duration::hours(i64::from(settings.max_delivery_age_hours));

        let pending = self
            .memory
            .pending_trigger_deliveries(now, settings.max_attempts)
            .await?;

        let mut report = TriggerTickReport {
            fired_events: eval_report.fired_events.len(),
            delivered: 0,
            failed: 0,
            abandoned: 0,
            next_wake: super::earliest(eval_report.next_wake, pending.digest_next_wake),
        };
        let mut attempt_records = Vec::new();

        for PendingPushDelivery {
            event,
            channel_name,
            attempts,
        } in pending.push_items
        {
            let next_attempts = attempts + 1;
            let (status, err_msg) = if now - event.created_at > max_age {
                (
                    AttemptStatus::Abandoned,
                    Some("attention event is too old to deliver".to_owned()),
                )
            } else {
                match runtime.channels.get(&channel_name) {
                    None => (
                        AttemptStatus::Abandoned,
                        Some(format!("channel `{channel_name}` is not configured")),
                    ),
                    Some(channel) => match channel.deliver_attention(&event).await {
                        Ok(()) => (AttemptStatus::Sent, None),
                        Err(err) => {
                            let status = if next_attempts >= settings.max_attempts {
                                AttemptStatus::Abandoned
                            } else {
                                AttemptStatus::Failed
                            };
                            (status, Some(err.to_string()))
                        }
                    },
                }
            };
            match status {
                AttemptStatus::Sent => report.delivered += 1,
                AttemptStatus::Failed => report.failed += 1,
                AttemptStatus::Abandoned => report.abandoned += 1,
            }
            attempt_records.push(NewDeliveryAttempt {
                event_id: event.event_id,
                channel_name,
                status,
                error_message: err_msg,
                attempted_at: now,
            });
        }

        for PendingDigestBatch {
            channel_name,
            items,
        } in pending.digest_batches
        {
            if items.is_empty() {
                continue;
            }
            let fresh_items: Vec<(AttentionEvent, u32)> = items
                .iter()
                .filter(|(evt, _)| now - evt.created_at <= max_age)
                .cloned()
                .collect();
            for (evt, _) in &items {
                if now - evt.created_at > max_age {
                    report.abandoned += 1;
                    attempt_records.push(NewDeliveryAttempt {
                        event_id: evt.event_id.clone(),
                        channel_name: channel_name.clone(),
                        status: AttemptStatus::Abandoned,
                        error_message: Some("digest event is too old to deliver".to_owned()),
                        attempted_at: now,
                    });
                }
            }
            if fresh_items.is_empty() {
                continue;
            }

            let batch_event = build_digest_batch_event(&fresh_items, now);
            let max_prev_attempts = fresh_items.iter().map(|(_, a)| *a).max().unwrap_or(0);
            let (status, err_msg) = match runtime.channels.get(&channel_name) {
                None => (
                    AttemptStatus::Abandoned,
                    Some(format!("channel `{channel_name}` is not configured")),
                ),
                Some(channel) => match channel.deliver_attention(&batch_event).await {
                    Ok(()) => (AttemptStatus::Sent, None),
                    Err(err) => {
                        let status = if max_prev_attempts + 1 >= settings.max_attempts {
                            AttemptStatus::Abandoned
                        } else {
                            AttemptStatus::Failed
                        };
                        (status, Some(err.to_string()))
                    }
                },
            };

            match status {
                AttemptStatus::Sent => report.delivered += 1,
                AttemptStatus::Failed => report.failed += fresh_items.len(),
                AttemptStatus::Abandoned => report.abandoned += fresh_items.len(),
            }
            for (evt, _) in fresh_items {
                attempt_records.push(NewDeliveryAttempt {
                    event_id: evt.event_id,
                    channel_name: channel_name.clone(),
                    status,
                    error_message: err_msg.clone(),
                    attempted_at: now,
                });
            }
        }

        self.memory
            .record_delivery_attempts(&attempt_records)
            .await?;

        Ok(report)
    }

    fn require_known_trigger_channels(
        &self,
        channels: &std::collections::BTreeSet<mnemosyne_core::ChannelName>,
    ) -> Result<(), ServerError> {
        let runtime = self.runtime();
        for channel in channels {
            if !runtime.channels.contains_key(channel.as_str()) {
                return Err(ServerError::BadRequest(format!(
                    "there is no channel `{channel}`"
                )));
            }
        }
        Ok(())
    }
}

fn build_digest_batch_event(items: &[(AttentionEvent, u32)], now: DateTime<Utc>) -> AttentionEvent {
    let first = &items[0].0;
    let mut lines = Vec::with_capacity(items.len());
    let mut ids = Vec::with_capacity(items.len());
    for (evt, _) in items {
        lines.push(format!("- {}", evt.message()));
        ids.push(evt.event_id.clone());
    }
    AttentionEvent {
        event_id: format!("digest_{}", now.format("%Y%m%dT%H%M%SZ")),
        trigger_id: first.trigger_id.clone(),
        title: format!("Digest ({} item(s))", items.len()),
        body: Some(lines.join("\n")),
        condition_kind: first.condition_kind,
        delivery_mode: DeliveryMode::Digest,
        slot: format!("digest:{}", now.date_naive()),
        context_entity_id: None,
        linked_entities: Vec::new(),
        linked_row: None,
        metric_value: None,
        digest_events: ids,
        fired_at: now,
        created_at: now,
    }
}
