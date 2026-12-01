//! End-to-end tests of the consumer runtime against a real RabbitMQ and PostgreSQL.
//!
//! Required environment (see `run-runtime.ps1`, which sets them up in Docker):
//! - `CONSUMER_TEST_AMQP_URL`: disposable RabbitMQ vhost (queues are purged).
//! - `CONSUMER_TEST_POSTGRES_URL`: disposable PostgreSQL (each test recreates its schema).
//! - `CONSUMER_TEST_PG_CONTAINER`: Docker container of that PostgreSQL; the outage
//!   and shutdown tests `docker pause` / `docker unpause` it.
//!
//! Run serially: `cargo test --test runtime -- --ignored --test-threads=1`.
#[path = "common/schema.rs"]
mod schema;

use lapin::{options::*, types::FieldTable, BasicProperties, Channel, Connection, ConnectionProperties};
use serde_json::{json, Value};
use sqlx::postgres::PgConnectOptions;
use std::{
    process::Command,
    str::FromStr,
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::oneshot};
use ty_multiverse_consumer::{config::Config, rabbitmq::DEAD_LETTER_QUEUE, runtime};

struct Running {
    stop: Option<oneshot::Sender<()>>,
    task: std::thread::JoinHandle<Result<(), String>>,
    http: String,
    admin: Channel,
    _connection: Connection,
}

fn env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!("{key} is required"))
}

fn docker(action: &str) {
    let container = env("CONSUMER_TEST_PG_CONTAINER");
    let status = Command::new("docker").args([action, &container]).status().unwrap();
    assert!(status.success(), "docker {action} {container}");
}

/// Unpauses PostgreSQL even when an assertion fails mid-test.
struct PausedDb;

impl PausedDb {
    fn pause() -> Self {
        docker("pause");
        Self
    }
}

impl Drop for PausedDb {
    fn drop(&mut self) {
        docker("unpause");
    }
}

async fn start(schema: &str, db_timeout: Duration, grace: Duration) -> Running {
    let pool = schema::schema_pool_events_off(schema).await;
    sqlx::query("INSERT INTO weapon (weapon, owner, base_damage, version) VALUES ('Sword', 'Alice', 10, 0)")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let amqp = env("CONSUMER_TEST_AMQP_URL");
    let connection = Connection::connect(&amqp, ConnectionProperties::default()).await.unwrap();
    for queue in ty_multiverse_consumer::topology::JAVA_QUEUES
        .iter()
        .map(|(queue, _)| *queue)
        .chain([DEAD_LETTER_QUEUE])
    {
        // Missing on the first run; a failed purge only closes its own channel.
        let channel = connection.create_channel().await.unwrap();
        let _ = channel.queue_purge(queue, QueuePurgeOptions::default()).await;
    }
    let admin = connection.create_channel().await.unwrap();

    let database = PgConnectOptions::from_str(&env("CONSUMER_TEST_POSTGRES_URL"))
        .unwrap()
        .options([("search_path", schema)]);
    let mut config = Config::from_lookup(|key| match key {
        "CONSUMER_DATABASE_URL" => Some(env("CONSUMER_TEST_POSTGRES_URL")),
        "CONSUMER_AMQP_URL" => Some(amqp.clone()),
        _ => None,
    })
    .unwrap();
    config.database = database;
    config.db_timeout = db_timeout;
    config.shutdown_grace = grace;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let http = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = oneshot::channel::<()>();
    // Its own runtime on its own thread, like main.rs.
    let task = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let result = runtime.block_on(async move {
            let listener = TcpListener::from_std(listener).unwrap();
            runtime::run_with_listener(config, listener, async {
                let _ = stopped.await;
            })
            .await
            .map_err(|error| error.to_string())
        });
        runtime.shutdown_background();
        result
    });
    let running = Running {
        stop: Some(stop),
        task,
        http,
        admin,
        _connection: connection,
    };
    wait_until("ready", Duration::from_secs(30), || async { readiness(&running).await == 200 }).await;
    running
}

