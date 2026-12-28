use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;

use crate::service::MnemosyneService;

/// Runs trigger evaluation and attention delivery ticks until the task is dropped.
/// Between ticks it waits the configured `tick_seconds`, or less when a trigger
/// comes due sooner; a configuration change or a new/updated trigger cuts the wait short.
/// Delivery attempts and attention events live in `memory.turso`, so nothing is lost
/// or sent twice.
pub async fn run_trigger_scheduler(service: Arc<MnemosyneService>) {
    let mut revisions = service.watch_revisions();
    let mut next_wake = None;
    loop {
        let period = service.trigger_tick_period();
        let until_due = next_wake.map(|wake: chrono::DateTime<Utc>| {
            (wake - Utc::now()).to_std().unwrap_or(Duration::ZERO)
        });
        let wait = until_due.map_or(period, |until_due| until_due.min(period));
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = service.trigger_changes.notified() => {}
            changed = revisions.changed() => {
                if changed.is_err() {
                    return;
                }
                continue;
            }
        }
        let now = Utc::now();
        match service.run_trigger_tick(now).await {
            Ok(report) => {
                next_wake = report.next_wake;
                if report.fired_events + report.delivered + report.failed + report.abandoned > 0 {
                    eprintln!(
                        "triggers: {fired} fired, {delivered} delivered, {failed} failed, {abandoned} abandoned",
                        fired = report.fired_events,
                        delivered = report.delivered,
                        failed = report.failed,
                        abandoned = report.abandoned,
                    );
                }
            }
            Err(error) => eprintln!("trigger scheduler: {error}"),
        }
    }
}
