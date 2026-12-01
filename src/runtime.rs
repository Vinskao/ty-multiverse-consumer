//! The consumer process: one lapin subscription per queue, all gated by one
//! shared [`CircuitBreaker`]; the delivery rules in [`crate::delivery`] decide
//! ack, retry, dead-letter or hold. See docs/RUST_MIGRATION_PLAN.md "執行程序".
use crate::{
    config::Config,
    delivery::{CircuitBreaker, Disposition, ExecutionError, Processor, Queue, StoredReply, HEALTH_PROBE_INTERVAL},
    handlers::{PeopleReads, WeaponReads},
    postgres::{set_business_events, Clock, Inbox, OutboxRelay, RelayOutcome},
    rabbitmq::{retry_attempt, Publisher, Subscription, TransportError},
    telegram::Alerter,
    topology, writes, AsyncRequest, AsyncResult,
};
use lapin::{
    message::Delivery,
    options::{BasicAckOptions, BasicRejectOptions},
    Connection, ConnectionProperties,
};
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::{
    collections::HashSet,
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, runtime::Handle, sync::watch, task::JoinSet};

const PUBLISH_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const PRUNE_INTERVAL: Duration = Duration::from_secs(3600);

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn log(message: impl std::fmt::Display) {
    eprintln!("{} {message}", iso_now());
}

/// `Instant.now().toString()` as Java's `AsyncResultMessage` writes it (UTC, fraction in groups of 3).
pub fn iso_now() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    iso_instant(now.as_secs() as i64, i64::from(now.subsec_micros()))
}

pub fn iso_instant(epoch_seconds: i64, micros: i64) -> String {
    let days = epoch_seconds.div_euclid(86_400);
    let secs = epoch_seconds.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let seconds = format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    );
    Clock::from_parts(&seconds, micros).instant
}

#[derive(Debug)]
pub enum RuntimeError {
    Db(sqlx::Error),
    Transport(TransportError),
    Timeout,
    NoBroker,
    NotPorted(Queue),
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(error) => write!(f, "database: {error}"),
            Self::Transport(error) => write!(f, "broker: {error}"),
            Self::Timeout => f.write_str("timed out"),
            Self::NoBroker => f.write_str("broker not connected"),
            Self::NotPorted(queue) => write!(f, "{} is not ported to Rust", queue.name()),
        }
    }
}

/// Connection-level and server-availability failures stop the whole consumer
/// (circuit breaker); everything else is specific to the message and retried.
pub fn classify(error: sqlx::Error) -> ExecutionError<RuntimeError> {
    use sqlx::Error::*;
    let dependency = match &error {
        Io(_) | Tls(_) | PoolTimedOut | PoolClosed | WorkerCrashed | Configuration(_) => true,
        Database(db) => db.code().is_some_and(|code| {
            // 08 connection, 53 resources, 57 operator intervention, 58 system, XX internal.
            ["08", "53", "57", "58", "XX"].iter().any(|class| code.starts_with(class))
        }),
        _ => false,
    };
    if dependency {
        ExecutionError::Dependency(RuntimeError::Db(error))
    } else {
        ExecutionError::Message(RuntimeError::Db(error))
    }
}

struct Broker {
    connection: Connection,
    publisher: Publisher,
}

async fn connect_broker(config: &Config) -> Result<Broker, BoxError> {
    let connection = Connection::connect_uri(config.amqp.clone(), ConnectionProperties::default()).await?;
    let channel = connection.create_channel().await?;
    topology::declare(&channel, config.business_events).await?;
    channel.close(200, "topology declared").await?;
    let publisher = Publisher::open(&connection, &Queue::ALL).await?;
    Ok(Broker { connection, publisher })
}

struct Shared {
    config: Config,
    started: Instant,
    pool: PgPool,
    inbox: Inbox,
    people: PeopleReads,
    weapons: WeaponReads,
    breaker: Mutex<CircuitBreaker>,
    healthy: watch::Sender<bool>,
    ready: AtomicBool,
    broker: RwLock<Option<Arc<Broker>>>,
    parked_reads: Mutex<HashSet<(Queue, String)>>,
    parked_dead_letters: Mutex<HashSet<(Queue, String)>>,
    alerter: Alerter,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Shared {
    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn broker(&self) -> Option<Arc<Broker>> {
        self.broker.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn can_take_delivery(&self) -> bool {
        lock(&self.breaker).can_take_delivery()
    }

    fn trip(&self, reason: &str) {
        let now = self.now();
        let mut breaker = lock(&self.breaker);
        if breaker.can_take_delivery() {
            log(format!("circuit open: {reason}; pausing all subscriptions"));
        }
        breaker.open(now);
        self.healthy.send_replace(false);
    }

    fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst) && self.can_take_delivery()
    }
}

