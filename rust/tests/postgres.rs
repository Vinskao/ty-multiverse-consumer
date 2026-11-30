#![recursion_limit = "256"]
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
        "DROP TABLE IF EXISTS weapon; CREATE TABLE weapon (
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

const PEOPLE_COLUMNS: &str = "name_original, code_name, name, physic_power, magic_power, utility_power, dob, race, attributes,
    gender, ass_size, boobs_size, height_cm, weight_kg, profession, combat, favorite_foods, job, physics, known_as,
    personality, interest, likes, dislikes, concubine, faction, army_id, army_name, dept_id, dept_name,
    origin_army_id, origin_army_name, gave_birth, email, age, proxy, base_attributes, bonus_attributes,
    state_attributes, created_at, updated_at, version";

const OUTBOX_TABLE: &str = "CREATE TABLE business_event_outbox (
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
)";

/// Recreates `schema` with the production people/weapon shape (no pgvector column)
/// and the existing outbox table, so each test starts clean and can be rerun.
async fn schema_pool(schema: &str) -> PgPool {
    let url = std::env::var("CONSUMER_TEST_POSTGRES_URL").expect("disposable PostgreSQL URL required");
    let admin = PgPool::connect(&url).await.unwrap();
    let columns: Vec<String> = PEOPLE_COLUMNS
        .split(',')
        .map(|column| column.trim())
        .map(|column| match column {
            "physic_power" | "magic_power" | "utility_power" | "height_cm" | "weight_kg" | "army_id" | "dept_id"
            | "origin_army_id" | "age" => format!("{column} integer"),
            "gave_birth" => "gave_birth boolean".into(),
            "created_at" | "updated_at" => format!("{column} timestamp"),
            "version" => "version bigint".into(),
            "name" => "name text PRIMARY KEY".into(),
            other => format!("{other} text"),
        })
        .collect();
    sqlx::raw_sql(&format!(
        "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema};
         CREATE TABLE {schema}.people ({});
         CREATE TABLE {schema}.weapon (
           weapon text PRIMARY KEY, owner text, attributes text, base_damage integer, bonus_damage integer,
           bonus_attributes text[], state_attributes text[], created_at timestamp, updated_at timestamp, version bigint
         );
         SET search_path = {schema}; {OUTBOX_TABLE};",
        columns.join(", ")
    ))
    .execute(&admin)
    .await
    .unwrap();
    admin.close().await;
    let separator = if url.contains('?') { '&' } else { '?' };
    let pool = PgPool::connect(&format!("{url}{separator}options=-csearch_path%3D{schema}")).await.unwrap();
    Inbox::new(pool.clone()).migrate().await.unwrap();
    pool
}

async fn read_schema_pool() -> PgPool {
    schema_pool("read_handlers_test").await
}

