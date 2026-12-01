//! 2026-11-30: production Java (ReactivePeopleConsumer / ReactiveWeaponConsumer) writes no business events, so the
//! Rust consumer must not either until the owner turns them on (CONSUMER_BUSINESS_EVENTS_ENABLED=true).
//! Separate test binary because the switch is process-wide.
#[path = "common/schema.rs"]
mod schema;

use serde_json::json;
use ty_multiverse_consumer::{
    delivery::{Queue, StoredReply},
    postgres::{business_events_enabled, Inbox},
    writes, AsyncRequest,
};

#[test]
fn events_are_off_unless_enabled() {
    assert!(!business_events_enabled());
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database"]
async fn writes_succeed_and_fail_without_any_outbox_row_by_default() {
    let pool = schema::schema_pool_events_off("events_off_test").await;
    let request = |id: &str, payload| AsyncRequest { request_id: id.into(), payload: Some(payload), ..serde_json::from_value(json!({"requestId": id})).unwrap() };
    let ok = writes::handle(&Inbox::new(pool.clone()), Queue::WeaponSave, &request("r1", json!({"weapon": "Quiet Sword", "owner": "Nobody"}))).await.unwrap();
    assert!(matches!(ok, StoredReply::Completed(_)));
    let failed = writes::handle(&Inbox::new(pool.clone()), Queue::WeaponDelete, &request("r2", json!(7))).await.unwrap();
    assert!(matches!(failed, StoredReply::Failed(_)));
    let saved: i64 = sqlx::query_scalar("SELECT count(*) FROM weapon").fetch_one(&pool).await.unwrap();
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM business_event_outbox").fetch_one(&pool).await.unwrap();
    assert_eq!((saved, events), (1, 0));
}