/// Bridges the synchronous [`Processor`] contract to async sqlx/lapin. It runs on
/// a blocking thread (`spawn_blocking`) so `Handle::block_on` never stalls a worker.
struct BlockingProcessor {
    shared: Arc<Shared>,
    handle: Handle,
}

impl BlockingProcessor {
    fn db<T>(&self, work: impl Future<Output = Result<T, sqlx::Error>>) -> Result<T, ExecutionError<RuntimeError>> {
        match self.handle.block_on(tokio::time::timeout(self.shared.config.db_timeout, work)) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(classify(error)),
            Err(_) => Err(ExecutionError::Dependency(RuntimeError::Timeout)),
        }
    }

    fn publish(&self, work: impl AsyncFnOnce(&Publisher) -> Result<(), TransportError>) -> Result<(), RuntimeError> {
        let broker = self.shared.broker().ok_or(RuntimeError::NoBroker)?;
        match self.handle.block_on(tokio::time::timeout(PUBLISH_TIMEOUT, work(&broker.publisher))) {
            Ok(result) => result.map_err(RuntimeError::Transport),
            Err(_) => Err(RuntimeError::Timeout),
        }
    }
}

impl Processor for BlockingProcessor {
    type Error = RuntimeError;

    fn execute_read(&mut self, queue: Queue, request: &AsyncRequest) -> Result<StoredReply, ExecutionError<RuntimeError>> {
        let shared = self.shared.clone();
        match queue {
            Queue::PeopleGetAll | Queue::PeopleGetByName | Queue::PeopleGetNames | Queue::PeopleBatchDamage => {
                self.db(shared.people.handle(queue, request))
            }
            Queue::WeaponGetAll | Queue::WeaponGetByName | Queue::WeaponGetByOwner | Queue::WeaponExists => {
                self.db(shared.weapons.handle(queue, request))
            }
            // Not ported yet (docs/RUST_MIGRATION_PLAN.md): answer Failed instead of hanging the caller.
            _ => Err(ExecutionError::Message(RuntimeError::NotPorted(queue))),
        }
    }

    fn execute_or_replay(&mut self, queue: Queue, request: &AsyncRequest) -> Result<StoredReply, ExecutionError<RuntimeError>> {
        let shared = self.shared.clone();
        self.db(writes::handle(&shared.inbox, queue, request))
    }

    fn publish_confirmed(&mut self, request_id: &str, reply: StoredReply) -> Result<(), RuntimeError> {
        let timestamp = iso_now();
        let result = match &reply {
            StoredReply::Completed(data) => AsyncResult::completed(request_id, data.clone(), &timestamp),
            StoredReply::Failed(error) => AsyncResult::failed(request_id, error, &timestamp),
        };
        let body = serde_json::to_vec(&result).expect("reply serializes");
        self.publish(async |publisher| publisher.reply(&body).await)
    }

    fn dead_letter_confirmed(&mut self, queue: Queue, body: &[u8], attempt: u16) -> Result<(), RuntimeError> {
        self.publish(async |publisher| publisher.dead_letter(queue, body, attempt).await)
    }

    fn alert_exhausted(&mut self, queue: Queue, request_id: &str, attempt: u16) {
        log(format!("retries exhausted: queue={} requestId={request_id} attempt={attempt}", queue.name()));
        let shared = self.shared.clone();
        let request_id = request_id.to_owned();
        self.handle.spawn(async move {
            shared.alerter.alert(queue, &request_id, attempt).await;
        });
    }
}

enum Next {
    Continue,
    /// Close the channel (RabbitMQ requeues every unacked delivery) and wait for health.
    Reopen,
}

fn settle<T>(result: lapin::Result<T>) -> Next {
    match result {
        Ok(_) => Next::Continue,
        Err(_) => Next::Reopen,
    }
}

