use serde_json::json;
use std::collections::HashMap;
use std::time::Duration;
use ty_multiverse_consumer::delivery::{
    CircuitBreaker, Disposition, ExecutionError, Processor, Queue, StoredReply,
};
use ty_multiverse_consumer::AsyncRequest;

#[derive(Default)]
struct FakeProcessor {
    calls: Vec<&'static str>,
    saved: HashMap<(Queue, String), StoredReply>,
    fail_commit: bool,
    dependency_down: bool,
    fail_publish: bool,
    fail_dead_letter: bool,
    permanent_failure: bool,
}

impl Processor for FakeProcessor {
    type Error = &'static str;

    fn execute_read(
        &mut self,
        _: Queue,
        _: &AsyncRequest,
    ) -> Result<StoredReply, ExecutionError<Self::Error>> {
        self.calls.push("read");
        if self.dependency_down {
            return Err(ExecutionError::Dependency("database unavailable"));
        }
        Ok(StoredReply::Completed(json!([])))
    }

    fn execute_or_replay(
        &mut self,
        queue: Queue,
        request: &AsyncRequest,
    ) -> Result<StoredReply, ExecutionError<Self::Error>> {
        if self.dependency_down {
            self.calls.push("dependency unavailable");
            return Err(ExecutionError::Dependency("database unavailable"));
        }
        if self.fail_commit {
            self.calls.push("rollback");
            return Err(ExecutionError::Message("isolated write conflict"));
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

fn process(
    processor: &mut FakeProcessor,
    queue: Queue,
    body: &[u8],
    attempt: u16,
) -> Disposition<&'static str> {
    CircuitBreaker::default().process(processor, queue, body, attempt, Duration::ZERO)
}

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
    let mut breaker = CircuitBreaker::default();
    let mut processor = FakeProcessor {
        fail_publish: true,
        ..Default::default()
    };
    assert_eq!(
        breaker.process(
            &mut processor,
            Queue::PeopleInsert,
            REQUEST,
            0,
            Duration::ZERO
        ),
        Disposition::HoldUnacked
    );
    processor.fail_publish = false;
    assert_eq!(
        breaker.process(
            &mut processor,
            Queue::PeopleInsert,
            REQUEST,
            0,
            Duration::ZERO
        ),
        Disposition::HoldUnacked
    );
    let recovered = Duration::from_secs(5);
    breaker.poll_health(recovered, || true);
    assert_eq!(
        breaker.process(&mut processor, Queue::PeopleInsert, REQUEST, 0, recovered),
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
fn isolated_write_failures_back_off_before_dead_letter_and_alert() {
    let mut processor = FakeProcessor {
        fail_commit: true,
        ..Default::default()
    };
    for attempt in 0..3 {
        assert_eq!(
            process(&mut processor, Queue::WeaponSave, REQUEST, attempt),
            Disposition::Retry {
                next_attempt: attempt + 1,
                delay: Duration::from_secs([5, 15, 45][usize::from(attempt)]),
                error: "isolated write conflict"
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

#[test]
fn twenty_minute_database_outage_neither_retries_nor_dead_letters() {
    use std::time::Duration;
    use ty_multiverse_consumer::delivery::CircuitBreaker;

    let mut breaker = CircuitBreaker::default();
    let mut processor = FakeProcessor {
        dependency_down: true,
        ..Default::default()
    };
    let attempt = 2;
    assert_eq!(
        breaker.process(
            &mut processor,
            Queue::WeaponSave,
            REQUEST,
            attempt,
            Duration::ZERO
        ),
        Disposition::HoldUnacked
    );
    assert!(!breaker.can_take_delivery());
    let mut probes = 0;
    for second in 1..1200 {
        let now = Duration::from_secs(second);
        breaker.poll_health(now, || {
            probes += 1;
            false
        });
        assert!(!breaker.can_take_delivery());
        assert_eq!(
            breaker.process(&mut processor, Queue::WeaponSave, REQUEST, attempt, now),
            Disposition::HoldUnacked
        );
    }
    assert_eq!(probes, 239);
    assert_eq!(processor.calls, ["dependency unavailable"]);
    processor.dependency_down = false;
    let recovered = Duration::from_secs(1200);
    breaker.poll_health(recovered, || true);
    assert!(breaker.can_take_delivery());
    assert_eq!(
        breaker.process(
            &mut processor,
            Queue::WeaponSave,
            REQUEST,
            attempt,
            recovered
        ),
        Disposition::Ack
    );
    assert_eq!(
        processor.calls,
        ["dependency unavailable", "commit", "publish", "confirmed"]
    );
}

#[test]
fn a_malformed_read_is_discarded_without_using_the_dead_letter_route() {
    let mut processor = FakeProcessor::default();
    assert_eq!(
        process(&mut processor, Queue::PeopleGetAll, b"not json", 0),
        Disposition::Ack
    );
    assert!(processor.calls.is_empty());
}

#[test]
fn failed_reads_reply_and_ack_without_retry_or_dead_letter() {
    use std::time::Duration;
    use ty_multiverse_consumer::delivery::CircuitBreaker;

    let mut breaker = CircuitBreaker::default();
    let mut processor = FakeProcessor {
        dependency_down: true,
        ..Default::default()
    };
    assert_eq!(
        breaker.process(
            &mut processor,
            Queue::PeopleGetAll,
            REQUEST,
            3,
            Duration::ZERO
        ),
        Disposition::Ack
    );
    assert!(!breaker.can_take_delivery());
    assert_eq!(
        processor.calls,
        ["read", "failed reply", "publish", "confirmed"]
    );
}

#[test]
fn a_read_that_cannot_reply_is_held_then_sends_only_a_failure_after_recovery() {
    let mut breaker = CircuitBreaker::default();
    let mut processor = FakeProcessor {
        fail_publish: true,
        ..Default::default()
    };
    let disposition = breaker.process(
        &mut processor,
        Queue::PeopleGetAll,
        REQUEST,
        3,
        Duration::ZERO,
    );
    let Disposition::HoldReadFailure { request_id } = disposition else {
        panic!("expected a parked read");
    };
    assert!(!breaker.can_take_delivery());
    let recovered = Duration::from_secs(5);
    processor.fail_publish = false;
    breaker.poll_health(recovered, || true);
    assert_eq!(
        breaker.resume_read_failure(&mut processor, request_id, recovered),
        Disposition::Ack
    );
    assert_eq!(
        processor.calls,
        ["read", "publish", "failed reply", "publish", "confirmed"]
    );
}
