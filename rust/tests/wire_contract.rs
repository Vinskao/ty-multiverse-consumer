use serde_json::{json, Value};
use ty_multiverse_consumer::{AsyncRequest, AsyncResult};

#[test]
fn requests_and_replies_match_java_fixtures() {
    for fixture in [
        include_str!("../../tests/fixtures/people-get-names/production-shape.json"),
        include_str!("../../tests/fixtures/weapon-get-all/production-shape.json"),
        include_str!("../../tests/fixtures/people-get-all/production-shape.json"),
        include_str!("../../tests/fixtures/people-get-by-name/production-shape.json"),
        include_str!("../../tests/fixtures/weapon-get-by-name/production-shape.json"),
        include_str!("../../tests/fixtures/people-batch-damage/production-shape.json"),
        include_str!("../../tests/fixtures/weapon-get-by-owner/production-shape.json"),
        include_str!("../../tests/fixtures/weapon-exists/production-shape.json"),
    ] {
        let fixture: Value = serde_json::from_str(fixture).unwrap();
        let request: AsyncRequest = serde_json::from_value(fixture["request"].clone()).unwrap();
        assert_eq!(serde_json::to_value(&request).unwrap(), fixture["request"]);
        let expected = &fixture["reply"];
        let timestamp = expected["timestamp"].as_str().unwrap();
        let result = match expected["status"].as_str().unwrap() {
            "completed" => {
                AsyncResult::completed(&request.request_id, expected["data"].clone(), timestamp)
            }
            "failed" => AsyncResult::failed(
                &request.request_id,
                expected["error"].as_str().unwrap(),
                timestamp,
            ),
            status => panic!("Unexpected fixture status: {status}"),
        };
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
