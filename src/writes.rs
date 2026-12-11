//! The seven write queues, ported from the production Java listeners
//! (`ReactivePeopleConsumer`, `ReactiveWeaponConsumer`) and their services.
//! Outbox events follow the shapes of the legacy listeners (`PeopleConsumer`,
//! `WeaponConsumer`), the only Java code that records them. Everything runs in
//! `Inbox::execute_write`: business SQL and events share one transaction.

use crate::{
    delivery::{Queue, StoredReply},
    handlers::{PEOPLE_JSON, WEAPON_JSON},
    postgres::{BusinessEvent, Clock, FailedEventTarget, Failure, Inbox, WriteOutcome},
    AsyncRequest,
};
use serde_json::{json, Map, Value};
use sqlx::{types::Json, PgConnection};
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Trait,
    Int,
    Long,
    Bool,
    Timestamp,
    TextList,
}

/// (JSON property, column, kind) in Jackson property order. An empty column is
/// `@Transient` (`embedding`): converted and echoed, never written.
type Field = (&'static str, &'static str, Kind);

const PEOPLE: &[Field] = &[
    ("title", "title", Kind::Text),
    ("firstName", "first_name", Kind::Text),
    ("lastName", "last_name", Kind::Text),
    ("codeFirstName", "code_first_name", Kind::Text),
    ("codeLastName", "code_last_name", Kind::Text),
    ("name", "name", Kind::Text),
    ("physicPower", "physic_power", Kind::Int),
    ("magicPower", "magic_power", Kind::Int),
    ("utilityPower", "utility_power", Kind::Int),
    ("dob", "dob", Kind::Text),
    ("race", "race", Kind::Text),
    ("attributes", "attributes", Kind::Text),
    ("gender", "gender", Kind::Text),
    ("assSize", "ass_size", Kind::Text),
    ("boobsSize", "boobs_size", Kind::Text),
    ("heightCm", "height_cm", Kind::Int),
    ("weightKg", "weight_kg", Kind::Int),
    ("profession", "profession", Kind::Text),
    ("combat", "combat", Kind::Text),
    ("favoriteFoods", "favorite_foods", Kind::Text),
    ("job", "job", Kind::Text),
    ("trait", "trait", Kind::Trait),
    ("physics", "physics", Kind::Text),
    ("personality", "personality", Kind::Text),
    ("interest", "interest", Kind::Text),
    ("likes", "likes", Kind::Text),
    ("dislikes", "dislikes", Kind::Text),
    ("concubine", "concubine", Kind::Text),
    ("faction", "faction", Kind::Text),
    ("armyId", "army_id", Kind::Int),
    ("armyName", "army_name", Kind::Text),
    ("deptId", "dept_id", Kind::Int),
    ("deptName", "dept_name", Kind::Text),
    ("originArmyId", "origin_army_id", Kind::Int),
    ("originArmyName", "origin_army_name", Kind::Text),
    ("email", "email", Kind::Text),
    ("proxy", "proxy", Kind::Text),
    ("baseAttributes", "base_attributes", Kind::Text),
    ("bonusAttributes", "bonus_attributes", Kind::Text),
    ("stateAttributes", "state_attributes", Kind::Text),
    ("embedding", "", Kind::Text),
    ("createdAt", "created_at", Kind::Timestamp),
    ("updatedAt", "updated_at", Kind::Timestamp),
    ("version", "version", Kind::Long),
];

const WEAPON: &[Field] = &[
    ("weapon", "weapon", Kind::Text),
    ("owner", "owner", Kind::Text),
    ("attributes", "attributes", Kind::Text),
    ("baseDamage", "base_damage", Kind::Int),
    ("bonusDamage", "bonus_damage", Kind::Int),
    ("bonusAttributes", "bonus_attributes", Kind::TextList),
    ("stateAttributes", "state_attributes", Kind::TextList),
    ("embedding", "", Kind::Text),
    ("createdAt", "created_at", Kind::Timestamp),
    ("updatedAt", "updated_at", Kind::Timestamp),
    ("version", "version", Kind::Long),
];

