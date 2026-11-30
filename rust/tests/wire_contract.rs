use serde_json::{json, Value};
use ty_multiverse_consumer::{AsyncRequest, AsyncResult};

#[test]
fn completed_replies_match_java_fixtures() {
    for fixture in [
        include_str!("../../tests/fixtures/people-get-names/production-shape.json"),
        include_str!("../../tests/fixtures/weapon-get-all/production-shape.json"),
    ] {
        let fixture: Value = serde_json::from_str(fixture).unwrap();
        let request: AsyncRequest = serde_json::from_value(fixture["request"].clone()).unwrap();
        assert_eq!(serde_json::to_value(&request).unwrap(), fixture["request"]);
        let expected = &fixture["reply"];
        let result = AsyncResult::completed(
            &request.request_id,
            expected["data"].clone(),
            expected["timestamp"].as_str().unwrap(),
        );
        assert_eq!(&serde_json::to_value(result).unwrap(), expected);
    }
}

#[test]
fn failed_replies_keep_null_data_and_error_text() {
    let result = AsyncResult::failed("fixture-id", "Fixture error", "2026-11-30T00:00:00Z");
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        json!({
            "requestId": "fixture-id",
            "status": "failed",
            "data": null,
            "error": "Fixture error",
            "timestamp": "2026-11-30T00:00:00Z",
            "source": "consumer",
        })
    );
}