async fn handle_delivery(shared: &Arc<Shared>, queue: Queue, delivery: Delivery) -> Next {
    if !shared.can_take_delivery() {
        return Next::Reopen;
    }
    let attempt = match retry_attempt(&delivery.properties) {
        Ok(attempt) => attempt,
        Err(_) => {
            log(format!("rejecting delivery with an invalid retry header on {}", queue.name()));
            return settle(delivery.reject(BasicRejectOptions { requeue: false }).await);
        }
    };
    let request_id = serde_json::from_slice::<AsyncRequest>(&delivery.data)
        .ok()
        .map(|request| request.request_id)
        .filter(|id| !id.trim().is_empty());
    let key = request_id.clone().map(|id| (queue, id));

    // Retries are exhausted and the business work already ran; only hand it over again.
    if let Some(key) = key.as_ref().filter(|key| lock(&shared.parked_dead_letters).contains(*key)) {
        let broker = match shared.broker() {
            Some(broker) => broker,
            None => return Next::Reopen,
        };
        return match broker.publisher.dead_letter(queue, &delivery.data, attempt).await {
            Ok(()) => {
                lock(&shared.parked_dead_letters).remove(key);
                settle(delivery.ack(BasicAckOptions::default()).await)
            }
            Err(error) => {
                shared.trip(&format!("dead-letter publish failed: {error}"));
                Next::Reopen
            }
        };
    }
    let parked_read = key.as_ref().is_some_and(|key| lock(&shared.parked_reads).contains(key));

    let worker = shared.clone();
    let body = delivery.data.clone();
    let handle = Handle::current();
    let joined = tokio::task::spawn_blocking(move || {
        let mut processor = BlockingProcessor { shared: worker.clone(), handle };
        // A fresh breaker per delivery keeps the shared lock out of slow I/O; if this
        // delivery opens it, the shared breaker opens too.
        let mut local = CircuitBreaker::default();
        let now = worker.now();
        let disposition = match (parked_read, request_id) {
            (true, Some(id)) => local.resume_read_failure(&mut processor, id, now),
            _ => local.process(&mut processor, queue, &body, attempt, now),
        };
        (disposition, local.can_take_delivery())
    })
    .await;
    let Ok((disposition, closed)) = joined else {
        shared.trip("delivery worker panicked");
        return Next::Reopen;
    };
    if !closed {
        shared.trip(&format!("dependency failure on {}", queue.name()));
    }
    match disposition {
        Disposition::Ack => {
            if let Some(key) = &key {
                lock(&shared.parked_reads).remove(key);
            }
            settle(delivery.ack(BasicAckOptions::default()).await)
        }
        Disposition::RejectMalformed => {
            log(format!("rejecting malformed write on {}", queue.name()));
            settle(delivery.reject(BasicRejectOptions { requeue: false }).await)
        }
        Disposition::Retry { next_attempt, delay, error } => {
            log(format!(
                "retrying {} attempt {next_attempt} in {}s: {error}",
                queue.name(),
                delay.as_secs()
            ));
            let Some(broker) = shared.broker() else {
                shared.trip("broker not connected for retry");
                return Next::Reopen;
            };
            match broker.publisher.retry(queue, &delivery.data, next_attempt).await {
                Ok(()) => settle(delivery.ack(BasicAckOptions::default()).await),
                Err(error) => {
                    shared.trip(&format!("retry publish failed: {error}"));
                    Next::Reopen
                }
            }
        }
        Disposition::HoldUnacked => Next::Reopen,
        Disposition::HoldReadFailure { request_id } => {
            lock(&shared.parked_reads).insert((queue, request_id));
            Next::Reopen
        }
        Disposition::DeadLetterUnavailable(_) => {
            if let Some(key) = key {
                lock(&shared.parked_dead_letters).insert(key);
            }
            Next::Reopen
        }
    }
}