/// `PeopleService.updatePeopleFields` copies these when non-null (not name,
/// timestamps or version).
fn people_mergeable(json: &str) -> bool {
    !matches!(json, "name" | "createdAt" | "updatedAt" | "version")
}

const UNNAMED_WEAPON: &str = "Value for parameter weapon must not be null. Use bindNull(…) instead.";

enum Error {
    /// A Java exception that the listener turns into a Failed reply.
    Business { code: &'static str, message: String },
    Database(sqlx::Error),
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

fn business(code: &'static str, message: impl Into<String>) -> Error {
    Error::Business {
        code,
        message: message.into(),
    }
}

fn optimistic_lock(name: &str) -> Error {
    // Spring Data R2DBC R2dbcEntityTemplate.doUpdate when a versioned UPDATE matches no row.
    business(
        "OptimisticLockingFailureException",
        format!("Failed to update table [people]; Version does not match for row with Id [{name}]"),
    )
}

/// Constraint (23xxx) and data (22xxx) errors are permanent: Java replies Failed.
/// Anything else is a dependency failure, retried by the delivery layer.
fn finish(result: Result<Value, Error>, prefix: &str) -> Result<WriteOutcome, sqlx::Error> {
    let (code, message) = match result {
        Ok(data) => return Ok(WriteOutcome::Completed(data)),
        Err(Error::Business { code, message }) => (code, message),
        Err(Error::Database(error)) => {
            let Some(database) = error.as_database_error() else {
                return Err(error);
            };
            match database.code().as_deref() {
                Some("23505") => ("DuplicateKeyException", database.message().to_owned()),
                Some(code) if code.starts_with("23") || code.starts_with("22") => {
                    ("DataIntegrityViolationException", database.message().to_owned())
                }
                _ => return Err(error),
            }
        }
    };
    Ok(WriteOutcome::Failed(Failure {
        reply: format!("{prefix}{message}"),
        code,
        message,
    }))
}

struct Context<'a> {
    operation: &'static str,
    aggregate_type: &'static str,
    request_id: &'a str,
}

impl Context<'_> {
    async fn succeeded(&self, db: &mut PgConnection, aggregate_id: Option<&str>, payload: Value) -> Result<(), Error> {
        BusinessEvent {
            operation: self.operation,
            aggregate_type: self.aggregate_type,
            aggregate_id,
            request_id: self.request_id,
        }
        .succeeded(db, payload)
        .await?;
        Ok(())
    }
}

/// Handle one write delivery: dedupe on (queue, requestId), run the business
/// write and its outbox event in one transaction, and store the reply.
pub async fn handle(inbox: &Inbox, queue: Queue, request: &AsyncRequest) -> Result<StoredReply, sqlx::Error> {
    // Failed-reply prefixes are the reactive listeners'; people insert/update/insert-multiple use the raw message.
    let (operation, aggregate_type, prefix) = match queue {
        Queue::PeopleInsert => ("people.insert", "people", ""),
        Queue::PeopleInsertMultiple => ("people.insert-multiple", "people", ""),
        Queue::PeopleUpdate => ("people.update", "people", ""),
        Queue::PeopleDeleteAll => ("people.delete-all", "people", "刪除所有角色失敗: "),
        Queue::WeaponSave => ("weapon.save", "weapon", "保存武器失敗: "),
        Queue::WeaponDelete => ("weapon.delete", "weapon", "刪除武器失敗: "),
        Queue::WeaponDeleteAll => ("weapon.delete-all", "weapon", "批量刪除武器失敗: "),
        _ => return Err(sqlx::Error::Protocol("queue is not a supported write".into())),
    };
    let payload = request.payload.as_ref().filter(|payload| !payload.is_null());
    let context = Context {
        operation,
        aggregate_type,
        request_id: &request.request_id,
    };
    let target = FailedEventTarget {
        operation,
        aggregate_type,
    };
    inbox
        .execute_write(queue, &request.request_id, Some(target), async move |db| {
            let result = match queue {
                Queue::PeopleInsert => people_insert(db, payload, &context).await,
                Queue::PeopleInsertMultiple => people_insert_multiple(db, payload, &context).await,
                Queue::PeopleUpdate => people_update(db, payload, &context).await,
                Queue::PeopleDeleteAll => people_delete_all(db, &context).await,
                Queue::WeaponSave => weapon_save(db, payload, &context).await,
                Queue::WeaponDelete => weapon_delete(db, payload, &context).await,
                _ => weapon_delete_all(db, &context).await,
            };
            finish(result, prefix)
        })
        .await
}

