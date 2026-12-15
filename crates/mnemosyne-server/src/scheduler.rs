use std::sync::Arc;

use chrono::Utc;

use crate::service::MnemosyneService;

/// Runs reminder ticks until the task is dropped, waiting the configured
/// `tick_seconds` between them. A configuration change cuts the wait short,
/// so a new schedule applies at once. Returns when reminders are not
/// available. A failed tick is logged and the next one tries again; delivery
/// state lives in the notify database, so nothing is lost or sent twice.
pub async fn run_reminder_scheduler(service: Arc<MnemosyneService>) {
    let mut revisions = service.watch_revisions();
    loop {
        let Some(period) = service.reminder_tick_period() else {
            return;
        };
        tokio::select! {
            () = tokio::time::sleep(period) => {}
            changed = revisions.changed() => {
                if changed.is_err() {
                    return;
                }
                continue;
            }
        }
        match service.run_reminder_tick(Utc::now()).await {
            Ok(report) => {
                let delivery = &report.delivery;
                if report.new_reminders + delivery.delivered + delivery.failed + delivery.abandoned
                    > 0
                {
                    eprintln!(
                        "reminders: {new} new, {delivered} delivered, {failed} failed, {abandoned} abandoned",
                        new = report.new_reminders,
                        delivered = delivery.delivered,
                        failed = delivery.failed,
                        abandoned = delivery.abandoned,
                    );
                }
            }
            Err(error) => eprintln!("reminder scheduler: {error}"),
        }
    }
}
