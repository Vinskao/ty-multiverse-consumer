use serde_json::json;
use sqlx::PgPool;
use ty_multiverse_consumer::{
    delivery::{Queue, StoredReply},
    postgres::{Inbox, OutboxEvent, OutboxRelay, RelayOutcome},
};

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn weapon_read_handlers_match_production_fixtures() {
    use ty_multiverse_consumer::{handlers::WeaponReads, AsyncRequest, AsyncResult};

    let url = std::env::var("CONSUMER_TEST_POSTGRES_URL").expect("disposable PostgreSQL URL required");
    let pool = PgPool::connect(&url).await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE weapon (
          weapon text PRIMARY KEY, owner text, attributes text, base_damage integer, bonus_damage integer,
          bonus_attributes text[], state_attributes text[], created_at timestamp, updated_at timestamp, version bigint
        );
        INSERT INTO weapon (weapon, owner, base_damage, bonus_attributes, created_at, version)
        VALUES ('Fixture Sword', 'Fixture Owner', 7, ARRAY['fire'], '2026-11-02 07:22:07.603916', 3);",
    ).execute(&pool).await.unwrap();
    let reads = WeaponReads::new(pool);

    for (queue, fixture) in [
        (Queue::WeaponExists, include_str!("../../tests/fixtures/weapon-exists/production-shape.json")),
        (Queue::WeaponGetByOwner, include_str!("../../tests/fixtures/weapon-get-by-owner/production-shape.json")),
    ] {
        let fixture: serde_json::Value = serde_json::from_str(fixture).unwrap();
        let request: AsyncRequest = serde_json::from_value(fixture["request"].clone()).unwrap();
        let StoredReply::Completed(data) = reads.handle(queue, &request).await.unwrap() else {
            panic!("expected a successful read");
        };
        let timestamp = fixture["reply"]["timestamp"].as_str().unwrap();
        let actual = AsyncResult::completed(&request.request_id, data, timestamp);
        assert_eq!(serde_json::to_value(actual).unwrap(), fixture["reply"]);
    }
    let mut request: AsyncRequest = serde_json::from_value(json!({"requestId": "positive", "payload": "Fixture Sword"})).unwrap();
    assert_eq!(reads.handle(Queue::WeaponExists, &request).await.unwrap(), StoredReply::Completed(json!(true)));
    request.payload = Some(json!("Fixture Owner"));
    assert_eq!(reads.handle(Queue::WeaponGetByOwner, &request).await.unwrap(), StoredReply::Completed(json!([{
         "weapon": "Fixture Sword", "owner": "Fixture Owner", "attributes": null, "baseDamage": 7,
         "bonusDamage": null, "bonusAttributes": ["fire"], "stateAttributes": null, "embedding": null,
         "createdAt": "2026-11-02T07:22:07.603916", "updatedAt": null, "version": 3
    }])));
    request.payload = Some(json!(7));
    assert!(matches!(reads.handle(Queue::WeaponExists, &request).await.unwrap(), StoredReply::Failed(_)));
}