/// `insertPersonFromObject` → `PeopleRepository.save`: without a version Spring
/// Data INSERTs (version 0); with one it runs a versioned UPDATE of every column.
async fn people_insert(db: &mut PgConnection, payload: Option<&Value>, context: &Context<'_>) -> Result<Value, Error> {
    let mut person = convert(payload, PEOPLE, "People")?;
    normalize_timestamps(db, &mut person, PEOPLE).await?;
    match person.get("version").and_then(Value::as_i64) {
        None => {
            person.insert("version".into(), json!(0));
            insert_person(db, &person).await?;
        }
        Some(version) => {
            person.insert("version".into(), json!(version.wrapping_add(1)));
            update_person(db, &person, Some(version)).await?;
        }
    }
    person.remove("trait");
    let person = Value::Object(person);
    let name = person["name"].as_str();
    context.succeeded(db, name, json!({"after": person})).await?;
    Ok(person)
}

/// `updatePersonFromObject` → `PeopleService.updatePerson`. The event diff uses
/// the row read first, as the legacy listener does.
async fn people_update(db: &mut PgConnection, payload: Option<&Value>, context: &Context<'_>) -> Result<Value, Error> {
    let update = convert(payload, PEOPLE, "People")?;
    let Some(name) = update["name"].as_str().map(str::to_owned) else {
        return Err(business("RuntimeException", "Character name is required for update"));
    };
    let mut update = update;
    normalize_timestamps(db, &mut update, PEOPLE).await?;
    let sql = format!("SELECT {PEOPLE_JSON} || jsonb_build_object('trait', trait) FROM people WHERE name = $1");
    let before = sqlx::query_scalar::<_, Json<Value>>(&sql).bind(&name).fetch_optional(&mut *db).await?;
    // A missing person is created, which is what Java's "upsert" branch meant to do: it set version 0 and ran a
    // versioned UPDATE of a row that does not exist, so it always failed. Fixed 2026-12-01 (see RUST_MIGRATION_PLAN.md).
    let Some(Json(Value::Object(mut before))) = before else {
        update.insert("version".into(), json!(0));
        insert_person(db, &update).await?;
        update.remove("trait");
        let created = Value::Object(update);
        context.succeeded(db, Some(&name), json!({"after": created})).await?;
        return Ok(created);
    };
    let mut after = before.clone();
    for (json, _, _) in PEOPLE.iter().filter(|(json, _, _)| people_mergeable(json)) {
        if !update[*json].is_null() {
            after.insert((*json).into(), update[*json].clone());
        }
    }
    after.insert("updatedAt".into(), json!(Clock::now(db).await?.local));
    // A NULL version counts as 0 and the update matches the NULL row (Java's `WHERE version = 0` never matched it).
    let previous = after.get("version").and_then(Value::as_i64);
    after.insert("version".into(), json!(previous.unwrap_or(0).wrapping_add(1)));
    update_person(db, &after, previous).await?;
    before.remove("trait");
    after.remove("trait");
    let payload = diff(&before, &after);
    context.succeeded(db, Some(&name), payload).await?;
    Ok(Value::Object(after))
}