fn request(payload: serde_json::Value) -> ty_multiverse_consumer::AsyncRequest {
    serde_json::from_value(json!({"requestId": "read-test", "payload": payload})).unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn people_and_weapon_list_and_lookup_reads_match_production_fixtures() {
    use ty_multiverse_consumer::{
        handlers::{PeopleReads, WeaponReads},
        AsyncRequest, AsyncResult,
    };

    let pool = read_schema_pool().await;
    let people = PeopleReads::new(pool.clone());
    let weapons = WeaponReads::new(pool.clone());

    async fn run(people: &PeopleReads, weapons: &WeaponReads, queue: Queue, request: &AsyncRequest) -> StoredReply {
        match queue {
            Queue::WeaponGetAll | Queue::WeaponGetByName => weapons.handle(queue, request).await.unwrap(),
            _ => people.handle(queue, request).await.unwrap(),
        }
    }
    // Compares the whole production reply; the fixtures use synthetic not-found text, so the error is checked separately.
    async fn assert_fixture(
        people: &PeopleReads,
        weapons: &WeaponReads,
        queue: Queue,
        fixture: &str,
        expected_error: Option<&str>,
    ) {
        let fixture: serde_json::Value = serde_json::from_str(fixture).unwrap();
        let request: AsyncRequest = serde_json::from_value(fixture["request"].clone()).unwrap();
        let timestamp = fixture["reply"]["timestamp"].as_str().unwrap();
        match run(people, weapons, queue, &request).await {
            StoredReply::Completed(data) => {
                assert!(expected_error.is_none());
                let actual = AsyncResult::completed(&request.request_id, data, timestamp);
                assert_eq!(serde_json::to_value(actual).unwrap(), fixture["reply"]);
            }
            StoredReply::Failed(error) => {
                assert_eq!(Some(error.as_str()), expected_error);
                let mut value = serde_json::to_value(AsyncResult::failed(&request.request_id, &error, timestamp)).unwrap();
                value["error"] = fixture["reply"]["error"].clone();
                assert_eq!(value, fixture["reply"]);
            }
        }
    }

    assert_fixture(&people, &weapons, Queue::PeopleGetAll, include_str!("../../tests/fixtures/people-get-all/production-shape.json"), None).await;
    assert_fixture(&people, &weapons, Queue::WeaponGetAll, include_str!("../../tests/fixtures/weapon-get-all/production-shape.json"), None).await;
    assert_fixture(&people, &weapons, Queue::PeopleGetByName, include_str!("../../tests/fixtures/people-get-by-name/production-shape.json"),
        Some("角色不存在: migration-fixture-missing-person")).await;
    assert_fixture(&people, &weapons, Queue::WeaponGetByName, include_str!("../../tests/fixtures/weapon-get-by-name/production-shape.json"),
        Some("武器不存在: migration-fixture-missing-weapon")).await;
    assert_fixture(&people, &weapons, Queue::PeopleBatchDamage, include_str!("../../tests/fixtures/people-batch-damage/production-shape.json"), None).await;

    sqlx::raw_sql(&format!(
        "INSERT INTO people ({PEOPLE_COLUMNS}) VALUES (
           'Original', 'code', 'Fixture Person', 10, 5, 1, '1990-01-01', 'elf', 'fire',
           'f', 'M', 'S', 170, 55, 'mage', 'high', 'noodles', 'guard', 'light', 'alias',
           'calm', 'books', 'tea', 'rain', 'none', 'north', 1, 'army', 2, 'dept',
           3, 'origin', false, 'a@example.com', 30, 'proxy', '{{}}', '{{}}',
           'burn', '2026-11-02 07:22:07.603916', NULL, 2);
         INSERT INTO weapon (weapon, owner, base_damage, bonus_damage, bonus_attributes, state_attributes, version)
         VALUES ('Fixture Sword', 'Fixture Person', 20, 7, ARRAY['fire'], ARRAY['burn'], 1);"
    ))
    .execute(&pool)
    .await
    .unwrap();

    assert_fixture(&people, &weapons, Queue::PeopleGetNames, include_str!("../../tests/fixtures/people-get-names/production-shape.json"), None).await;

    let person = json!({
        "nameOriginal": "Original", "codeName": "code", "name": "Fixture Person", "physicPower": 10, "magicPower": 5,
        "utilityPower": 1, "dob": "1990-01-01", "race": "elf", "attributes": "fire", "gender": "f", "assSize": "M",
        "boobsSize": "S", "heightCm": 170, "weightKg": 55, "profession": "mage", "combat": "high",
        "favoriteFoods": "noodles", "job": "guard", "physics": "light", "knownAs": "alias", "personality": "calm",
        "interest": "books", "likes": "tea", "dislikes": "rain", "concubine": "none", "faction": "north", "armyId": 1,
        "armyName": "army", "deptId": 2, "deptName": "dept", "originArmyId": 3, "originArmyName": "origin",
        "gaveBirth": false, "email": "a@example.com", "age": 30, "proxy": "proxy", "baseAttributes": "{}",
        "bonusAttributes": "{}", "stateAttributes": "burn", "embedding": null,
        "createdAt": "2026-11-02T07:22:07.603916", "updatedAt": null, "version": 2
    });
    let weapon = json!({
        "weapon": "Fixture Sword", "owner": "Fixture Person", "attributes": null, "baseDamage": 20, "bonusDamage": 7,
        "bonusAttributes": ["fire"], "stateAttributes": ["burn"], "embedding": null, "createdAt": null,
        "updatedAt": null, "version": 1
    });
    assert_eq!(people.handle(Queue::PeopleGetAll, &request(json!(null))).await.unwrap(), StoredReply::Completed(json!([person])));
    // Java looks people up case-insensitively but weapons by exact primary key.
    assert_eq!(people.handle(Queue::PeopleGetByName, &request(json!("fixture PERSON"))).await.unwrap(), StoredReply::Completed(person));
    assert_eq!(weapons.handle(Queue::WeaponGetAll, &request(json!(null))).await.unwrap(), StoredReply::Completed(json!([weapon])));
    assert_eq!(weapons.handle(Queue::WeaponGetByName, &request(json!("Fixture Sword"))).await.unwrap(), StoredReply::Completed(weapon));
    assert!(matches!(weapons.handle(Queue::WeaponGetByName, &request(json!("fixture sword"))).await.unwrap(), StoredReply::Failed(_)));
    for bad in [json!(null), json!(7)] {
        assert!(matches!(people.handle(Queue::PeopleGetByName, &request(bad.clone())).await.unwrap(), StoredReply::Failed(_)));
        assert!(matches!(weapons.handle(Queue::WeaponGetByName, &request(bad)).await.unwrap(), StoredReply::Failed(_)));
    }
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn batch_damage_matches_java_strategy_chain() {
    use ty_multiverse_consumer::handlers::PeopleReads;

    let pool = read_schema_pool().await;
    sqlx::raw_sql(
        "INSERT INTO people (name, physic_power, magic_power, utility_power, attributes, state_attributes) VALUES
           ('A', 10, 5, 1, 'fire', 'burn'),
           ('B', 3, NULL, NULL, NULL, NULL),
           ('C', NULL, NULL, NULL, 'fire', 'burn'),
           ('D', 1, 1, 1, 'fire', 'burn');
         INSERT INTO weapon (weapon, owner, base_damage, bonus_damage, bonus_attributes, state_attributes) VALUES
           ('A1', 'A', 20, 7, ARRAY['fire'], ARRAY['burn']),
           ('A2', 'A', 10, 99, ARRAY['water'], ARRAY['frozen']),
           ('C1', 'C', NULL, NULL, ARRAY['fire'], ARRAY['burn']),
           ('D1', 'D', 5, 4, ARRAY['fire', 'x'], NULL),
           ('D2', 'D', 5, 4, NULL, ARRAY['burn']),
           ('Z1', 'Nobody', 50, 50, ARRAY['fire'], ARRAY['burn']);",
    )
    .execute(&pool)
    .await
    .unwrap();
    let people = PeopleReads::new(pool);
    // A: 16 + 30 base, +7 bonus, +1.0 state (20 * 0.05) = 54. B: no weapons. C: null base and bonus damage.
    // D: 3 + 10 base, +4 bonus (D1 only), +0.25 state (D2) rounds to 17. "a" is not "A": the lookup is case-sensitive.
    let reply = people
        .handle(Queue::PeopleBatchDamage, &request(json!(["A", "B", "C", "D", "Nobody", "a", "Nobody"])))
        .await
        .unwrap();
    assert_eq!(reply, StoredReply::Completed(json!({
        "damageResults": {"A": 54, "B": 3, "C": 0, "D": 17},
        "notFoundNames": ["Nobody", "a", "Nobody"]
    })));
    assert_eq!(
        people.handle(Queue::PeopleBatchDamage, &request(json!([]))).await.unwrap(),
        StoredReply::Completed(json!({"damageResults": {}, "notFoundNames": []}))
    );
    for bad in [json!(null), json!("A"), json!({"A": 1})] {
        assert!(matches!(people.handle(Queue::PeopleBatchDamage, &request(bad)).await.unwrap(), StoredReply::Failed(_)));
    }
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
    let pool = schema_pool("inbox_outbox_test").await;
    sqlx::raw_sql("CREATE TABLE fixture_write (request_id text NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    let inbox = Inbox::new(pool.clone());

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
