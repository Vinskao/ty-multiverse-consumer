use crate::delivery::{Queue, StoredReply};
use sqlx::{types::Json, Acquire, PgConnection, PgPool};

#[derive(Debug, PartialEq, Eq)]
pub enum RelayOutcome {
    Empty,
    Published,
    Deferred { attempt: i32, delay_seconds: i32 },
}

pub struct PendingEvent {
    pub event_id: String,
    pub event_type: String,
    pub payload: serde_json::Value,
}

pub struct OutboxRelay {
    pool: PgPool,
}

impl OutboxRelay {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn publish_rabbit_next(
        &self,
        publisher: &crate::rabbitmq::Publisher,
    ) -> Result<RelayOutcome, sqlx::Error> {
        self.publish_next(async |event| {
            let body =
                serde_json::to_vec(&event.payload).map_err(|_| "outbox serialization failed")?;
            publisher
                .event(&event.event_id, &event.event_type, &body)
                .await
                .map_err(|_| "outbox publisher did not confirm the routed event")
        })
        .await
    }

    /// Publish must return success only on routed confirmation and bound its wait time.
    pub async fn publish_next<F>(&self, publish: F) -> Result<RelayOutcome, sqlx::Error>
    where
        F: for<'e> AsyncFnOnce(&'e PendingEvent) -> Result<(), &'static str>,
    {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query_as::<_, (i64, String, String, Json<serde_json::Value>, i32)>(
            "SELECT id, event_id::text, event_type, payload, attempt_count
             FROM business_event_outbox
             WHERE published_at IS NULL AND next_attempt_at <= now()
             ORDER BY occurred_at, id LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, event_id, event_type, Json(payload), previous_attempts)) = row else {
            tx.commit().await?;
            return Ok(RelayOutcome::Empty);
        };
        let event = PendingEvent {
            event_id,
            event_type,
            payload,
        };
        let outcome = match publish(&event).await {
            Ok(()) => {
                sqlx::query(
                    "UPDATE business_event_outbox SET published_at = now(),
                     attempt_count = attempt_count + 1, last_error = NULL WHERE id = $1",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                RelayOutcome::Published
            }
            Err(reason) => {
                let attempt = previous_attempts + 1;
                let delay_seconds = (2_i32 << previous_attempts.clamp(0, 20)).min(300);
                sqlx::query(
                    "UPDATE business_event_outbox SET attempt_count = $2, last_error = $3,
                     next_attempt_at = now() + ($4::int * interval '1 second') WHERE id = $1",
                )
                .bind(id)
                .bind(attempt)
                .bind(reason)
                .bind(delay_seconds)
                .execute(&mut *tx)
                .await?;
                RelayOutcome::Deferred {
                    attempt,
                    delay_seconds,
                }
            }
        };
        tx.commit().await?;
        Ok(outcome)
    }
}

pub struct OutboxEvent<'a> {
    pub event_id: &'a str,
    pub event_type: &'a str,
    pub aggregate_type: &'a str,
    pub aggregate_id: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub payload: &'a serde_json::Value,
    pub occurred_at: &'a str,
}

impl OutboxEvent<'_> {
    pub async fn append(&self, connection: &mut PgConnection) -> Result<u64, sqlx::Error> {
        Ok(sqlx::query(
            "INSERT INTO business_event_outbox
               (event_id, event_type, aggregate_type, aggregate_id, request_id, payload, occurred_at)
             VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7::text::timestamptz)
             ON CONFLICT (event_id) DO NOTHING",
        )
        .bind(self.event_id)
        .bind(self.event_type)
        .bind(self.aggregate_type)
        .bind(self.aggregate_id)
        .bind(self.request_id)
        .bind(Json(self.payload))
        .bind(self.occurred_at)
        .execute(connection)
        .await?
        .rows_affected())
    }
}

pub struct Inbox {
    pool: PgPool,
}

impl Inbox {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Run at the controlled schema rollout boundary before starting subscribers.
    pub async fn migrate(&self) -> Result<(), sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        sqlx::raw_sql(include_str!(
            "../migrations/0001_consumer_request_inbox.sql"
        ))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await
    }

    /// The handler must perform all business writes and append any outbox event
    /// on the same connection. It returns permanent business failures as replies.
    pub async fn execute<F>(
        &self,
        queue: Queue,
        request_id: &str,
        handler: F,
    ) -> Result<StoredReply, sqlx::Error>
    where
        F: for<'c> AsyncFnOnce(&'c mut PgConnection) -> Result<StoredReply, sqlx::Error>,
    {
        if queue.is_read_only() {
            return Err(sqlx::Error::Protocol(
                "read queue cannot use the inbox".into(),
            ));
        }
        let mut transaction = self.pool.begin().await?;
        // A concurrent INSERT for the same key waits for the owner to commit or
        // roll back. A new statement sees the winning reply under READ COMMITTED.
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *transaction)
            .await?;
        let claimed = sqlx::query(
            "INSERT INTO consumer_request_inbox (queue, request_id)
             VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(queue.name())
        .bind(request_id)
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            == 1;
        let reply = if claimed {
            let mut work = transaction.begin().await?;
            let reply = handler(work.as_mut()).await?;
            match &reply {
                StoredReply::Completed(_) => work.commit().await?,
                StoredReply::Failed(_) => work.rollback().await?,
            }
            sqlx::query(
                "UPDATE consumer_request_inbox SET reply = $3, completed_at = clock_timestamp()
                 WHERE queue = $1 AND request_id = $2",
            )
            .bind(queue.name())
            .bind(request_id)
            .bind(Json(&reply))
            .execute(&mut *transaction)
            .await?;
            reply
        } else {
            let Json(reply) = sqlx::query_scalar::<_, Json<StoredReply>>(
                "SELECT reply FROM consumer_request_inbox WHERE queue = $1 AND request_id = $2",
            )
            .bind(queue.name())
            .bind(request_id)
            .fetch_one(&mut *transaction)
            .await?;
            reply
        };
        transaction.commit().await?;
        Ok(reply)
    }

    /// Delete a bounded batch of completed replies older than seven days.
    pub async fn prune_expired(&self) -> Result<u64, sqlx::Error> {
        Ok(sqlx::query(
            "WITH expired AS (
                SELECT queue, request_id FROM consumer_request_inbox
                WHERE completed_at < now() - INTERVAL '7 days'
                ORDER BY completed_at
                LIMIT 1000 FOR UPDATE SKIP LOCKED
             )
             DELETE FROM consumer_request_inbox USING expired
             WHERE consumer_request_inbox.queue = expired.queue
               AND consumer_request_inbox.request_id = expired.request_id",
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }
}
