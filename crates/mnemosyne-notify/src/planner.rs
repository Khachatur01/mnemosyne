use chrono::{DateTime, Days, Duration, LocalResult, NaiveDate, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;
use mnemosyne_core::SpaceId;
use sha2::{Digest, Sha256};

use crate::model::{
    CommitmentDue, ManualReminder, NotificationPreference, ReminderEvent, ReminderKind,
    ScheduledEntry,
};

/// Plans the reminder one recipient is owed about one commitment at `now`.
///
/// Each preference defines reminder slots (lead days before the due date, the
/// due date, then overdue repeats), and each slot is ready from `deliver_at` on
/// its local date in the recipient's timezone. The latest ready slot wins:
/// after downtime only the most recent reminder goes out, not a backlog. The
/// event id is stable per slot, so the caller's event log makes it fire once.
pub fn plan_reminder(
    commitment: &CommitmentDue,
    preference: &NotificationPreference,
    now: DateTime<Utc>,
) -> Option<ReminderEvent> {
    if !preference.enabled || !preference.covers_space(&commitment.space_id) {
        return None;
    }
    let local_now = now.with_timezone(&preference.timezone);
    let today = local_now.date_naive();
    let latest_ready_date = if local_now.time() >= preference.deliver_at.0 {
        today
    } else {
        today.pred_opt()?
    };

    let due = commitment.due;
    let (slot_date, slot) = if latest_ready_date > due {
        overdue_slot(due, latest_ready_date, preference)?
    } else {
        before_or_on_due_slot(due, latest_ready_date, preference)?
    };

    Some(ReminderEvent {
        event_id: reminder_event_id(commitment, &preference.principal_id, &slot),
        principal_id: preference.principal_id.clone(),
        space_id: Some(commitment.space_id.clone()),
        entry_path: Some(commitment.entry_path.clone()),
        title: commitment.title.clone(),
        due: Some(due),
        kind: ReminderKind::for_dates(due, today),
        slot,
        scheduled_for: slot_date,
        fires_at: None,
        created_at: now,
        done_at: None,
    })
}

/// The next moment a commitment reminder can open for `preference`'s
/// owner: their delivery time, today if it is still ahead, else tomorrow.
/// Every slot (lead day, due date, overdue repeat) opens then, so waking at
/// this time sends commitment reminders on time.
pub fn next_delivery_time(
    preference: &NotificationPreference,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let today = now.with_timezone(&preference.timezone).date_naive();
    (0..3u64).find_map(|offset| {
        let date = today.checked_add_days(Days::new(offset))?;
        let local = match preference
            .timezone
            .from_local_datetime(&date.and_time(preference.deliver_at.0))
        {
            LocalResult::Single(time) => time,
            LocalResult::Ambiguous(earliest, _) => earliest,
            LocalResult::None => return None,
        };
        let utc = local.with_timezone(&Utc);
        (utc > now).then_some(utc)
    })
}

/// The reminder an entry's schedule owes `preference`'s owner now: its
/// latest firing in their time zone within the last `max_age`, if any.
/// The same firing always plans to the same event, so it is sent once.
pub fn plan_scheduled(
    entry: &ScheduledEntry,
    preference: &NotificationPreference,
    now: DateTime<Utc>,
    max_age: Duration,
) -> Option<ReminderEvent> {
    if !preference.enabled || !preference.covers_space(&entry.space_id) {
        return None;
    }
    let fired = entry
        .schedule
        .last_between(now - max_age, now, preference.timezone)?;
    let local_date = fired.with_timezone(&preference.timezone).date_naive();
    if entry.until.is_some_and(|until| local_date > until) {
        return None;
    }
    let mut event = ReminderEvent {
        event_id: String::new(),
        principal_id: preference.principal_id.clone(),
        space_id: Some(entry.space_id.clone()),
        entry_path: Some(entry.entry_path.clone()),
        title: entry.title.clone(),
        due: None,
        kind: ReminderKind::Scheduled,
        slot: fired.to_rfc3339_opts(SecondsFormat::Secs, true),
        scheduled_for: local_date,
        fires_at: Some(fired),
        created_at: now,
        done_at: None,
    };
    event.event_id = event_id(&event);
    Some(event)
}

/// The next time an entry's schedule fires for someone in `timezone`, to
/// know when the scheduler must wake.
pub fn next_scheduled(
    entry: &ScheduledEntry,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let next = entry.schedule.next_after(now, timezone)?;
    let local_date = next.with_timezone(&timezone).date_naive();
    (!entry.until.is_some_and(|until| local_date > until)).then_some(next)
}

/// The event a set reminder makes when it fires at `fired`.
pub fn manual_event(
    reminder: &ManualReminder,
    fired: DateTime<Utc>,
    timezone: Tz,
    now: DateTime<Utc>,
) -> ReminderEvent {
    let mut event = ReminderEvent {
        event_id: String::new(),
        principal_id: reminder.principal_id.clone(),
        space_id: reminder.space_id.clone(),
        entry_path: reminder.entry_path.clone(),
        title: reminder.message.clone(),
        due: None,
        kind: ReminderKind::Manual {
            reminder_id: reminder.reminder_id.clone(),
        },
        slot: fired.to_rfc3339_opts(SecondsFormat::Secs, true),
        scheduled_for: fired.with_timezone(&timezone).date_naive(),
        fires_at: Some(fired),
        created_at: now,
        done_at: None,
    };
    event.event_id = event_id(&event);
    event
}

/// True when a commitment's `assignee` names this principal (by id or display
/// name, ignoring case), or when it has no assignee.
pub fn assignee_matches(assignee: Option<&str>, principal_id: &str, display_name: &str) -> bool {
    match assignee.map(str::trim).filter(|name| !name.is_empty()) {
        None => true,
        Some(name) => {
            name.eq_ignore_ascii_case(principal_id)
                || name.to_lowercase() == display_name.trim().to_lowercase()
        }
    }
}

fn before_or_on_due_slot(
    due: NaiveDate,
    latest_ready_date: NaiveDate,
    preference: &NotificationPreference,
) -> Option<(NaiveDate, String)> {
    let lead_slots = preference.lead_days.days().iter().filter_map(|&days| {
        if days == 0 {
            return Some((due, "due".to_owned()));
        }
        due.checked_sub_days(Days::new(u64::from(days)))
            .map(|date| (date, format!("before-{days}")))
    });
    let due_slot = preference
        .remind_on_due_date
        .then(|| (due, "due".to_owned()));
    lead_slots
        .chain(due_slot)
        .filter(|(date, _)| *date <= latest_ready_date)
        .max_by_key(|(date, _)| *date)
}

fn overdue_slot(
    due: NaiveDate,
    latest_ready_date: NaiveDate,
    preference: &NotificationPreference,
) -> Option<(NaiveDate, String)> {
    if (latest_ready_date - due).num_days() > i64::from(preference.overdue_horizon_days) {
        return None;
    }
    let first_overdue = due.succ_opt()?;
    let days_since_first = (latest_ready_date - first_overdue).num_days();
    let repeat_number = match preference.overdue_repeat_days {
        0 => 0,
        repeat_days => days_since_first / i64::from(repeat_days),
    };
    let offset = repeat_number * i64::from(preference.overdue_repeat_days);
    let slot_date = first_overdue.checked_add_days(Days::new(u64::try_from(offset).ok()?))?;
    Some((slot_date, format!("overdue-{repeat_number}")))
}

fn reminder_event_id(commitment: &CommitmentDue, principal_id: &str, slot: &str) -> String {
    reminder_event_id_for(
        principal_id,
        &commitment.space_id,
        commitment.entry_path.as_str(),
        commitment.due,
        slot,
    )
}

/// The id an event has for what it is about: the same planned reminder
/// always gets the same id, so it is recorded once.
pub fn event_id(event: &ReminderEvent) -> String {
    let space = event.space_id.as_ref().map_or("", SpaceId::as_str);
    let path = event.entry_path.as_deref().unwrap_or_default();
    match (&event.kind, event.due) {
        (ReminderKind::Manual { reminder_id }, _) => {
            hash_parts(&[&event.principal_id, "manual", reminder_id, &event.slot])
        }
        (ReminderKind::Scheduled, _) => {
            hash_parts(&[&event.principal_id, space, path, "schedule", &event.slot])
        }
        (_, Some(due)) => hash_parts(&[
            &event.principal_id,
            space,
            path,
            &due.to_string(),
            &event.slot,
        ]),
        (_, None) => hash_parts(&[&event.principal_id, space, path, &event.slot]),
    }
}

/// The id of the reminder for one recipient, entry, due date and slot. An
/// entry that moves keeps its reminders by having them re-keyed with this.
pub fn reminder_event_id_for(
    principal_id: &str,
    space_id: &SpaceId,
    entry_path: &str,
    due: NaiveDate,
    slot: &str,
) -> String {
    hash_parts(&[
        principal_id,
        space_id.as_str(),
        entry_path,
        &due.to_string(),
        slot,
    ])
}

fn hash_parts(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use mnemosyne_core::SpaceId;

    use super::*;
    use crate::model::{DeliveryTime, LeadDays};

    fn commitment(due: NaiveDate) -> CommitmentDue {
        CommitmentDue {
            space_id: SpaceId::new("private").unwrap(),
            entry_path: "commitments/taxes.md".to_owned(),
            title: "File taxes".to_owned(),
            due,
            assignee: None,
        }
    }

    fn date(month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2027, month, day).unwrap()
    }

    fn utc(month: u32, day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2027, month, day, hour, 0, 0).unwrap()
    }

    fn preference() -> NotificationPreference {
        NotificationPreference {
            lead_days: LeadDays::new([3, 1]).unwrap(),
            ..NotificationPreference::new("alice")
        }
    }

    fn slot_at(now: DateTime<Utc>, preference: &NotificationPreference) -> Option<String> {
        plan_reminder(&commitment(date(3, 10)), preference, now).map(|event| event.slot)
    }

    #[test]
    fn slots_open_at_the_delivery_time_and_latest_one_wins() {
        let preference = preference();
        assert_eq!(slot_at(utc(3, 6, 12), &preference), None);
        assert_eq!(slot_at(utc(3, 7, 8), &preference), None, "before 09:00");
        assert_eq!(
            slot_at(utc(3, 7, 9), &preference).as_deref(),
            Some("before-3")
        );
        assert_eq!(
            slot_at(utc(3, 8, 23), &preference).as_deref(),
            Some("before-3")
        );
        assert_eq!(
            slot_at(utc(3, 9, 10), &preference).as_deref(),
            Some("before-1")
        );
        assert_eq!(slot_at(utc(3, 10, 9), &preference).as_deref(), Some("due"));
        assert_eq!(slot_at(utc(3, 11, 8), &preference).as_deref(), Some("due"));
        assert_eq!(
            slot_at(utc(3, 11, 9), &preference).as_deref(),
            Some("overdue-0")
        );
        assert_eq!(
            slot_at(utc(3, 17, 9), &preference).as_deref(),
            Some("overdue-0")
        );
        assert_eq!(
            slot_at(utc(3, 18, 9), &preference).as_deref(),
            Some("overdue-1")
        );
    }

    #[test]
    fn same_slot_keeps_its_id_and_kind_tracks_the_actual_date() {
        let preference = preference();
        let first = plan_reminder(&commitment(date(3, 10)), &preference, utc(3, 7, 9)).unwrap();
        let later = plan_reminder(&commitment(date(3, 10)), &preference, utc(3, 8, 9)).unwrap();
        assert_eq!(first.event_id, later.event_id);
        assert_eq!(first.kind, ReminderKind::Upcoming { days_until_due: 3 });
        assert_eq!(later.kind, ReminderKind::Upcoming { days_until_due: 2 });
        assert_eq!(later.scheduled_for, date(3, 7));

        let moved = plan_reminder(&commitment(date(3, 11)), &preference, utc(3, 8, 9)).unwrap();
        assert_ne!(
            moved.event_id, first.event_id,
            "a new due date starts a new series"
        );
        let other_user = NotificationPreference {
            principal_id: "bob".to_owned(),
            ..preference.clone()
        };
        let for_bob = plan_reminder(&commitment(date(3, 10)), &other_user, utc(3, 7, 9)).unwrap();
        assert_ne!(for_bob.event_id, first.event_id);
    }

    #[test]
    fn timezone_shifts_the_delivery_moment() {
        let preference = NotificationPreference {
            timezone: chrono_tz::Asia::Yerevan,
            deliver_at: DeliveryTime(chrono::NaiveTime::from_hms_opt(8, 30, 0).unwrap()),
            ..preference()
        };
        // 08:30 in Yerevan (UTC+4) is 04:30 UTC.
        assert_eq!(
            slot_at(
                Utc.with_ymd_and_hms(2027, 3, 7, 4, 29, 0).unwrap(),
                &preference
            ),
            None
        );
        assert_eq!(
            slot_at(
                Utc.with_ymd_and_hms(2027, 3, 7, 4, 30, 0).unwrap(),
                &preference
            )
            .as_deref(),
            Some("before-3")
        );
        // 22:00 UTC on Mar 9 is already Mar 10 in Yerevan.
        assert_eq!(
            slot_at(utc(3, 9, 22), &preference).as_deref(),
            Some("before-1")
        );
        let event = plan_reminder(&commitment(date(3, 10)), &preference, utc(3, 9, 22)).unwrap();
        assert_eq!(event.kind, ReminderKind::DueToday);
    }

    #[test]
    fn overdue_options_and_horizon() {
        let once = NotificationPreference {
            overdue_repeat_days: 0,
            ..preference()
        };
        assert_eq!(slot_at(utc(5, 1, 9), &once).as_deref(), Some("overdue-0"));

        let short_horizon = NotificationPreference {
            overdue_horizon_days: 10,
            ..preference()
        };
        assert_eq!(
            slot_at(utc(3, 18, 9), &short_horizon).as_deref(),
            Some("overdue-1")
        );
        assert_eq!(
            slot_at(utc(3, 25, 9), &short_horizon),
            None,
            "slot 15 days late"
        );
        assert_eq!(
            slot_at(utc(9, 1, 9), &short_horizon),
            None,
            "no stale due-date reminder"
        );

        let no_overdue = NotificationPreference {
            overdue_horizon_days: 0,
            ..preference()
        };
        assert_eq!(slot_at(utc(3, 11, 9), &no_overdue), None);
    }

    #[test]
    fn lead_day_zero_disabled_preferences_and_space_filter() {
        let lead_zero_only = NotificationPreference {
            lead_days: LeadDays::new([]).unwrap(),
            remind_on_due_date: true,
            ..preference()
        };
        assert_eq!(slot_at(utc(3, 9, 12), &lead_zero_only), None);
        assert_eq!(
            slot_at(utc(3, 10, 12), &lead_zero_only).as_deref(),
            Some("due")
        );

        let disabled = NotificationPreference {
            enabled: false,
            ..preference()
        };
        assert_eq!(slot_at(utc(3, 10, 12), &disabled), None);

        let other_space = NotificationPreference {
            spaces: [SpaceId::new("team").unwrap()].into(),
            ..preference()
        };
        assert_eq!(slot_at(utc(3, 10, 12), &other_space), None);
    }

    #[test]
    fn assignee_matching() {
        assert!(assignee_matches(None, "alice", "Alice"));
        assert!(assignee_matches(Some(" "), "alice", "Alice"));
        assert!(assignee_matches(Some("ALICE"), "alice", "Alice Smith"));
        assert!(assignee_matches(
            Some("alice smith"),
            "alice",
            "Alice Smith"
        ));
        assert!(!assignee_matches(Some("bob"), "alice", "Alice"));
    }
}

#[cfg(test)]
mod delivery_time_tests {
    use chrono::TimeZone;

    use super::*;
    use crate::model::{DeliveryTime, NotificationPreference};

    #[test]
    fn the_next_delivery_time_is_today_until_it_passes() {
        let mut preference = NotificationPreference::new("alice");
        preference.timezone = "Asia/Yerevan".parse().unwrap();
        preference.deliver_at = "09:00".parse::<DeliveryTime>().unwrap();
        // 04:00 UTC is 08:00 in Yerevan: today at 09:00 local (05:00 UTC).
        let morning = Utc.with_ymd_and_hms(2026, 12, 16, 4, 0, 0).unwrap();
        assert_eq!(
            next_delivery_time(&preference, morning),
            Some(Utc.with_ymd_and_hms(2026, 12, 16, 5, 0, 0).unwrap())
        );
        let on_time = Utc.with_ymd_and_hms(2026, 12, 16, 5, 0, 0).unwrap();
        assert_eq!(
            next_delivery_time(&preference, on_time),
            Some(Utc.with_ymd_and_hms(2026, 12, 17, 5, 0, 0).unwrap()),
            "strictly after now"
        );
    }
}
