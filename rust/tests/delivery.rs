use serde_json::json;
use std::collections::HashMap;
use ty_multiverse_consumer::delivery::{process, Disposition, Processor, Queue, StoredReply};
use ty_multiverse_consumer::AsyncRequest;

#[derive(Default)]
struct FakeProcessor {
    calls: Vec<&'static str>,
    saved: HashMap<(Queue, String), StoredReply>,
    fail_commit: bool,
    fail_publish: bool,
}

impl Processor for FakeProcessor {
    type Error = &'static str;

    fn execute_or_replay(
        &mut self,
        queue: Queue,
        request: &AsyncRequest,
    ) -> Result<StoredReply, Self::Error> {
        if self.fail_commit {
            self.calls.push("rollback");
            return Err("database unavailable");
        }
        let key = (queue, request.request_id.clone());
        if let Some(saved) = self.saved.get(&key) {
            self.calls.push("replay");
            return Ok(saved.clone());
        }
        self.calls.push("commit");
        let reply = StoredReply::Completed(json!({"version": 1}));
        self.saved.insert(key, reply.clone());
        Ok(reply)
    }

    fn publish_confirmed(
        &mut self,
        _request_id: &str,
        _reply: StoredReply,
    ) -> Result<(), Self::Error> {
        self.calls.push("publish");
        if self.fail_publish {
            return Err("broker unavailable");
        }
        self.calls.push("confirmed");
        Ok(())
    }
}

const REQUEST: &[u8] = br#"{"requestId":"test-request","payload":{"name":"Fixture Person"}}"#;

#[test]
fn only_acknowledges_after_commit_and_reply_confirmation() {
    let mut processor = FakeProcessor::default();
    assert_eq!(
        process(&mut processor, Queue::PeopleInsert, REQUEST, false),
        Disposition::Ack
    );
    assert_eq!(processor.calls, ["commit", "publish", "confirmed"]);
}

#[test]
fn reply_failure_after_commit_replays_the_result_without_another_mutation() {
    let mut processor = FakeProcessor {
        fail_publish: true,
        ..Default::default()
    };
    assert_eq!(
        process(&mut processor, Queue::PeopleInsert, REQUEST, false),
        Disposition::Requeue("broker unavailable")
    );
    processor.fail_publish = false;
    assert_eq!(
        process(&mut processor, Queue::PeopleInsert, REQUEST, true),
        Disposition::Ack
    );
    assert_eq!(
        processor.calls,
        ["commit", "publish", "replay", "publish", "confirmed"]
    );
}

#[test]
fn malformed_messages_and_blank_ids_never_reach_business_processing() {
    let mut processor = FakeProcessor::default();
    for malformed in [
        b"not json".as_slice(),
        br#"{"payload":null}"#,
        br#"{"requestId":"  "}"#,
    ] {
        assert_eq!(
            process(&mut processor, Queue::PeopleInsert, malformed, false),
            Disposition::RejectMalformed
        );
    }
    assert!(processor.calls.is_empty());
}

#[test]
fn a_second_infrastructure_failure_pauses_with_the_delivery_unacknowledged() {
    let mut processor = FakeProcessor {
        fail_commit: true,
        ..Default::default()
    };
    assert_eq!(
        process(&mut processor, Queue::WeaponSave, REQUEST, true),
        Disposition::PauseUnacked("database unavailable")
    );
    assert_eq!(processor.calls, ["rollback"]);
}

#[test]
fn the_queue_catalog_covers_requests_and_excludes_gateway_replies() {
    let expected = [
        "people-get-all",
        "people-get-by-name",
        "people-get-names",
        "people-insert",
        "people-insert-multiple",
        "people-update",
        "people-delete-all",
        "people-batch-damage",
        "damage-calculation",
        "weapon-get-all",
        "weapon-get-by-name",
        "weapon-get-by-owner",
        "weapon-exists",
        "weapon-save",
        "weapon-delete",
        "weapon-delete-all",
    ];
    assert_eq!(Queue::ALL.map(Queue::name), expected);
    assert_eq!(Queue::DamageCalculation.prefetch(), 5);
    assert_eq!(Queue::WeaponDelete.prefetch(), 1);
    assert_eq!(Queue::PeopleGetNames.prefetch(), 2);
}