/// `insertMultiplePeopleFromObject` → `saveAllPeople`: per item, createdAt
/// defaults to now, updatedAt is now, and Java's ON CONFLICT upsert runs. All
/// items share this transaction (Java runs them concurrently).
async fn people_insert_multiple(
    db: &mut PgConnection,
    payload: Option<&Value>,
    context: &Context<'_>,
) -> Result<Value, Error> {
    let items = match payload {
        None => &[][..],
        Some(Value::Array(items)) => items.as_slice(),
        Some(_) => {
            return Err(business(
                "IllegalArgumentException",
                "Cannot convert payload to List<People>: expected a JSON array",
            ))
        }
    };
    let mut people = Vec::with_capacity(items.len());
    for item in items {
        people.push(match item {
            Value::Null => None,
            item => Some(convert(Some(item), PEOPLE, "People")?),
        });
    }
    let mut saved = Vec::with_capacity(people.len());
    for (index, person) in people.into_iter().enumerate() {
        let Some(mut person) = person.filter(|person| !person["name"].is_null()) else {
            return Err(business("IllegalArgumentException", format!("角色名稱為 null，索引: {index}")));
        };
        normalize_timestamps(db, &mut person, PEOPLE).await?;
        let now = json!(Clock::now(db).await?.local);
        if person["createdAt"].is_null() {
            person.insert("createdAt".into(), now.clone());
        }
        person.insert("updatedAt".into(), now);
        upsert_person(db, &person).await?;
        person.remove("trait");
        saved.push(Value::Object(person));
    }
    let names: Vec<Value> = saved.iter().map(|person| person["name"].clone()).collect();
    context
        .succeeded(db, None, json!({"count": saved.len(), "names": names}))
        .await?;
    Ok(Value::Array(saved))
}

/// `deleteAllPeopleReactive`: count, then delete; the reply data is null.
async fn people_delete_all(db: &mut PgConnection, context: &Context<'_>) -> Result<Value, Error> {
    sqlx::query("SELECT count(*) FROM people").execute(&mut *db).await?;
    sqlx::query("DELETE FROM people").execute(&mut *db).await?;
    context.succeeded(db, None, json!({})).await?;
    Ok(Value::Null)
}