async fn append_fixture(db: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    OutboxEvent {
        event_id: "00000000-0000-4000-8000-000000000011",
        event_type: "people.insert.succeeded",
        aggregate_type: "people",
        aggregate_id: None,
        request_id: Some("retry"),
        payload: &json!({}),
        occurred_at: "2026-11-30T00:00:00Z",
    }
    .append(db)
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn writes_and_outbox_commit_once_and_roll_back_together() {
    let url =
        std::env::var("CONSUMER_TEST_POSTGRES_URL").expect("disposable PostgreSQL URL required");
    let pool = PgPool::connect(&url).await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE fixture_write (request_id text NOT NULL);
         CREATE TABLE business_event_outbox (
            id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            event_id UUID NOT NULL UNIQUE,
            event_type VARCHAR(128) NOT NULL,
            aggregate_type VARCHAR(64) NOT NULL,
            aggregate_id VARCHAR(255),
            request_id VARCHAR(128),
            payload JSONB NOT NULL,
            occurred_at TIMESTAMPTZ NOT NULL DEFAULT now(),
            published_at TIMESTAMPTZ,
            attempt_count INTEGER NOT NULL DEFAULT 0,
            next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
            last_error TEXT,
            created_at TIMESTAMPTZ NOT NULL DEFAULT now()
         )",
    )
    .execute(&pool)
    .await
    .unwrap();
    let inbox = Inbox::new(pool.clone());
    inbox.migrate().await.unwrap();

    let rolled_back = inbox
        .execute(Queue::PeopleInsert, "retry", async |db| {
            sqlx::query("INSERT INTO fixture_write VALUES ('retry')")
                .execute(&mut *db)
                .await?;
            append_fixture(&mut *db).await?;
            sqlx::query("SELECT invalid_column FROM fixture_write")
                .execute(db)
                .await?;
            Ok(StoredReply::Completed(json!(null)))
        })
        .await;
    assert!(rolled_back.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM fixture_write")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM business_event_outbox")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );

    let failed = inbox
        .execute(Queue::PeopleInsert, "permanent", async |db| {
            sqlx::query("INSERT INTO fixture_write VALUES ('permanent')")
                .execute(&mut *db)
                .await?;
            append_fixture(db).await?;
            Ok(StoredReply::Failed("fixture validation failure".into()))
        })
        .await
        .unwrap();
    assert!(matches!(failed, StoredReply::Failed(_)));
    let replayed = inbox
        .execute(Queue::PeopleInsert, "permanent", async |_| {
            panic!("a permanent failure should replay");
        })
        .await
        .unwrap();
    assert_eq!(failed, replayed);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM fixture_write")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM business_event_outbox")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );

    let run = || {
        inbox.execute(Queue::PeopleInsert, "retry", async |db| {
            sqlx::query("INSERT INTO fixture_write VALUES ('retry')")
                .execute(&mut *db)
                .await?;
            append_fixture(db).await?;
            Ok(StoredReply::Completed(json!({"version": 1})))
        })
    };
    let (left, right) = tokio::join!(run(), run());
    assert_eq!(left.unwrap(), right.unwrap());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM fixture_write")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM business_event_outbox")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );

    assert_eq!(inbox.prune_expired().await.unwrap(), 0);
    sqlx::query("UPDATE consumer_request_inbox SET completed_at = now() - interval '8 days' WHERE request_id = 'retry'").execute(&pool).await.unwrap();
    assert_eq!(inbox.prune_expired().await.unwrap(), 1);

    let relay = OutboxRelay::new(pool.clone());
    assert_eq!(
        relay
            .publish_next(async |event| {
                assert_eq!(event.event_type, "people.insert.succeeded");
                assert_eq!(event.event_id, "00000000-0000-4000-8000-000000000011");
                Err("fixture publish returned")
            })
            .await
            .unwrap(),
        RelayOutcome::Deferred {
            attempt: 1,
            delay_seconds: 2
        }
    );
    assert_eq!(
        relay
            .publish_next(async |_| panic!("event is in backoff"))
            .await
            .unwrap(),
        RelayOutcome::Empty
    );
    sqlx::query("UPDATE business_event_outbox SET next_attempt_at = now()")
        .execute(&pool)
        .await
        .unwrap();
    if let Ok(amqp_url) = std::env::var("CONSUMER_TEST_AMQP_URL") {
        use lapin::{
            options::*, types::FieldTable, Connection, ConnectionProperties, ExchangeKind,
        };
        use ty_multiverse_consumer::rabbitmq::Publisher;

        let connection = Connection::connect(&amqp_url, ConnectionProperties::default())
            .await
            .unwrap();
        let channel = connection.create_channel().await.unwrap();
        channel
            .exchange_declare(
                "tymb-event-exchange",
                ExchangeKind::Topic,
                ExchangeDeclareOptions::default(),
                FieldTable::default(),
            )
            .await
            .unwrap();
        channel
            .queue_declare(
                "relay-events",
                QueueDeclareOptions::default(),
                FieldTable::default(),
            )
            .await
            .unwrap();
        channel
            .queue_bind(
                "relay-events",
                "tymb-event-exchange",
                "event.people.insert.succeeded",
                QueueBindOptions::default(),
                FieldTable::default(),
            )
            .await
            .unwrap();
        let publisher = Publisher::open(&connection, &[]).await.unwrap();
        assert_eq!(
            relay.publish_rabbit_next(&publisher).await.unwrap(),
            RelayOutcome::Published
        );
        let delivered = channel
            .basic_get("relay-events", BasicGetOptions { no_ack: true })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            delivered
                .delivery
                .properties
                .message_id()
                .as_ref()
                .unwrap()
                .as_str(),
            "00000000-0000-4000-8000-000000000011"
        );
    } else {
        assert_eq!(
            relay.publish_next(async |_| Ok(())).await.unwrap(),
            RelayOutcome::Published
        );
    }
    let published: (bool, i32, Option<String>) = sqlx::query_as(
        "SELECT published_at IS NOT NULL, attempt_count, last_error FROM business_event_outbox",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(published, (true, 2, None));
}
