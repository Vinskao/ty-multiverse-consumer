// Write queues. No production fixtures exist for these queues; every expected
// reply, row and event below is derived from the Java code:
// ReactivePeopleConsumer / ReactiveWeaponConsumer (the production listeners,
// their replies and error texts), PeopleService / WeaponService and Spring Data
// R2DBC save semantics (SQL), and the legacy PeopleConsumer / WeaponConsumer with
// BusinessEventTransaction / BusinessEventPayloads (outbox event shapes).

use super::schema_pool;
use serde_json::{json, Value};
use sqlx::{types::Json, PgPool};
use ty_multiverse_consumer::{
    delivery::{Queue, StoredReply},
    handlers::PeopleReads,
    postgres::Inbox,
    writes, AsyncRequest,
};

fn write_request(request_id: &str, payload: Value) -> AsyncRequest {
    serde_json::from_value(json!({"requestId": request_id, "payload": payload})).unwrap()
}

async fn send(pool: &PgPool, queue: Queue, request_id: &str, payload: Value) -> StoredReply {
    writes::handle(&Inbox::new(pool.clone()), queue, &write_request(request_id, payload))
        .await
        .unwrap()
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sql).fetch_one(pool).await.unwrap()
}

struct Event {
    event_type: String,
    aggregate_type: String,
    aggregate_id: Option<String>,
    request_id: Option<String>,
    envelope: Value,
}

async fn events(pool: &PgPool) -> Vec<Event> {
    sqlx::query_as::<_, (String, String, Option<String>, Option<String>, Json<Value>)>(
        "SELECT event_type, aggregate_type, aggregate_id, request_id, payload FROM business_event_outbox ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(|(event_type, aggregate_type, aggregate_id, request_id, Json(envelope))| Event {
        event_type,
        aggregate_type,
        aggregate_id,
        request_id,
        envelope,
    })
    .collect()
}

/// Checks the column values and the BusinessEvent envelope (common 2.2.3), returns its `payload`.
fn event_payload(event: &Event, event_type: &str, aggregate: (&str, Option<&str>), request_id: &str) -> Value {
    assert_eq!(
        (event.event_type.as_str(), event.aggregate_type.as_str(), event.aggregate_id.as_deref(), event.request_id.as_deref()),
        (event_type, aggregate.0, aggregate.1, Some(request_id))
    );
    let envelope = &event.envelope;
    assert_eq!(envelope["eventType"], event_type);
    assert_eq!(envelope["aggregateType"], aggregate.0);
    assert_eq!(envelope["aggregateId"], json!(aggregate.1));
    assert_eq!(envelope["requestId"], request_id);
    assert_eq!(envelope["source"], "ty-multiverse-consumer");
    assert_eq!(envelope["schemaVersion"], 1);
    assert!(envelope.get("actorId").is_some_and(Value::is_null));
    assert!(envelope.get("error").is_some());
    assert_eq!(envelope["eventId"].as_str().unwrap().len(), 36);
    let occurred = envelope["occurredAt"].as_str().unwrap();
    assert!(occurred.ends_with('Z') && occurred.as_bytes()[10] == b'T', "{occurred}");
    envelope["payload"].clone()
}

fn failed_event(event: &Event, event_type: &str, aggregate_type: &str, request_id: &str) -> (String, String) {
    assert_eq!(event_payload(event, event_type, (aggregate_type, None), request_id), json!({}));
    let error = &event.envelope["error"];
    (error["code"].as_str().unwrap().to_owned(), error["message"].as_str().unwrap().to_owned())
}

/// Java's LocalDateTime.now() as Jackson writes it: ISO local date-time, no zone.
fn assert_local_now(value: &Value) {
    let text = value.as_str().unwrap_or_else(|| panic!("expected a timestamp, got {value}"));
    assert!(text.len() >= 19 && text.as_bytes()[10] == b'T' && !text.ends_with('Z'), "{text}");
}

fn without(mut value: Value, keys: &[&str]) -> Value {
    for key in keys {
        value.as_object_mut().unwrap().remove(*key);
    }
    value
}

fn person_payload(name: &str) -> Value {
    json!({
        "title": "Original", "codeFirstName": "code", "codeLastName": "name", "name": name, "physicPower": 10, "magicPower": 5,
        "utilityPower": 1, "dob": "1990-01-01", "race": "elf", "attributes": "fire", "gender": "f",
        "heightCm": 170, "createdAt": "2026-11-02T07:22:07.603916"
    })
}

