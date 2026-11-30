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

/// The database clock in the two shapes Java writes: `LocalDateTime.now()` and
/// `Instant.now()` as Jackson serializes them (JVM zone assumed UTC).
pub struct Clock {
    /// ISO_LOCAL_DATE_TIME: trailing fraction zeros dropped, e.g. `2026-11-02T07:22:07.6039`.
    pub local: String,
    /// ISO_INSTANT: fraction in groups of three digits, e.g. `2026-11-02T07:22:07.603900Z`.
    pub instant: String,
}

impl Clock {
    pub async fn now(connection: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let (seconds, micros) = sqlx::query_as::<_, (String, i64)>(
            "SELECT to_char(t AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS'),
                    extract(microseconds FROM t)::int8 % 1000000
             FROM (SELECT clock_timestamp() AS t) now",
        )
        .fetch_one(connection)
        .await?;
        Ok(Self::from_parts(&seconds, micros))
    }

    pub fn from_parts(seconds: &str, micros: i64) -> Self {
        let local = match micros {
            0 => String::new(),
            _ => format!(".{micros:06}").trim_end_matches('0').to_owned(),
        };
        let instant = match micros {
            0 => String::new(),
            _ if micros % 1000 == 0 => format!(".{:03}", micros / 1000),
            _ => format!(".{micros:06}"),
        };
        Self {
            local: format!("{seconds}{local}"),
            instant: format!("{seconds}{instant}Z"),
        }
    }
}

static BUSINESS_EVENTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Business events are off by default (2026-11-30): the Java listeners running in production
/// (ReactivePeopleConsumer / ReactiveWeaponConsumer) write none, and nothing downstream has been
/// checked against them. The runtime turns them on only with CONSUMER_BUSINESS_EVENTS_ENABLED=true.
pub fn set_business_events(enabled: bool) {
    BUSINESS_EVENTS.store(enabled, std::sync::atomic::Ordering::SeqCst);
}

pub fn business_events_enabled() -> bool {
    BUSINESS_EVENTS.load(std::sync::atomic::Ordering::SeqCst)
}

/// `tw.com.ty.common.event.BusinessEvent` written by `BusinessEventRecorder`:
/// the outbox `payload` column holds the whole serialized envelope.
pub struct BusinessEvent<'a> {
    /// Operation prefix such as `people.update`; the outcome suffix is added here.
    pub operation: &'a str,
    pub aggregate_type: &'a str,
    pub aggregate_id: Option<&'a str>,
    pub request_id: &'a str,
}

impl BusinessEvent<'_> {
    pub async fn succeeded(&self, connection: &mut PgConnection, payload: serde_json::Value) -> Result<(), sqlx::Error> {
        self.record(connection, "succeeded", payload, serde_json::Value::Null).await
    }

    /// `ErrorInfo.of(exception simple name, message)`: first line only, at most 500 characters.
    pub async fn failed(&self, connection: &mut PgConnection, code: &str, message: &str) -> Result<(), sqlx::Error> {
        let first_line = message.lines().next().unwrap_or_default();
        let message: String = first_line.chars().take(500).collect();
        let error = serde_json::json!({"code": code, "message": message});
        self.record(connection, "failed", serde_json::json!({}), error).await
    }

    async fn record(
        &self,
        connection: &mut PgConnection,
        outcome: &str,
        payload: serde_json::Value,
        error: serde_json::Value,
    ) -> Result<(), sqlx::Error> {
        if !business_events_enabled() {
            return Ok(());
        }
        let event_id: String = sqlx::query_scalar("SELECT gen_random_uuid()::text")
            .fetch_one(&mut *connection)
            .await?;
        let clock = Clock::now(&mut *connection).await?;
        let event_type = format!("{}.{outcome}", self.operation);
        let envelope = serde_json::json!({
            "eventId": event_id,
            "eventType": event_type,
            "aggregateType": self.aggregate_type,
            "aggregateId": self.aggregate_id,
            "requestId": self.request_id,
            "occurredAt": clock.instant,
            "actorId": null,
            "source": "ty-multiverse-consumer",
            "schemaVersion": 1,
            "payload": payload,
            "error": error,
        });
        OutboxEvent {
            event_id: &event_id,
            event_type: &event_type,
            aggregate_type: self.aggregate_type,
            aggregate_id: self.aggregate_id,
            request_id: Some(self.request_id),
            payload: &envelope,
            occurred_at: &clock.instant,
        }
        .append(connection)
        .await?;
        Ok(())
    }
}