async fn consume(shared: Arc<Shared>, queue: Queue, mut shutdown: watch::Receiver<bool>) {
    let mut healthy = shared.healthy.subscribe();
    'subscribe: loop {
        loop {
            if *shutdown.borrow_and_update() {
                return;
            }
            if *healthy.borrow_and_update() {
                break;
            }
            tokio::select! {
                _ = healthy.changed() => {}
                _ = shutdown.changed() => {}
            }
        }
        let Some(broker) = shared.broker() else {
            shared.trip("broker not connected");
            continue;
        };
        let mut subscription = match Subscription::open(&broker.connection, queue).await {
            Ok(subscription) => subscription,
            Err(error) => {
                shared.trip(&format!("subscribe {} failed: {error}", queue.name()));
                continue;
            }
        };
        loop {
            let delivery = tokio::select! {
                biased;
                _ = shutdown.changed() => {
                    // Stop taking deliveries; closing requeues whatever lapin prefetched.
                    let _ = subscription.close().await;
                    return;
                }
                _ = healthy.changed() => {
                    if *healthy.borrow_and_update() { continue; }
                    let _ = subscription.close().await;
                    continue 'subscribe;
                }
                delivery = subscription.next() => delivery,
            };
            let next = match delivery {
                Some(Ok(delivery)) => handle_delivery(&shared, queue, delivery).await,
                _ => {
                    shared.trip(&format!("subscription {} ended", queue.name()));
                    Next::Reopen
                }
            };
            if let Next::Reopen = next {
                let _ = subscription.close().await;
                continue 'subscribe;
            }
        }
    }
}

async fn probe(shared: &Shared) -> bool {
    let db = matches!(
        tokio::time::timeout(PROBE_TIMEOUT, sqlx::query("SELECT 1").execute(&shared.pool)).await,
        Ok(Ok(_))
    );
    let connected = shared.broker().is_some_and(|broker| broker.connection.status().connected());
    let broker = connected || {
        match tokio::time::timeout(Duration::from_secs(10), connect_broker(&shared.config)).await {
            Ok(Ok(broker)) => {
                log("reconnected to RabbitMQ");
                *shared.broker.write().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(broker));
                true
            }
            _ => false,
        }
    };
    db && broker
}

async fn health_loop(shared: Arc<Shared>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        let due = lock(&shared.breaker).probe_due(shared.now());
        if !due {
            continue;
        }
        let ok = probe(&shared).await;
        let closed = {
            let mut breaker = lock(&shared.breaker);
            breaker.poll_health(shared.now(), || ok);
            breaker.can_take_delivery()
        };
        if closed {
            log("dependencies healthy; resuming subscriptions");
            shared.healthy.send_replace(true);
        }
    }
}

async fn prune_loop(shared: Arc<Shared>) {
    loop {
        loop {
            match shared.inbox.prune_expired().await {
                Ok(1000) => continue,
                Ok(_) => break,
                Err(error) => {
                    log(format!("inbox prune failed: {error}"));
                    break;
                }
            }
        }
        tokio::time::sleep(PRUNE_INTERVAL).await;
    }
}

async fn relay_loop(shared: Arc<Shared>) {
    let relay = OutboxRelay::new(shared.pool.clone());
    loop {
        let broker = match shared.broker() {
            Some(broker) if shared.can_take_delivery() => broker,
            _ => {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        match relay.publish_rabbit_next(&broker.publisher).await {
            Ok(RelayOutcome::Empty) => tokio::time::sleep(Duration::from_secs(1)).await,
            Ok(RelayOutcome::Published) => {}
            Ok(RelayOutcome::Deferred { attempt, delay_seconds }) => {
                log(format!("outbox event deferred: attempt {attempt}, next in {delay_seconds}s"))
            }
            Err(error) => {
                log(format!("outbox relay failed: {error}"));
                tokio::time::sleep(HEALTH_PROBE_INTERVAL).await;
            }
        }
    }
}

mod http {
    use super::Shared;
    use axum::{extract::State, http::StatusCode, routing::get, Json, Router};
    use serde_json::{json, Value};
    use std::sync::Arc;

    fn status(up: bool) -> (StatusCode, Json<Value>) {
        if up {
            (StatusCode::OK, Json(json!({"status": "UP"})))
        } else {
            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"status": "DOWN"})))
        }
    }

    /// Spring Boot Actuator paths used by the Deployment probes; no other consumer
    /// HTTP endpoint has a caller (see docs/RUST_MIGRATION_PLAN.md).
    pub(super) fn router(shared: Arc<Shared>) -> Router {
        Router::new()
            .route("/actuator/health", get(|State(s): State<Arc<Shared>>| async move { status(s.is_ready()) }))
            .route("/actuator/health/liveness", get(|| async { status(true) }))
            .route("/actuator/health/readiness", get(|State(s): State<Arc<Shared>>| async move { status(s.is_ready()) }))
            .with_state(shared)
    }
}