async fn readiness(running: &Running) -> u16 {
    match reqwest::get(format!("{}/actuator/health/readiness", running.http)).await {
        Ok(response) => response.status().as_u16(),
        Err(_) => 0,
    }
}

async fn wait_until<F, Fut>(what: &str, limit: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let started = Instant::now();
    while !check().await {
        assert!(started.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn send(running: &Running, routing_key: &str, request: Value) {
    running
        .admin
        .basic_publish(
            "tymb-exchange",
            routing_key,
            BasicPublishOptions::default(),
            &serde_json::to_vec(&request).unwrap(),
            BasicProperties::default().with_delivery_mode(2),
        )
        .await
        .unwrap()
        .await
        .unwrap();
}

async fn reply(running: &Running, request_id: &str, limit: Duration) -> Option<Value> {
    let started = Instant::now();
    while started.elapsed() < limit {
        if let Some(message) = running
            .admin
            .basic_get("async-result", BasicGetOptions { no_ack: true })
            .await
            .unwrap()
        {
            let reply: Value = serde_json::from_slice(&message.delivery.data).unwrap();
            if reply["requestId"] == request_id {
                return Some(reply);
            }
            continue;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    None
}

async fn counts(running: &Running, queue: &str) -> (u32, u32) {
    let ok = running
        .admin
        .queue_declare(
            queue,
            QueueDeclareOptions {
                passive: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .unwrap();
    (ok.message_count(), ok.consumer_count())
}

async fn stop(mut running: Running) -> Duration {
    let started = Instant::now();
    running.stop.take().unwrap().send(()).unwrap();
    while !running.task.is_finished() {
        assert!(started.elapsed() < Duration::from_secs(30), "consumer must exit within 30 s");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let took = started.elapsed();
    running.task.join().unwrap().unwrap();
    took
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires disposable RabbitMQ and PostgreSQL"]
async fn read_request_gets_reply_on_async_result() {
    let running = start("runtime_read", Duration::from_secs(5), Duration::from_secs(5)).await;
    for path in ["/actuator/health", "/actuator/health/liveness", "/actuator/health/readiness"] {
        let response = reqwest::get(format!("{}{path}", running.http)).await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert_eq!(response.json::<Value>().await.unwrap(), json!({"status": "UP"}));
    }
    // Through the Java binding on tymb-exchange, as the Backend publishes it.
    send(&running, "weapon.get.by.name", json!({"requestId": "read-1", "payload": "Sword"})).await;
    let reply = reply(&running, "read-1", Duration::from_secs(15)).await.expect("reply");
    assert_eq!(reply["status"], "completed");
    assert_eq!(reply["source"], "consumer");
    assert_eq!(reply["error"], Value::Null);
    assert_eq!(reply["data"]["weapon"], "Sword");
    assert_eq!(reply["data"]["owner"], "Alice");
    assert_eq!(reply["data"]["baseDamage"], 10);
    assert!(reply["timestamp"].as_str().unwrap().ends_with('Z'));

    send(&running, "weapon.get.by.name", json!({"requestId": "read-2", "payload": "Nothing"})).await;
    let missing = self::reply(&running, "read-2", Duration::from_secs(15)).await.expect("reply");
    assert_eq!((missing["status"].as_str(), missing["data"].is_null()), (Some("failed"), true));
    assert_eq!(missing["error"], "武器不存在: Nothing");
    assert_eq!(counts(&running, "weapon-get-by-name").await.0, 0, "acked");
    stop(running).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires disposable RabbitMQ and PostgreSQL"]
async fn write_commits_once_and_redelivery_replays() {
    let running = start("runtime_write", Duration::from_secs(5), Duration::from_secs(5)).await;
    let request = json!({"requestId": "write-1", "payload": {"weapon": "Axe", "owner": "Bob", "baseDamage": 7}});
    send(&running, "weapon.save", request.clone()).await;
    let first = reply(&running, "write-1", Duration::from_secs(15)).await.expect("first reply");
    assert_eq!(first["status"], "completed");
    assert_eq!(first["data"]["weapon"], "Axe");

    // Same requestId again, as RabbitMQ redelivers after a lost ack.
    send(&running, "weapon.save", request).await;
    let second = reply(&running, "write-1", Duration::from_secs(15)).await.expect("replayed reply");
    assert_eq!(second["data"], first["data"], "replayed from the inbox, not re-executed");

    let pool = sqlx::PgPool::connect_with(
        PgConnectOptions::from_str(&env("CONSUMER_TEST_POSTGRES_URL"))
            .unwrap()
            .options([("search_path", "runtime_write")]),
    )
    .await
    .unwrap();
    let (weapons, inbox): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM weapon WHERE weapon = 'Axe'),
                (SELECT count(*) FROM consumer_request_inbox WHERE request_id = 'write-1')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((weapons, inbox), (1, 1));
    assert_eq!(counts(&running, "weapon-save").await.0, 0);
    assert_eq!(counts(&running, DEAD_LETTER_QUEUE).await.0, 0);
    stop(running).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires disposable RabbitMQ and PostgreSQL in a pausable container"]
async fn database_outage_pauses_consumption_and_resumes() {
    let running = start("runtime_outage", Duration::from_secs(3), Duration::from_secs(5)).await;
    let paused = PausedDb::pause();
    send(&running, "weapon.save", json!({"requestId": "outage-1", "payload": {"weapon": "Bow"}})).await;

    wait_until("readiness DOWN", Duration::from_secs(20), || async { readiness(&running).await == 503 }).await;
    // The held delivery went back to its queue unacked; nobody consumes while the circuit is open.
    wait_until("requeued and unsubscribed", Duration::from_secs(10), || async {
        counts(&running, "weapon-save").await == (1, 0)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(6)).await; // at least one failed 5 s probe
    assert_eq!(counts(&running, "weapon-save").await, (1, 0), "still not consumed");
    assert_eq!(counts(&running, DEAD_LETTER_QUEUE).await.0, 0, "no dead-letter");
    assert!(reply(&running, "outage-1", Duration::from_secs(1)).await.is_none(), "no reply yet");

    drop(paused);
    let reply = reply(&running, "outage-1", Duration::from_secs(40)).await.expect("reply after recovery");
    assert_eq!(reply["status"], "completed");
    assert_eq!(readiness(&running).await, 200);
    assert_eq!(counts(&running, "weapon-save").await.0, 0);
    assert_eq!(counts(&running, DEAD_LETTER_QUEUE).await.0, 0);
    stop(running).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires disposable RabbitMQ and PostgreSQL in a pausable container"]
async fn shutdown_mid_flight_requeues_the_delivery() {
    // A long DB timeout keeps the write in flight past the grace period.
    let running = start("runtime_shutdown", Duration::from_secs(60), Duration::from_secs(3)).await;
    let admin = running.admin.clone();
    let paused = PausedDb::pause();
    send(&running, "weapon.save", json!({"requestId": "term-1", "payload": {"weapon": "Spear"}})).await;
    wait_until("delivery in flight", Duration::from_secs(10), || async {
        counts(&running, "weapon-save").await.0 == 0
    })
    .await;

    let took = stop(running).await;
    assert!(took < Duration::from_secs(30), "exited in {took:?}");
    let ok = admin
        .queue_declare(
            "weapon-save",
            QueueDeclareOptions {
                passive: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .unwrap();
    assert_eq!((ok.message_count(), ok.consumer_count()), (1, 0), "requeued, no consumer left");
    let message = admin
        .basic_get("weapon-save", BasicGetOptions::default())
        .await
        .unwrap()
        .expect("requeued delivery");
    assert!(message.delivery.redelivered);
    message
        .delivery
        .nack(BasicNackOptions {
            requeue: true,
            ..Default::default()
        })
        .await
        .unwrap();
    drop(paused);
}