/// `WeaponService.saveWeapon`: upsert with defaults and version reset to 0.
/// The reply maps RETURNING without the array columns or embedding.
async fn weapon_save(db: &mut PgConnection, payload: Option<&Value>, context: &Context<'_>) -> Result<Value, Error> {
    let mut weapon = convert(payload, WEAPON, "Weapon")?;
    normalize_timestamps(db, &mut weapon, WEAPON).await?;
    let Some(name) = weapon["weapon"].as_str().map(str::to_owned) else {
        return Err(business("IllegalArgumentException", UNNAMED_WEAPON));
    };
    let sql = format!("SELECT {WEAPON_JSON} FROM weapon WHERE weapon = $1");
    let before = sqlx::query_scalar::<_, Json<Value>>(&sql).bind(&name).fetch_optional(&mut *db).await?;
    let now = Clock::now(db).await?.local;
    let text = |key: &str| weapon[key].as_str().unwrap_or_default().to_owned();
    let number = |key: &str| weapon[key].as_i64().unwrap_or(0) as i32;
    let list = |key: &str| -> Vec<Option<String>> {
        weapon[key]
            .as_array()
            .map(|items| items.iter().map(|item| item.as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    };
    let created_at = weapon["createdAt"].as_str().map_or_else(|| now.clone(), str::to_owned);
    let Json(saved) = sqlx::query_scalar::<_, Json<Value>>(
        "INSERT INTO weapon (
             weapon, owner, attributes, base_damage, bonus_damage,
             bonus_attributes, state_attributes, created_at, updated_at, version
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8::text::timestamp, $9::text::timestamp, 0)
         ON CONFLICT (weapon) DO UPDATE SET
             owner = EXCLUDED.owner,
             attributes = EXCLUDED.attributes,
             base_damage = EXCLUDED.base_damage,
             bonus_damage = EXCLUDED.bonus_damage,
             bonus_attributes = EXCLUDED.bonus_attributes,
             state_attributes = EXCLUDED.state_attributes,
             updated_at = EXCLUDED.updated_at,
             version = 0
         RETURNING jsonb_build_object(
             'weapon', weapon, 'owner', owner, 'attributes', attributes,
             'baseDamage', base_damage, 'bonusDamage', bonus_damage,
             'bonusAttributes', NULL::text, 'stateAttributes', NULL::text, 'embedding', NULL::text,
             'createdAt', created_at, 'updatedAt', updated_at, 'version', version)",
    )
    .bind(&name)
    .bind(text("owner"))
    .bind(text("attributes"))
    .bind(number("baseDamage"))
    .bind(number("bonusDamage"))
    .bind(list("bonusAttributes"))
    .bind(list("stateAttributes"))
    .bind(created_at)
    .bind(now)
    .fetch_one(&mut *db)
    .await?;
    let before = match before {
        Some(Json(Value::Object(before))) => before,
        _ => Map::new(),
    };
    let after = saved.as_object().cloned().unwrap_or_default();
    context.succeeded(db, Some(&name), diff(&before, &after)).await?;
    Ok(saved)
}

/// `WeaponService.deleteWeapon` (`deleteById`): a missing row still succeeds.
async fn weapon_delete(db: &mut PgConnection, payload: Option<&Value>, context: &Context<'_>) -> Result<Value, Error> {
    let name = match payload {
        None => return Err(business("IllegalArgumentException", "Id must not be null")),
        Some(Value::String(name)) => name,
        // Java's `(String) payload` cast throws before any reply; Rust replies Failed instead.
        Some(_) => return Err(business("ClassCastException", "Expected a string payload")),
    };
    sqlx::query("DELETE FROM weapon WHERE weapon = $1").bind(name).execute(&mut *db).await?;
    context.succeeded(db, Some(name), json!({"weapon": name})).await?;
    Ok(Value::Bool(true))
}

/// `WeaponService.deleteAllWeapons`; the reactive listener replies with this text.
async fn weapon_delete_all(db: &mut PgConnection, context: &Context<'_>) -> Result<Value, Error> {
    sqlx::query("DELETE FROM weapon").execute(&mut *db).await?;
    context.succeeded(db, None, json!({})).await?;
    Ok(json!("所有武器已刪除"))
}

/// Spring Data insert of a new entity: only the non-null columns are listed.
async fn insert_person(db: &mut PgConnection, person: &Map<String, Value>) -> Result<(), Error> {
    let present: Vec<&Field> = persisted(PEOPLE).filter(|(json, _, _)| !person[*json].is_null()).collect();
    let columns: Vec<&str> = present.iter().map(|(_, column, _)| *column).collect();
    let values: Vec<String> = present
        .iter()
        .enumerate()
        .map(|(index, (_, _, kind))| placeholder(index + 1, *kind))
        .collect();
    let sql = format!("INSERT INTO people ({}) VALUES ({})", columns.join(", "), values.join(", "));
    let mut query = sqlx::query(&sql);
    for (json, _, _) in &present {
        query = query.bind(text_value(&person[*json]));
    }
    query.execute(&mut *db).await?;
    Ok(())
}

/// Versioned update: every column (nulls included), `version` already incremented in `person`, matched on the
/// previous version (`None` matches a NULL version).
async fn update_person(db: &mut PgConnection, person: &Map<String, Value>, previous_version: Option<i64>) -> Result<(), Error> {
    let columns: Vec<&Field> = persisted(PEOPLE).filter(|(json, _, _)| *json != "name").collect();
    let assignments: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(index, (_, column, kind))| {
            let value = placeholder(index + 1, *kind);
            match *column {
                "trait" => format!("trait = COALESCE({value}, trait)"),
                _ => format!("{column} = {value}"),
            }
        })
        .collect();
    let sql = format!(
        "UPDATE people SET {} WHERE name = ${} AND version IS NOT DISTINCT FROM ${}",
        assignments.join(", "),
        columns.len() + 1,
        columns.len() + 2
    );
    let mut query = sqlx::query(&sql);
    for (json, _, _) in &columns {
        query = query.bind(text_value(&person[*json]));
    }
    let name = person["name"].as_str();
    let updated = query.bind(name).bind(previous_version).execute(&mut *db).await?.rows_affected();
    if updated == 0 {
        return Err(optimistic_lock(name.unwrap_or("null")));
    }
    Ok(())
}