/// Bind `0.0.0.0:SERVER_PORT`, run until `shutdown` resolves, then drain.
pub async fn run(config: Config, shutdown: impl Future<Output = ()>) -> Result<(), BoxError> {
    let listener = TcpListener::bind(("0.0.0.0", config.http_port)).await?;
    run_with_listener(config, listener, shutdown).await
}

pub async fn run_with_listener(
    config: Config,
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
) -> Result<(), BoxError> {
    set_business_events(config.business_events);
    let (healthy, _) = watch::channel(true);
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .acquire_timeout(config.db_timeout)
        .connect_lazy_with(config.database.clone());
    let shared = Arc::new(Shared {
        started: Instant::now(),
        inbox: Inbox::new(pool.clone()),
        people: PeopleReads::new(pool.clone()),
        weapons: WeaponReads::new(pool.clone()),
        pool,
        breaker: Mutex::new(CircuitBreaker::default()),
        healthy,
        ready: AtomicBool::new(false),
        broker: RwLock::new(None),
        parked_reads: Mutex::default(),
        parked_dead_letters: Mutex::default(),
        alerter: Alerter::new(config.telegram_bot_token.clone(), config.telegram_chat_id.clone()),
        config,
    });

    // HTTP first, so liveness answers while startup connects.
    let mut background = JoinSet::new();
    let app = http::router(shared.clone());
    background.spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            log(format!("http server stopped: {error}"));
        }
    });

    tokio::time::timeout(shared.config.db_timeout, shared.inbox.migrate())
        .await
        .map_err(|_| "database migration timed out")??;
    let broker = connect_broker(&shared.config).await?;
    *shared.broker.write().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(broker));
    log(format!(
        "consumer started: {} queues, business events {}, telegram alerts {}",
        Queue::ALL.len(),
        if shared.config.business_events { "on" } else { "off" },
        if shared.alerter.is_configured() { "on" } else { "off" },
    ));

    background.spawn(health_loop(shared.clone()));
    background.spawn(prune_loop(shared.clone()));
    if shared.config.business_events {
        background.spawn(relay_loop(shared.clone()));
    }
    let (stop, stopped) = watch::channel(false);
    let mut subscriptions = JoinSet::new();
    for queue in Queue::ALL {
        subscriptions.spawn(consume(shared.clone(), queue, stopped.clone()));
    }
    shared.ready.store(true, Ordering::SeqCst);

    shutdown.await;
    log("shutdown requested: draining in-flight deliveries");
    shared.ready.store(false, Ordering::SeqCst);
    stop.send_replace(true);
    let drained = tokio::time::timeout(shared.config.shutdown_grace, async {
        while subscriptions.join_next().await.is_some() {}
    })
    .await
    .is_ok();
    if !drained {
        log("grace period over; closing the connection requeues unfinished deliveries");
        subscriptions.abort_all();
    }
    background.abort_all();
    if let Some(broker) = shared.broker() {
        // Unacked deliveries return to their queues when the connection closes.
        let _ = tokio::time::timeout(Duration::from_secs(3), broker.connection.close(200, "consumer shutdown")).await;
    }
    log("consumer stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_instant_matches_java_instant_to_string() {
        assert_eq!(iso_instant(0, 0), "1970-01-01T00:00:00Z");
        // 2026-11-02T07:22:07 UTC
        assert_eq!(iso_instant(1_793_604_127, 603_916), "2026-11-02T07:22:07.603916Z");
        assert_eq!(iso_instant(1_793_604_127, 600_000), "2026-11-02T07:22:07.600Z");
        assert_eq!(iso_instant(951_782_400, 0), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn connection_failures_are_dependencies_and_others_are_message_errors() {
        assert!(matches!(classify(sqlx::Error::PoolTimedOut), ExecutionError::Dependency(_)));
        assert!(matches!(
            classify(sqlx::Error::Io(std::io::Error::other("reset"))),
            ExecutionError::Dependency(_)
        ));
        assert!(matches!(classify(sqlx::Error::RowNotFound), ExecutionError::Message(_)));
        assert!(matches!(classify(sqlx::Error::Protocol("x".into())), ExecutionError::Message(_)));
    }
}
