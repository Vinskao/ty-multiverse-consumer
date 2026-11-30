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
    fail_dead_letter: bool,
    permanent_failure: bool,
}

impl Processor for FakeProcessor {
    type Error = &'static str;

    fn execute_read(&mut self, _: Queue, _: &AsyncRequest) -> Result<StoredReply, Self::Error> {
        self.calls.push("read");
        Ok(StoredReply::Completed(json!([])))
    }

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
        let reply = if self.permanent_failure {
            StoredReply::Failed("invalid business data".to_owned())
        } else {
            StoredReply::Completed(json!({"version": 1}))
        };
        self.saved.insert(key, reply.clone());
        Ok(reply)
    }

    fn publish_confirmed(
        &mut self,
        _request_id: &str,
        reply: StoredReply,
    ) -> Result<(), Self::Error> {
        if matches!(reply, StoredReply::Failed(_)) {
            self.calls.push("failed reply");
        }
        self.calls.push("publish");
        if self.fail_publish {
            return Err("broker unavailable");
        }
        self.calls.push("confirmed");
        Ok(())
    }

    fn dead_letter_confirmed(&mut self, _: Queue, _: &[u8], _: u16) -> Result<(), Self::Error> {
        self.calls.push("dead letter");
        if self.fail_dead_letter {
            return Err("DLQ unavailable");
        }
        Ok(())
    }

    fn alert_exhausted(&mut self, _: Queue, _: &str, _: u16) {
        self.calls.push("alert");
    }
}

const REQUEST: &[u8] = br#"{"requestId":"test-request","payload":{"name":"Fixture Person"}}"#;

#[test]
fn only_acknowledges_after_commit_and_reply_confirmation() {
    let mut processor = FakeProcessor::default();
    assert_eq!(
        process(&mut processor, Queue::PeopleInsert, REQUEST, 0),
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
        process(&mut processor, Queue::PeopleInsert, REQUEST, 0),
        Disposition::Retry {
            next_attempt: 1,
            error: "broker unavailable"
        }
    );
    processor.fail_publish = false;
    assert_eq!(
        process(&mut processor, Queue::PeopleInsert, REQUEST, 1),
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
            process(&mut processor, Queue::PeopleInsert, malformed, 0),
            Disposition::RejectMalformed
        );
    }
    assert!(processor.calls.is_empty());
}

#[test]
fn repeated_infrastructure_failure_dead_letters_and_alerts_after_the_limit() {
    let mut processor = FakeProcessor {
        fail_commit: true,
        ..Default::default()
    };
    for attempt in 0..3 {
        assert_eq!(
            process(&mut processor, Queue::WeaponSave, REQUEST, attempt),
            Disposition::Retry {
                next_attempt: attempt + 1,
                error: "database unavailable"
            }
        );
    }
    assert_eq!(
        process(&mut processor, Queue::WeaponSave, REQUEST, 3),
        Disposition::Ack
    );
    assert_eq!(
        processor.calls,
        [
            "rollback",
            "rollback",
            "rollback",
            "rollback",
            "dead letter",
            "alert"
        ]
    );
}

#[test]
fn an_unconfirmed_dead_letter_does_not_ack_the_original() {
    let mut processor = FakeProcessor {
        fail_commit: true,
        fail_dead_letter: true,
        ..Default::default()
    };
    assert_eq!(
        process(&mut processor, Queue::WeaponSave, REQUEST, 3),
        Disposition::DeadLetterUnavailable("DLQ unavailable")
    );
    assert_eq!(processor.calls, ["rollback", "dead letter", "alert"]);
}

#[test]
fn a_permanent_business_failure_replies_and_does_not_block_the_next_message() {
    let mut processor = FakeProcessor {
        permanent_failure: true,
        ..Default::default()
    };
    assert_eq!(
        process(&mut processor, Queue::PeopleInsert, REQUEST, 0),
        Disposition::Ack
    );
    processor.permanent_failure = false;
    assert_eq!(
        process(
            &mut processor,
            Queue::PeopleInsert,
            br#"{"requestId":"next"}"#,
            0
        ),
        Disposition::Ack
    );
    assert_eq!(
        processor.calls,
        [
            "commit",
            "failed reply",
            "publish",
            "confirmed",
            "commit",
            "publish",
            "confirmed"
        ]
    );
}

#[test]
fn every_read_queue_bypasses_the_durable_store_even_on_retry() {
    let mut processor = FakeProcessor::default();
    let read_names = Queue::ALL
        .into_iter()
        .filter(|queue| queue.is_read_only())
        .map(Queue::name)
        .collect::<Vec<_>>();
    assert_eq!(
        read_names,
        [
            "people-get-all",
            "people-get-by-name",
            "people-get-names",
            "people-batch-damage",
            "damage-calculation",
            "weapon-get-all",
            "weapon-get-by-name",
            "weapon-get-by-owner",
            "weapon-exists"
        ]
    );
    for queue in Queue::ALL.into_iter().filter(|queue| queue.is_read_only()) {
        assert_eq!(process(&mut processor, queue, REQUEST, 1), Disposition::Ack);
    }
    assert!(processor.saved.is_empty());
    assert_eq!(processor.calls, ["read", "publish", "confirmed"].repeat(9));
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