/// A permanent business failure of a write handler.
#[derive(Debug, PartialEq)]
pub struct Failure {
    /// Text of the Failed reply (Java's reply prefix included).
    pub reply: String,
    /// Simple class name of the Java exception, used as `error.code` of the failed event.
    pub code: &'static str,
    /// The raw exception message, used as `error.message` of the failed event.
    pub message: String,
}

pub enum WriteOutcome {
    Completed(serde_json::Value),
    Failed(Failure),
}

/// Where a write's failed event goes (`<operation>.failed`).
#[derive(Clone, Copy)]
pub struct FailedEventTarget {
    pub operation: &'static str,
    pub aggregate_type: &'static str,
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
        self.execute_write(queue, request_id, None, async move |connection| {
            Ok(match handler(connection).await? {
                StoredReply::Completed(data) => WriteOutcome::Completed(data),
                StoredReply::Failed(reply) => WriteOutcome::Failed(Failure {
                    reply,
                    code: "",
                    message: String::new(),
                }),
            })
        })
        .await
    }

    /// Like [`Inbox::execute`], and on a business failure also records the
    /// `<operation>.failed` event. Java writes that event in a new transaction
    /// after the business transaction rolled back; here the business work is
    /// rolled back to its savepoint first and the failed event is appended to the
    /// outer transaction, so it commits atomically with the stored Failed reply
    /// and a redelivery replays the reply without a second event.
    pub async fn execute_write<F>(
        &self,
        queue: Queue,
        request_id: &str,
        failed_event: Option<FailedEventTarget>,
        handler: F,
    ) -> Result<StoredReply, sqlx::Error>
    where
        F: for<'c> AsyncFnOnce(&'c mut PgConnection) -> Result<WriteOutcome, sqlx::Error>,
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
            let reply = match handler(work.as_mut()).await? {
                WriteOutcome::Completed(data) => {
                    work.commit().await?;
                    StoredReply::Completed(data)
                }
                WriteOutcome::Failed(failure) => {
                    work.rollback().await?;
                    if let Some(target) = failed_event {
                        BusinessEvent {
                            operation: target.operation,
                            aggregate_type: target.aggregate_type,
                            aggregate_id: None,
                            request_id,
                        }
                        .failed(&mut transaction, failure.code, &failure.message)
                        .await?;
                    }
                    StoredReply::Failed(failure.reply)
                }
            };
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

#[cfg(test)]
mod tests {
    use super::Clock;

    #[test]
    fn clock_formats_match_jackson_local_date_time_and_instant() {
        let at = |micros| {
            let clock = Clock::from_parts("2026-11-02T07:22:07", micros);
            (clock.local, clock.instant)
        };
        assert_eq!(at(603916), ("2026-11-02T07:22:07.603916".into(), "2026-11-02T07:22:07.603916Z".into()));
        assert_eq!(at(603900), ("2026-11-02T07:22:07.6039".into(), "2026-11-02T07:22:07.603900Z".into()));
        assert_eq!(at(600000), ("2026-11-02T07:22:07.6".into(), "2026-11-02T07:22:07.600Z".into()));
        assert_eq!(at(0), ("2026-11-02T07:22:07".into(), "2026-11-02T07:22:07Z".into()));
    }
}
