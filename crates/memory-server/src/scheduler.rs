use std::sync::Arc;

use chrono::Utc;
use tokio::time::MissedTickBehavior;

use crate::service::MemoryService;

/// Runs a reminder tick every `[notify] tick_seconds` until the task is
/// dropped. Returns at once when reminders are not configured. A failed tick
/// is logged and the next one tries again; delivery state lives in the notify
/// database, so nothing is lost or sent twice across ticks or restarts.
pub async fn run_reminder_scheduler(service: Arc<MemoryService>) {
    let Some(period) = service.reminder_tick_period() else {
        return;
    };
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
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
