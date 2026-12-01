use crate::AsyncRequest;
use serde_json::Value;
use std::time::Duration;

pub(crate) const RETRY_DELAYS_SECS: [u64; 3] = [5, 15, 45];
pub const HEALTH_PROBE_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Queue {
    PeopleGetAll,
    PeopleGetByName,
    PeopleGetNames,
    PeopleInsert,
    PeopleInsertMultiple,
    PeopleUpdate,
    PeopleDeleteAll,
    PeopleBatchDamage,
    DamageCalculation,
    WeaponGetAll,
    WeaponGetByName,
    WeaponGetByOwner,
    WeaponExists,
    WeaponSave,
    WeaponDelete,
    WeaponDeleteAll,
}

impl Queue {
    pub const ALL: [Self; 16] = [
        Self::PeopleGetAll,
        Self::PeopleGetByName,
        Self::PeopleGetNames,
        Self::PeopleInsert,
        Self::PeopleInsertMultiple,
        Self::PeopleUpdate,
        Self::PeopleDeleteAll,
        Self::PeopleBatchDamage,
        Self::DamageCalculation,
        Self::WeaponGetAll,
        Self::WeaponGetByName,
        Self::WeaponGetByOwner,
        Self::WeaponExists,
        Self::WeaponSave,
        Self::WeaponDelete,
        Self::WeaponDeleteAll,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::PeopleGetAll => "people-get-all",
            Self::PeopleGetByName => "people-get-by-name",
            Self::PeopleGetNames => "people-get-names",
            Self::PeopleInsert => "people-insert",
            Self::PeopleInsertMultiple => "people-insert-multiple",
            Self::PeopleUpdate => "people-update",
            Self::PeopleDeleteAll => "people-delete-all",
            Self::PeopleBatchDamage => "people-batch-damage",
            Self::DamageCalculation => "damage-calculation",
            Self::WeaponGetAll => "weapon-get-all",
            Self::WeaponGetByName => "weapon-get-by-name",
            Self::WeaponGetByOwner => "weapon-get-by-owner",
            Self::WeaponExists => "weapon-exists",
            Self::WeaponSave => "weapon-save",
            Self::WeaponDelete => "weapon-delete",
            Self::WeaponDeleteAll => "weapon-delete-all",
        }
    }

    pub fn prefetch(self) -> u16 {
        match self {
            Self::DamageCalculation => 5,
            Self::PeopleInsertMultiple
            | Self::PeopleDeleteAll
            | Self::WeaponSave
            | Self::WeaponDelete
            | Self::WeaponDeleteAll => 1,
            _ => 2,
        }
    }

    pub fn is_read_only(self) -> bool {
        match self {
            Self::PeopleGetAll
            | Self::PeopleGetByName
            | Self::PeopleGetNames
            | Self::PeopleBatchDamage
            | Self::DamageCalculation
            | Self::WeaponGetAll
            | Self::WeaponGetByName
            | Self::WeaponGetByOwner
            | Self::WeaponExists => true,
            Self::PeopleInsert
            | Self::PeopleInsertMultiple
            | Self::PeopleUpdate
            | Self::PeopleDeleteAll
            | Self::WeaponSave
            | Self::WeaponDelete
            | Self::WeaponDeleteAll => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum StoredReply {
    Completed(Value),
    Failed(String),
}

#[derive(Debug, Eq, PartialEq)]
pub enum Disposition<E> {
    Ack,
    RejectMalformed,
    Retry {
        next_attempt: u16,
        delay: Duration,
        error: E,
    },
    HoldUnacked,
    HoldReadFailure {
        request_id: String,
    },
    DeadLetterUnavailable(E),
}

pub enum ExecutionError<E> {
    Dependency(E),
    Message(E),
}

pub trait Processor {
    type Error;

    /// Execute a read without consulting or writing the durable dedupe store.
    fn execute_read(
        &mut self,
        queue: Queue,
        request: &AsyncRequest,
    ) -> Result<StoredReply, ExecutionError<Self::Error>>;

    /// Save the reply, mutation and outbox event atomically for a write.
    /// An existing (queue, request ID) must replay the saved result.
    /// Both execution methods return permanent business errors as
    /// `Ok(StoredReply::Failed(...))`. Connection or shared service failures
    /// are dependency errors. Only isolated, retryable message failures are message errors.
    fn execute_or_replay(
        &mut self,
        queue: Queue,
        request: &AsyncRequest,
    ) -> Result<StoredReply, ExecutionError<Self::Error>>;

    /// Return success only after RabbitMQ confirms a routed reply.
    fn publish_confirmed(
        &mut self,
        request_id: &str,
        reply: StoredReply,
    ) -> Result<(), Self::Error>;

    /// Confirm a durable and routed dead-letter publish before settling the original.
    fn dead_letter_confirmed(
        &mut self,
        queue: Queue,
        body: &[u8],
        attempt: u16,
    ) -> Result<(), Self::Error>;

    /// Emit an operational alert using metadata only, with no message payload.
    fn alert_exhausted(&mut self, queue: Queue, request_id: &str, attempt: u16);
}

/// Shared across the consumer's subscriptions. The transport must stop pulling
/// while open and use monotonic elapsed time for both processing and probes.
#[derive(Default)]
pub struct CircuitBreaker {
    next_probe: Option<Duration>,
}

impl CircuitBreaker {
    pub fn can_take_delivery(&self) -> bool {
        self.next_probe.is_none()
    }

    /// The probe must check both database and broker readiness.
    pub fn poll_health(&mut self, now: Duration, probe: impl FnOnce() -> bool) {
        if self.next_probe.is_some_and(|due| now >= due) {
            self.next_probe = (!probe()).then(|| now.saturating_add(HEALTH_PROBE_INTERVAL));
        }
    }

    /// Open the circuit: stop taking deliveries and probe again after the interval.
    pub fn open(&mut self, now: Duration) {
        if self.next_probe.is_none() {
            self.next_probe = Some(now.saturating_add(HEALTH_PROBE_INTERVAL));
        }
    }

    /// True while the circuit is open and a probe is due, so the runtime only
    /// runs the (async) DB and broker checks when `poll_health` will use them.
    pub fn probe_due(&self, now: Duration) -> bool {
        self.next_probe.is_some_and(|due| now >= due)
    }

    /// Resume a parked read by publishing its failure, without querying again.
    pub fn resume_read_failure<P: Processor>(
        &mut self,
        processor: &mut P,
        request_id: String,
        now: Duration,
    ) -> Disposition<P::Error> {
        if self.can_take_delivery() {
            return self.publish_read(processor, request_id, read_failure(), now);
        }
        Disposition::HoldReadFailure { request_id }
    }

    fn publish_read<P: Processor>(
        &mut self,
        processor: &mut P,
        request_id: String,
        reply: StoredReply,
        now: Duration,
    ) -> Disposition<P::Error> {
        if processor.publish_confirmed(&request_id, reply).is_ok() {
            return Disposition::Ack;
        }
        self.open(now);
        Disposition::HoldReadFailure { request_id }
    }

    /// The transport preserves the attempt counter while the circuit is open.
    /// Only Retry schedules a delayed republish and increments that counter.
    pub fn process<P: Processor>(
        &mut self,
        processor: &mut P,
        queue: Queue,
        body: &[u8],
        attempt: u16,
        now: Duration,
    ) -> Disposition<P::Error> {
        if !self.can_take_delivery() {
            return Disposition::HoldUnacked;
        }
        let request: AsyncRequest = match serde_json::from_slice::<AsyncRequest>(body) {
            Ok(request) if !request.request_id.trim().is_empty() => request,
            // A malformed read has no usable correlation ID and must not use a DLX.
            _ if queue.is_read_only() => return Disposition::Ack,
            _ => return Disposition::RejectMalformed,
        };

        if queue.is_read_only() {
            let reply = match processor.execute_read(queue, &request) {
                Ok(reply) => reply,
                Err(ExecutionError::Message(_)) => read_failure(),
                Err(ExecutionError::Dependency(_)) => {
                    self.open(now);
                    read_failure()
                }
            };
            return self.publish_read(processor, request.request_id, reply, now);
        }

        match processor.execute_or_replay(queue, &request) {
            Ok(reply) => {
                if processor
                    .publish_confirmed(&request.request_id, reply)
                    .is_ok()
                {
                    return Disposition::Ack;
                }
                self.open(now);
                Disposition::HoldUnacked
            }
            Err(ExecutionError::Dependency(_)) => {
                self.open(now);
                Disposition::HoldUnacked
            }
            Err(ExecutionError::Message(error)) => {
                if let Some(seconds) = RETRY_DELAYS_SECS.get(usize::from(attempt)) {
                    return Disposition::Retry {
                        next_attempt: attempt + 1,
                        delay: Duration::from_secs(*seconds),
                        error,
                    };
                }
                let result = processor.dead_letter_confirmed(queue, body, attempt);
                processor.alert_exhausted(queue, &request.request_id, attempt);
                match result {
                    Ok(()) => Disposition::Ack,
                    Err(error) => {
                        self.open(now);
                        Disposition::DeadLetterUnavailable(error)
                    }
                }
            }
        }
    }
}

fn read_failure() -> StoredReply {
    StoredReply::Failed("Read request could not be completed".to_owned())
}