/// Every People property, absent ones null (Jackson writes all of them).
fn empty_person() -> Value {
    let mut value = json!({});
    for key in [
        "title", "firstName", "lastName", "codeFirstName", "codeLastName", "name", "physicPower", "magicPower", "utilityPower", "dob", "race",
        "attributes", "gender", "assSize", "boobsSize", "heightCm", "weightKg", "profession", "combat",
        "favoriteFoods", "job", "physics", "personality", "interest", "likes", "dislikes",
        "concubine", "faction", "armyId", "armyName", "deptId", "deptName", "originArmyId", "originArmyName",
        "email", "proxy", "baseAttributes", "bonusAttributes", "stateAttributes",
        "embedding", "createdAt", "updatedAt", "version",
    ] {
        value[key] = Value::Null;
    }
    value
}

fn merged(base: Value, fields: Value) -> Value {
    let mut base = base;
    for (key, value) in fields.as_object().unwrap() {
        base[key] = value.clone();
    }
    base
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn people_insert_writes_once_with_event_and_reports_java_failures() {
    let pool = schema_pool("people_insert_test").await;

    // No version in the payload: Spring Data treats the entity as new, sets version 0 and INSERTs.
    let reply = send(&pool, Queue::PeopleInsert, "insert-1", person_payload("Alice")).await;
    let expected = merged(merged(empty_person(), person_payload("Alice")), json!({"version": 0}));
    assert_eq!(reply, StoredReply::Completed(expected.clone()));
    let stored = PeopleReads::new(pool.clone())
        .handle(Queue::PeopleGetByName, &write_request("r", json!("Alice")))
        .await
        .unwrap();
    assert_eq!(stored, StoredReply::Completed(expected.clone()));

    let all = events(&pool).await;
    assert_eq!(all.len(), 1);
    let payload = event_payload(&all[0], "people.insert.succeeded", ("people", Some("Alice")), "insert-1");
    assert_eq!(payload, json!({"after": expected}));
    assert!(all[0].envelope["error"].is_null());

    // Redelivery replays the stored reply even with another payload: no second write or event.
    assert_eq!(send(&pool, Queue::PeopleInsert, "insert-1", person_payload("Bob")).await, reply);
    assert_eq!(count(&pool, "SELECT count(*) FROM people").await, 1);
    assert_eq!(count(&pool, "SELECT count(*) FROM business_event_outbox").await, 1);

    // Same name without a version: duplicate key. The reactive reply is the raw exception message.
    let StoredReply::Failed(error) = send(&pool, Queue::PeopleInsert, "insert-dup", person_payload("Alice")).await else {
        panic!("duplicate insert must fail");
    };
    assert!(error.contains("duplicate key"), "{error}");
    // A version in the payload makes Spring Data run UPDATE ... WHERE version = ?; a mismatch fails.
    let mut stale = person_payload("Alice");
    stale["version"] = json!(7);
    let stale_error = "Failed to update table [people]; Version does not match for row with Id [Alice]";
    assert_eq!(send(&pool, Queue::PeopleInsert, "insert-stale", stale).await, StoredReply::Failed(stale_error.into()));
    // Java's convertValue(null) yields no entity and the reactive chain never replies; Rust replies Failed.
    assert_eq!(
        send(&pool, Queue::PeopleInsert, "insert-null", json!(null)).await,
        StoredReply::Failed("Cannot convert payload to People: expected a JSON object".into())
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM people WHERE version = 0 AND race = 'elf'").await, 1);
    assert_eq!(count(&pool, "SELECT count(*) FROM people").await, 1);

    let all = events(&pool).await;
    assert_eq!(all.len(), 4);
    assert_eq!(failed_event(&all[1], "people.insert.failed", "people", "insert-dup").0, "DuplicateKeyException");
    assert_eq!(
        failed_event(&all[2], "people.insert.failed", "people", "insert-stale"),
        ("OptimisticLockingFailureException".into(), stale_error.into())
    );
    assert_eq!(failed_event(&all[3], "people.insert.failed", "people", "insert-null").0, "IllegalArgumentException");
    // A failed reply replays too, without a second failed event.
    assert!(matches!(send(&pool, Queue::PeopleInsert, "insert-dup", person_payload("Zed")).await, StoredReply::Failed(_)));
    assert_eq!(count(&pool, "SELECT count(*) FROM business_event_outbox").await, 4);

    // A matching version UPDATEs every column (nulls included) and increments the version.
    let StoredReply::Completed(updated) =
        send(&pool, Queue::PeopleInsert, "insert-versioned", json!({"name": "Alice", "race": "human", "version": 0})).await
    else {
        panic!("versioned insert must update");
    };
    assert_eq!(updated, merged(empty_person(), json!({"name": "Alice", "race": "human", "version": 1})));
    assert_eq!(
        count(&pool, "SELECT count(*) FROM people WHERE version = 1 AND race = 'human' AND created_at IS NULL AND physic_power IS NULL").await,
        1
    );
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn people_update_merges_non_null_fields_and_records_the_diff() {
    let pool = schema_pool("people_update_test").await;
    sqlx::raw_sql(
        "INSERT INTO people (name, race, physic_power, created_at, version) VALUES ('Alice', 'elf', 10, '2026-11-02 07:22:07.603916', 3);
         INSERT INTO people (name, race) VALUES ('Legacy', 'elf');",
    )
    .execute(&pool)
    .await
    .unwrap();

    let StoredReply::Completed(reply) = send(
        &pool,
        Queue::PeopleUpdate,
        "update-1",
        json!({"name": "Alice", "race": "human", "physicPower": null, "version": 99, "embedding": "[0.1]"}),
    )
    .await
    else {
        panic!("update must succeed");
    };
    // Non-null payload fields overwrite, nulls keep the row's value, the payload version is ignored,
    // updatedAt becomes now and the stored version is incremented. embedding is @Transient: echoed only.
    assert_local_now(&reply["updatedAt"]);
    assert_eq!(
        without(reply.clone(), &["updatedAt"]),
        without(
            merged(empty_person(), json!({"name": "Alice", "physicPower": 10, "race": "human", "embedding": "[0.1]",
                "createdAt": "2026-11-02T07:22:07.603916", "version": 4})),
            &["updatedAt"]
        )
    );
    assert_eq!(
        count(&pool, "SELECT count(*) FROM people WHERE name = 'Alice' AND race = 'human' AND physic_power = 10 AND version = 4 AND updated_at IS NOT NULL").await,
        1
    );

    let all = events(&pool).await;
    assert_eq!(all.len(), 1);
    let payload = event_payload(&all[0], "people.update.succeeded", ("people", Some("Alice")), "update-1");
    // BusinessEventPayloads.diff: changed keys in sorted order, before/after only for those keys.
    assert_eq!(payload["changedFields"], json!(["embedding", "race", "updatedAt", "version"]));
    assert_eq!(payload["before"], json!({"embedding": null, "race": "elf", "updatedAt": null, "version": 3}));
    assert_eq!(
        payload["after"],
        json!({"embedding": "[0.1]", "race": "human", "updatedAt": reply["updatedAt"], "version": 4})
    );

    assert_eq!(
        send(&pool, Queue::PeopleUpdate, "update-1", json!({"name": "Alice", "race": "orc"})).await,
        StoredReply::Completed(reply)
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM people WHERE race = 'orc'").await, 0);

    // The Java "upsert" branch could never work: it ran a versioned UPDATE of a missing row, and a row with a NULL
    // version never matched `WHERE version = 0`. Both now do what the code meant: a missing person is inserted
    // (version 0), and a NULL version is treated as 0 and becomes 1.
    let StoredReply::Completed(created) =
        send(&pool, Queue::PeopleUpdate, "update-missing", json!({"name": "Nobody", "race": "orc"})).await
    else {
        panic!("updating a missing person must create it");
    };
    assert_eq!(created["name"], "Nobody");
    assert_eq!(created["race"], "orc");
    assert_eq!(created["version"], 0);
    let StoredReply::Completed(legacy) =
        send(&pool, Queue::PeopleUpdate, "update-null-version", json!({"name": "Legacy", "race": "orc"})).await
    else {
        panic!("a NULL version must be updatable");
    };
    assert_eq!(legacy["version"], 1);
    assert_eq!(count(&pool, "SELECT count(*) FROM people WHERE name = 'Legacy' AND race = 'orc' AND version = 1").await, 1);
    assert_eq!(count(&pool, "SELECT count(*) FROM people WHERE name = 'Nobody' AND race = 'orc' AND version = 0").await, 1);
    assert_eq!(
        send(&pool, Queue::PeopleUpdate, "update-no-name", json!({"race": "orc"})).await,
        StoredReply::Failed("Character name is required for update".into())
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM people").await, 3);
    assert_eq!(count(&pool, "SELECT count(*) FROM people WHERE race = 'orc'").await, 2);
    let all = events(&pool).await;
    assert_eq!(all.len(), 4);
    assert_eq!(
        failed_event(&all[3], "people.update.failed", "people", "update-no-name"),
        ("RuntimeException".into(), "Character name is required for update".into())
    );
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn people_insert_multiple_upserts_all_or_nothing() {
    let pool = schema_pool("people_insert_multiple_test").await;
    sqlx::raw_sql("INSERT INTO people (name, race, created_at, version, trait) VALUES ('Alice', 'elf', '2020-01-01 00:00:00', 5, 'dominant')")
        .execute(&pool)
        .await
        .unwrap();

    let StoredReply::Completed(reply) = send(
        &pool,
        Queue::PeopleInsertMultiple,
        "multi-1",
        json!([
            {"name": "Alice", "race": "human"},
            {"name": "Bob", "race": "orc", "createdAt": "2026-11-02T07:22:07.6039", "version": 2, "trait": "submissive"},
        ]),
    )
    .await
    else {
        panic!("insert-multiple must succeed");
    };
    let people = reply.as_array().unwrap();
    assert_eq!(people.len(), 2);
    // Entities echo the payload: createdAt defaults to now, updatedAt is always now, version stays as sent.
    assert_local_now(&people[0]["createdAt"]);
    assert_local_now(&people[0]["updatedAt"]);
    assert_eq!(
        without(people[0].clone(), &["createdAt", "updatedAt"]),
        without(merged(empty_person(), json!({"name": "Alice", "race": "human"})), &["createdAt", "updatedAt"])
    );
    assert_eq!(
        without(people[1].clone(), &["updatedAt"]),
        without(
            merged(empty_person(), json!({"name": "Bob", "race": "orc", "createdAt": "2026-11-02T07:22:07.6039", "version": 2})),
            &["updatedAt"]
        )
    );
    // ON CONFLICT keeps created_at and version and replaces the other columns.
    assert_eq!(
        count(&pool, "SELECT count(*) FROM people WHERE name = 'Alice' AND race = 'human' AND trait = 'dominant' AND version = 5 AND created_at = '2020-01-01'").await,
        1
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM people WHERE name = 'Bob' AND trait = 'submissive' AND version = 2").await, 1);
    let all = events(&pool).await;
    assert_eq!(all.len(), 1);
    assert_eq!(
        event_payload(&all[0], "people.insert-multiple.succeeded", ("people", None), "multi-1"),
        json!({"count": 2, "names": ["Alice", "Bob"]})
    );

    assert_eq!(
        send(&pool, Queue::PeopleInsertMultiple, "multi-1", json!([{"name": "Carol"}])).await,
        StoredReply::Completed(reply.clone())
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM people").await, 2);

    // A null name fails the whole batch; nothing from it is written.
    assert_eq!(
        send(&pool, Queue::PeopleInsertMultiple, "multi-bad", json!([{"name": "Carol"}, {"race": "elf"}])).await,
        StoredReply::Failed("角色名稱為 null，索引: 1".into())
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM people").await, 2);
    let all = events(&pool).await;
    assert_eq!(all.len(), 2);
    assert_eq!(
        failed_event(&all[1], "people.insert-multiple.failed", "people", "multi-bad"),
        ("IllegalArgumentException".into(), "角色名稱為 null，索引: 1".into())
    );

    // A null payload converts to null and the reactive chain completes with an empty list.
    assert_eq!(send(&pool, Queue::PeopleInsertMultiple, "multi-null", json!(null)).await, StoredReply::Completed(json!([])));
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn delete_all_queues_clear_tables_with_events() {
    let pool = schema_pool("delete_all_test").await;
    sqlx::raw_sql("INSERT INTO people (name) VALUES ('Alice'), ('Bob'); INSERT INTO weapon (weapon) VALUES ('Sword');")
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(send(&pool, Queue::PeopleDeleteAll, "people-clear", json!(null)).await, StoredReply::Completed(json!(null)));
    assert_eq!(
        send(&pool, Queue::WeaponDeleteAll, "weapon-clear", json!(null)).await,
        StoredReply::Completed(json!("所有武器已刪除"))
    );
    assert_eq!(count(&pool, "SELECT (SELECT count(*) FROM people) + (SELECT count(*) FROM weapon)").await, 0);

    // Rows written after the first delivery survive a redelivery.
    sqlx::raw_sql("INSERT INTO people (name) VALUES ('Carol'); INSERT INTO weapon (weapon) VALUES ('Axe');")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(send(&pool, Queue::PeopleDeleteAll, "people-clear", json!(null)).await, StoredReply::Completed(json!(null)));
    assert_eq!(
        send(&pool, Queue::WeaponDeleteAll, "weapon-clear", json!(null)).await,
        StoredReply::Completed(json!("所有武器已刪除"))
    );
    assert_eq!(count(&pool, "SELECT (SELECT count(*) FROM people) + (SELECT count(*) FROM weapon)").await, 2);

    let all = events(&pool).await;
    assert_eq!(all.len(), 2);
    assert_eq!(event_payload(&all[0], "people.delete-all.succeeded", ("people", None), "people-clear"), json!({}));
    assert_eq!(event_payload(&all[1], "weapon.delete-all.succeeded", ("weapon", None), "weapon-clear"), json!({}));

    // These queues have no business failure. A database failure is a dependency error:
    // nothing is stored, so the delivery is retried instead of replaying a Failed reply.
    sqlx::raw_sql("ALTER TABLE weapon RENAME TO weapon_moved").execute(&pool).await.unwrap();
    let request = write_request("weapon-broken", json!(null));
    assert!(writes::handle(&Inbox::new(pool.clone()), Queue::WeaponDeleteAll, &request).await.is_err());
    assert_eq!(count(&pool, "SELECT count(*) FROM consumer_request_inbox WHERE request_id = 'weapon-broken'").await, 0);
    assert_eq!(count(&pool, "SELECT count(*) FROM business_event_outbox").await, 2);
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn weapon_save_upserts_resets_version_and_records_the_diff() {
    let pool = schema_pool("weapon_save_test").await;
    sqlx::raw_sql("INSERT INTO weapon VALUES ('Sword', 'Alice', 'fire', 7, 2, ARRAY['fire'], NULL, '2020-01-01 00:00:00', NULL, 4)")
        .execute(&pool)
        .await
        .unwrap();

    // New weapon: nulls become '' / 0 / '{}', version 0. The reply is built from RETURNING but
    // without the two array columns, so bonusAttributes/stateAttributes are always null (Java bug).
    let StoredReply::Completed(created) = send(
        &pool,
        Queue::WeaponSave,
        "save-new",
        json!({"weapon": "Axe", "bonusAttributes": ["ice"], "createdAt": "2026-11-02T07:22:07.603916"}),
    )
    .await
    else {
        panic!("save must succeed");
    };
    assert_local_now(&created["updatedAt"]);
    assert_eq!(
        without(created.clone(), &["updatedAt"]),
        json!({
            "weapon": "Axe", "owner": "", "attributes": "", "baseDamage": 0, "bonusDamage": 0,
            "bonusAttributes": null, "stateAttributes": null, "embedding": null,
            "createdAt": "2026-11-02T07:22:07.603916", "version": 0
        })
    );
    assert_eq!(
        count(&pool, "SELECT count(*) FROM weapon WHERE weapon = 'Axe' AND bonus_attributes = ARRAY['ice'] AND state_attributes = '{}'").await,
        1
    );

    // Existing weapon: every column replaced except created_at; version reset to 0.
    let StoredReply::Completed(saved) = send(
        &pool,
        Queue::WeaponSave,
        "save-existing",
        json!({"weapon": "Sword", "owner": "Bob", "baseDamage": 9, "stateAttributes": ["burn"], "version": 4}),
    )
    .await
    else {
        panic!("save must succeed");
    };
    assert_eq!(
        (saved["owner"].clone(), saved["baseDamage"].clone(), saved["createdAt"].clone(), saved["version"].clone()),
        (json!("Bob"), json!(9), json!("2020-01-01T00:00:00"), json!(0))
    );
    assert_eq!(
        count(&pool, "SELECT count(*) FROM weapon WHERE weapon = 'Sword' AND attributes = '' AND bonus_damage = 0
            AND bonus_attributes = '{}' AND state_attributes = ARRAY['burn'] AND version = 0 AND created_at = '2020-01-01'").await,
        1
    );

    let all = events(&pool).await;
    assert_eq!(all.len(), 2);
    assert_eq!(event_payload(&all[0], "weapon.save.succeeded", ("weapon", Some("Axe")), "save-new"), json!({"after": created}));
    let diff = event_payload(&all[1], "weapon.save.succeeded", ("weapon", Some("Sword")), "save-existing");
    assert_eq!(
        diff["changedFields"],
        json!(["attributes", "baseDamage", "bonusAttributes", "bonusDamage", "owner", "updatedAt", "version"])
    );
    assert_eq!(
        diff["before"],
        json!({"attributes": "fire", "baseDamage": 7, "bonusAttributes": ["fire"], "bonusDamage": 2,
            "owner": "Alice", "updatedAt": null, "version": 4})
    );
    assert_eq!(diff["after"]["bonusAttributes"], json!(null));

    assert_eq!(
        send(&pool, Queue::WeaponSave, "save-existing", json!({"weapon": "Sword", "owner": "Carol"})).await,
        StoredReply::Completed(saved)
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM weapon WHERE owner = 'Carol'").await, 0);

    // A missing name fails when DatabaseClient binds null (text from Spring's DefaultDatabaseClient).
    let unnamed = "Value for parameter weapon must not be null. Use bindNull(…) instead.";
    assert_eq!(
        send(&pool, Queue::WeaponSave, "save-unnamed", json!({"owner": "Carol"})).await,
        StoredReply::Failed(format!("保存武器失敗: {unnamed}"))
    );
    let StoredReply::Failed(error) = send(&pool, Queue::WeaponSave, "save-bad", json!({"weapon": "Bow", "baseDamage": "x"})).await
    else {
        panic!("bad payload must fail");
    };
    assert!(error.starts_with("保存武器失敗: "), "{error}");
    assert_eq!(count(&pool, "SELECT count(*) FROM weapon").await, 2);
    let all = events(&pool).await;
    assert_eq!(all.len(), 4);
    assert_eq!(
        failed_event(&all[2], "weapon.save.failed", "weapon", "save-unnamed"),
        ("IllegalArgumentException".into(), unnamed.into())
    );
    assert_eq!(failed_event(&all[3], "weapon.save.failed", "weapon", "save-bad").0, "IllegalArgumentException");
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn weapon_delete_removes_by_exact_name_with_event() {
    let pool = schema_pool("weapon_delete_test").await;
    sqlx::raw_sql("INSERT INTO weapon (weapon) VALUES ('Sword'), ('Axe')").execute(&pool).await.unwrap();

    assert_eq!(send(&pool, Queue::WeaponDelete, "delete-1", json!("Sword")).await, StoredReply::Completed(json!(true)));
    // deleteById of a missing or differently cased name deletes nothing and still succeeds.
    assert_eq!(send(&pool, Queue::WeaponDelete, "delete-2", json!("axe")).await, StoredReply::Completed(json!(true)));
    assert_eq!(count(&pool, "SELECT count(*) FROM weapon").await, 1);
    sqlx::raw_sql("INSERT INTO weapon (weapon) VALUES ('Sword')").execute(&pool).await.unwrap();
    assert_eq!(send(&pool, Queue::WeaponDelete, "delete-1", json!("Sword")).await, StoredReply::Completed(json!(true)));
    assert_eq!(count(&pool, "SELECT count(*) FROM weapon").await, 2);

    // deleteById(null) fails Spring Data's id assertion; a non-string payload is a ClassCastException
    // in Java (nack without a reply), a Failed reply in Rust.
    assert_eq!(
        send(&pool, Queue::WeaponDelete, "delete-null", json!(null)).await,
        StoredReply::Failed("刪除武器失敗: Id must not be null".into())
    );
    assert!(matches!(send(&pool, Queue::WeaponDelete, "delete-number", json!(7)).await, StoredReply::Failed(_)));
    assert_eq!(count(&pool, "SELECT count(*) FROM weapon").await, 2);

    let all = events(&pool).await;
    assert_eq!(all.len(), 4);
    assert_eq!(event_payload(&all[0], "weapon.delete.succeeded", ("weapon", Some("Sword")), "delete-1"), json!({"weapon": "Sword"}));
    assert_eq!(event_payload(&all[1], "weapon.delete.succeeded", ("weapon", Some("axe")), "delete-2"), json!({"weapon": "axe"}));
    assert_eq!(
        failed_event(&all[2], "weapon.delete.failed", "weapon", "delete-null"),
        ("IllegalArgumentException".into(), "Id must not be null".into())
    );
    assert_eq!(failed_event(&all[3], "weapon.delete.failed", "weapon", "delete-number").0, "ClassCastException");
}
