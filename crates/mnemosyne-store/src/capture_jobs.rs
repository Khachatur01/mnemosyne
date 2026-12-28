use chrono::{DateTime, SecondsFormat, Utc};
use turso::Value;

use crate::error::StoreError;
use crate::memory::MemoryStore;

impl MemoryStore {
    pub async fn put_capture_job(
        &self,
        job_id: &str,
        state: &str,
        created_at: DateTime<Utc>,
        job_json: &str,
    ) -> Result<(), StoreError> {
        let connection = self.connection.lock().await;
        connection
            .execute(
                "INSERT INTO capture_jobs (job_id, state, created_at, job_json)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(job_id) DO UPDATE SET
                    state = excluded.state,
                    job_json = excluded.job_json",
                [
                    Value::Text(job_id.to_owned()),
                    Value::Text(state.to_owned()),
                    Value::Text(sortable_millis(created_at)),
                    Value::Text(job_json.to_owned()),
                ],
            )
            .await?;
        Ok(())
    }

    pub async fn get_capture_job(&self, job_id: &str) -> Result<Option<String>, StoreError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT job_json FROM capture_jobs WHERE job_id = ?1",
                [Value::Text(job_id.to_owned())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        Ok(Some(row.get(0)?))
    }

    pub async fn list_capture_jobs(&self, limit: usize) -> Result<Vec<String>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT job_json FROM capture_jobs
                 ORDER BY created_at DESC, job_id
                 LIMIT ?1",
                [Value::Integer(limit as i64)],
            )
            .await?;
        let mut jobs = Vec::new();
        while let Some(row) = rows.next().await? {
            jobs.push(row.get(0)?);
        }
        Ok(jobs)
    }

    pub async fn claim_next_capture_job_with(
        &self,
        transform: impl FnOnce(String) -> Result<(String, String), StoreError>,
    ) -> Result<Option<String>, StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let mut rows = connection
                .query(
                    "SELECT job_id, job_json FROM capture_jobs
                     WHERE state = 'queued'
                     ORDER BY created_at, job_id
                     LIMIT 1",
                    (),
                )
                .await?;
            let Some(row) = rows.next().await? else {
                return Ok(None);
            };
            let job_id: String = row.get(0)?;
            let job_json: String = row.get(1)?;
            drop(rows);

            let (next_state, updated_json) = transform(job_json)?;
            connection
                .execute(
                    "UPDATE capture_jobs SET state = ?1, job_json = ?2 WHERE job_id = ?3",
                    [
                        Value::Text(next_state),
                        Value::Text(updated_json.clone()),
                        Value::Text(job_id),
                    ],
                )
                .await?;
            Ok(Some(updated_json))
        })
        .await
    }

    pub async fn requeue_interrupted_capture_jobs_with(
        &self,
        mut transform: impl FnMut(String) -> Result<(String, String), StoreError>,
    ) -> Result<usize, StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let mut rows = connection
                .query(
                    "SELECT job_id, job_json FROM capture_jobs
                     WHERE state = 'running'
                     ORDER BY created_at",
                    (),
                )
                .await?;
            let mut updates = Vec::new();
            while let Some(row) = rows.next().await? {
                let job_id: String = row.get(0)?;
                let job_json: String = row.get(1)?;
                updates.push((job_id, job_json));
            }
            drop(rows);

            let count = updates.len();
            for (job_id, job_json) in updates {
                let (next_state, updated_json) = transform(job_json)?;
                connection
                    .execute(
                        "UPDATE capture_jobs SET state = ?1, job_json = ?2 WHERE job_id = ?3",
                        [
                            Value::Text(next_state),
                            Value::Text(updated_json),
                            Value::Text(job_id),
                        ],
                    )
                    .await?;
            }
            Ok(count)
        })
        .await
    }

    pub async fn prune_capture_jobs(&self, before: DateTime<Utc>) -> Result<usize, StoreError> {
        let connection = self.connection.lock().await;
        let removed = connection
            .execute(
                "DELETE FROM capture_jobs
                 WHERE state IN ('done', 'failed', 'cancelled') AND created_at < ?1",
                [Value::Text(sortable_millis(before))],
            )
            .await?;
        Ok(removed as usize)
    }
}

fn sortable_millis(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}