/// `PeopleService.insertPeopleWithAllFields`: version is bound as given or 0 and
/// is not updated on conflict, nor are created_at and embedding.
async fn upsert_person(db: &mut PgConnection, person: &Map<String, Value>) -> Result<(), Error> {
    let columns: Vec<&Field> = persisted(PEOPLE).collect();
    let values: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(index, (_, _, kind))| placeholder(index + 1, *kind))
        .collect();
    let updates: Vec<String> = columns
        .iter()
        .filter(|(_, column, _)| !matches!(*column, "name" | "created_at" | "version"))
        .map(|(_, column, _)| match *column {
            "trait" => "trait = COALESCE(EXCLUDED.trait, people.trait)".into(),
            _ => format!("{column} = EXCLUDED.{column}"),
        })
        .collect();
    let sql = format!(
        "INSERT INTO people ({}) VALUES ({}) ON CONFLICT (name) DO UPDATE SET {}",
        columns.iter().map(|(_, column, _)| *column).collect::<Vec<_>>().join(", "),
        values.join(", "),
        updates.join(", ")
    );
    let mut query = sqlx::query(&sql);
    for (json, _, _) in &columns {
        let value = match *json {
            "version" if person[*json].is_null() => json!(0),
            _ => person[*json].clone(),
        };
        query = query.bind(text_value(&value));
    }
    query.execute(&mut *db).await?;
    Ok(())
}

fn persisted(fields: &'static [Field]) -> impl Iterator<Item = &'static Field> {
    fields.iter().filter(|(_, column, _)| !column.is_empty())
}

fn placeholder(index: usize, kind: Kind) -> String {
    let cast = match kind {
        Kind::Text | Kind::Trait | Kind::TextList => "",
        Kind::Int => "::int4",
        Kind::Long => "::int8",
        Kind::Bool => "::bool",
        Kind::Timestamp => "::timestamp",
    };
    format!("${index}::text{cast}")
}

fn text_value(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// `BusinessEventPayloads.diff`: an empty `before` gives `{"after": ...}`; otherwise
/// only the changed keys (sorted), with their before and after values.
fn diff(before: &Map<String, Value>, after: &Map<String, Value>) -> Value {
    if before.is_empty() {
        return json!({"after": after});
    }
    let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let (mut changed, mut old, mut new) = (Vec::new(), Map::new(), Map::new());
    for key in keys {
        let (before_value, after_value) = (
            before.get(key).unwrap_or(&Value::Null),
            after.get(key).unwrap_or(&Value::Null),
        );
        if before_value != after_value {
            changed.push(key.clone());
            old.insert(key.clone(), before_value.clone());
            new.insert(key.clone(), after_value.clone());
        }
    }
    json!({"changedFields": changed, "before": old, "after": new})
}

/// Jackson `convertValue` with Spring Boot defaults: unknown properties are
/// ignored and scalars are coerced. Error texts are Rust's own.
fn convert(payload: Option<&Value>, fields: &[Field], entity: &str) -> Result<Map<String, Value>, Error> {
    let Some(Value::Object(object)) = payload else {
        return Err(business(
            "IllegalArgumentException",
            format!("Cannot convert payload to {entity}: expected a JSON object"),
        ));
    };
    let mut converted = Map::new();
    for (json, _, kind) in fields {
        let mut source = object.get(*json).unwrap_or(&Value::Null);
        if *json == "title" && source.is_null() {
            source = object.get("knownAs").unwrap_or(&Value::Null);
        }
        let value = coerce(source, *kind).map_err(|problem| {
            business(
                "IllegalArgumentException",
                format!("Cannot convert payload field `{json}` of {entity}: {problem}"),
            )
        })?;
        converted.insert((*json).into(), value);
    }
    Ok(converted)
}

/// Jackson's default `LocalDateTime` form, which the backend publishes: [year, month, day, hour, minute, second?, nanos?].
fn date_time(parts: &[Value]) -> Result<Value, &'static str> {
    let numbers: Option<Vec<u64>> = parts.iter().map(Value::as_u64).collect();
    match numbers.as_deref() {
        Some([year, month, day, hour, minute, rest @ ..]) if rest.len() <= 2 => {
            let second = rest.first().copied().unwrap_or(0);
            let nanos = rest.get(1).copied().unwrap_or(0);
            Ok(Value::String(format!(
                "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{nanos:09}"
            )))
        }
        _ => Err("not a date-time array"),
    }
}

fn coerce(value: &Value, kind: Kind) -> Result<Value, &'static str> {
    match (kind, value) {
        (_, Value::Null) => Ok(Value::Null),
        (Kind::Trait, Value::String(text)) if matches!(text.as_str(), "dominant" | "submissive") => {
            Ok(value.clone())
        }
        (Kind::Trait, _) => Err("expected dominant or submissive"),
        (Kind::Text | Kind::Timestamp, Value::String(_)) => Ok(value.clone()),
        (Kind::Timestamp, Value::Array(parts)) => date_time(parts),
        (Kind::Text, Value::Number(_) | Value::Bool(_)) => Ok(Value::String(value.to_string())),
        (Kind::Int, _) => integer(value, i32::MIN.into(), i32::MAX.into()),
        (Kind::Long, _) => integer(value, i64::MIN, i64::MAX),
        (Kind::Bool, Value::Bool(_)) => Ok(value.clone()),
        (Kind::Bool, Value::String(text)) => match text.trim() {
            "" => Ok(Value::Null),
            "true" | "True" | "TRUE" => Ok(Value::Bool(true)),
            "false" | "False" | "FALSE" => Ok(Value::Bool(false)),
            _ => Err("not a boolean"),
        },
        (Kind::Bool, Value::Number(number)) => number.as_i64().map(|number| Value::Bool(number != 0)).ok_or("not a boolean"),
        (Kind::TextList, Value::Array(items)) => items
            .iter()
            .map(|item| coerce(item, Kind::Text))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        _ => Err("unsupported JSON type"),
    }
}

