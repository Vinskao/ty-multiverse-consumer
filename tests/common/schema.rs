//! Disposable schema shared by the Postgres integration test binaries.
#![allow(dead_code)]
use sqlx::PgPool;
use ty_multiverse_consumer::postgres::Inbox;

pub const PEOPLE_COLUMNS: &str = "title, first_name, last_name, code_first_name, code_last_name, name, physic_power, magic_power, utility_power, dob, race, attributes,
    gender, ass_size, boobs_size, height_cm, weight_kg, profession, combat, favorite_foods, job, trait, physics,
    personality, interest, likes, dislikes, concubine, faction, army_id, army_name, dept_id, dept_name,
    origin_army_id, origin_army_name, email, proxy, base_attributes, bonus_attributes,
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
/// Schema for tests of the event-recording design: business events on.
pub async fn schema_pool(schema: &str) -> PgPool {
    ty_multiverse_consumer::postgres::set_business_events(true);
    fresh_schema(schema).await
}

/// Production default (2026-11-30): business events off, matching the Java listeners that run today.
pub async fn schema_pool_events_off(schema: &str) -> PgPool {
    ty_multiverse_consumer::postgres::set_business_events(false);
    fresh_schema(schema).await
}

async fn fresh_schema(schema: &str) -> PgPool {
    let url = std::env::var("CONSUMER_TEST_POSTGRES_URL").expect("disposable PostgreSQL URL required");
    let admin = PgPool::connect(&url).await.unwrap();
    let columns: Vec<String> = PEOPLE_COLUMNS
        .split(',')
        .map(|column| column.trim())
        .map(|column| match column {
            "physic_power" | "magic_power" | "utility_power" | "height_cm" | "weight_kg" | "army_id" | "dept_id"
            | "origin_army_id" => format!("{column} integer"),
            "created_at" | "updated_at" => format!("{column} timestamp"),
            "version" => "version bigint".into(),
            "trait" => "trait text CHECK (trait IN ('dominant', 'submissive'))".into(),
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