/// Integers, numeric strings and (truncated) floats, as Jackson accepts them.
fn integer(value: &Value, min: i64, max: i64) -> Result<Value, &'static str> {
    let number: i128 = match value {
        Value::Number(number) => match (number.as_i64(), number.as_u64(), number.as_f64()) {
            (Some(number), _, _) => number.into(),
            (_, Some(number), _) => number.into(),
            (_, _, Some(number)) if number.is_finite() => number.trunc() as i128,
            _ => return Err("not an integer"),
        },
        Value::String(text) if text.trim().is_empty() => return Ok(Value::Null),
        Value::String(text) => text.trim().parse::<i128>().map_err(|_| "not an integer")?,
        _ => return Err("not an integer"),
    };
    if number < i128::from(min) || number > i128::from(max) {
        return Err("out of range");
    }
    Ok(json!(number as i64))
}

/// Parses date-time strings the way the database stores them and returns the
/// Jackson LocalDateTime text (`2026-11-02T07:22:07.603916`).
async fn normalize_timestamps(db: &mut PgConnection, entity: &mut Map<String, Value>, fields: &[Field]) -> Result<(), Error> {
    for (json, _, kind) in fields {
        if *kind != Kind::Timestamp {
            continue;
        }
        let Some(text) = entity[*json].as_str().map(str::to_owned) else {
            continue;
        };
        if text.trim().is_empty() {
            entity.insert((*json).into(), Value::Null);
            continue;
        }
        let parsed = sqlx::query_scalar::<_, Json<Value>>("SELECT to_jsonb($1::text::timestamp)")
            .bind(&text)
            .fetch_one(&mut *db)
            .await;
        match parsed {
            Ok(Json(value)) => {
                entity.insert((*json).into(), value);
            }
            Err(error) if error.as_database_error().and_then(|db| db.code()).is_some_and(|code| code.starts_with("22")) => {
                // The failed statement aborted the savepoint; the caller only replies Failed now.
                return Err(business(
                    "IllegalArgumentException",
                    format!("Cannot convert payload field `{json}`: `{text}` is not a date-time"),
                ));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_canonical_title_and_accepts_legacy_messages() {
        let legacy = json!({"name": "Fixture", "knownAs": "Legacy"});
        let person = convert(Some(&legacy), PEOPLE, "People").ok().unwrap();
        assert_eq!(person.get("title"), Some(&json!("Legacy")));
        assert!(!person.contains_key("knownAs"));

        let current = json!({"name": "Fixture", "title": "Current", "knownAs": "Legacy"});
        let person = convert(Some(&current), PEOPLE, "People").ok().unwrap();
        assert_eq!(person.get("title"), Some(&json!("Current")));
    }

    #[test]
    fn people_payload_preserves_explicit_name_parts() {
        let payload = json!({"name": "A", "firstName": "小明", "lastName": "王"});
        let person = convert(Some(&payload), PEOPLE, "People").ok().unwrap();
        assert_eq!(person.get("firstName"), Some(&json!("小明")));
        assert_eq!(person.get("lastName"), Some(&json!("王")));
    }

    #[test]
    fn coercion_follows_jackson_defaults() {
        assert_eq!(coerce(&json!("12"), Kind::Int), Ok(json!(12)));
        assert_eq!(coerce(&json!(1.9), Kind::Int), Ok(json!(1)));
        assert_eq!(coerce(&json!(""), Kind::Int), Ok(Value::Null));
        assert!(coerce(&json!(2_147_483_648_i64), Kind::Int).is_err());
        assert!(coerce(&json!(true), Kind::Int).is_err());
        assert_eq!(coerce(&json!(7), Kind::Text), Ok(json!("7")));
        assert_eq!(coerce(&json!("TRUE"), Kind::Bool), Ok(json!(true)));
        assert_eq!(coerce(&json!(0), Kind::Bool), Ok(json!(false)));
        assert_eq!(coerce(&json!(["a", 1, null]), Kind::TextList), Ok(json!(["a", "1", null])));
        assert!(coerce(&json!("a"), Kind::TextList).is_err());
        assert!(coerce(&json!({}), Kind::Text).is_err());
    }

    #[test]
    fn diff_lists_only_changed_keys_in_sorted_order() {
        let before = json!({"b": 1, "a": "x", "c": null});
        let after = json!({"b": 2, "a": "x", "c": null, "d": null, "e": 5});
        assert_eq!(
            diff(before.as_object().unwrap(), after.as_object().unwrap()),
            json!({"changedFields": ["b", "e"], "before": {"b": 1, "e": null}, "after": {"b": 2, "e": 5}})
        );
        assert_eq!(diff(&Map::new(), after.as_object().unwrap()), json!({"after": after}));
    }

    #[test]
    fn timestamps_arrive_as_jackson_arrays_from_the_backend() {
        let at = |value: Value| coerce(&value, Kind::Timestamp);
        assert_eq!(at(json!([2026, 12, 7, 8, 28, 11, 536000000])), Ok(json!("2026-12-07T08:28:11.536000000")));
        assert_eq!(at(json!([2026, 1, 2, 3, 4])), Ok(json!("2026-01-02T03:04:00.000000000")));
        assert!(at(json!([2026, 12])).is_err());
        assert!(at(json!([2026, 12, 7, 8, "x"])).is_err());
    }

    #[test]
    fn people_payload_keeps_trait() {
        for trait_value in ["dominant", "submissive"] {
            let payload = json!({"name": "Fixture", "trait": trait_value});
            let person = convert(Some(&payload), PEOPLE, "People").unwrap_or_else(|_| panic!("invalid fixture"));
            assert_eq!(person.get("trait"), Some(&json!(trait_value)));
        }
        let invalid = json!({"name": "Fixture", "trait": "other"});
        assert!(convert(Some(&invalid), PEOPLE, "People").is_err());
        assert!(!PEOPLE_JSON.contains("'trait'"));
    }

    #[test]
    fn convert_requires_an_object_and_reports_the_field() {
        assert!(convert(None, WEAPON, "Weapon").is_err());
        let Err(Error::Business { code, message }) = convert(Some(&json!({"baseDamage": "x"})), WEAPON, "Weapon") else {
            panic!("expected a conversion failure");
        };
        assert_eq!(code, "IllegalArgumentException");
        assert!(message.contains("baseDamage"));
        let weapon = convert(Some(&json!({"weapon": "Axe", "extra": 1})), WEAPON, "Weapon").ok().unwrap();
        assert_eq!(weapon.len(), WEAPON.len());
    }
}
