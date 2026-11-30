use crate::AsyncRequest;
use serde_json::Value;

pub const MAX_INFRASTRUCTURE_RETRIES: u16 = 3;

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

#[derive(Clone, Debug, PartialEq)]
pub enum StoredReply {
    Completed(Value),
    Failed(String),
}

#[derive(Debug, Eq, PartialEq)]
pub enum Disposition<E> {
    Ack,
    RejectMalformed,
    Retry { next_attempt: u16, error: E },
    DeadLetterUnavailable(E),
}

pub trait Processor {
    type Error;

    /// Execute a read without consulting or writing the durable dedupe store.
    fn execute_read(
        &mut self,
        queue: Queue,
        request: &AsyncRequest,
    ) -> Result<StoredReply, Self::Error>;

    /// Save the reply, mutation and outbox event atomically for a write.
    /// An existing (queue, request ID) must replay the saved result.
    /// Both execution methods return permanent business errors as
    /// `Ok(StoredReply::Failed(...))` and transient infrastructure errors as `Err`.
    fn execute_or_replay(
        &mut self,
        queue: Queue,
        request: &AsyncRequest,
    ) -> Result<StoredReply, Self::Error>;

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

/// Determine settlement without acknowledging an uncommitted mutation or an
/// unconfirmed reply. The transport persists the retry counter with the delivery.
/// Attempt zero is the initial delivery. Retry is a delayed, confirmed republish
/// with the supplied counter, followed by settling the original.
pub fn process<P: Processor>(
    processor: &mut P,
    queue: Queue,
    body: &[u8],
    attempt: u16,
) -> Disposition<P::Error> {
    let request: AsyncRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => return Disposition::RejectMalformed,
    };
    if request.request_id.trim().is_empty() {
        return Disposition::RejectMalformed;
    }

    let reply = if queue.is_read_only() {
        processor.execute_read(queue, &request)
    } else {
        processor.execute_or_replay(queue, &request)
    };
    match reply.and_then(|reply| processor.publish_confirmed(&request.request_id, reply)) {
        Ok(()) => Disposition::Ack,
        Err(error) if attempt < MAX_INFRASTRUCTURE_RETRIES => Disposition::Retry {
            next_attempt: attempt + 1,
            error,
        },
        Err(_) => {
            let result = processor.dead_letter_confirmed(queue, body, attempt);
            processor.alert_exhausted(queue, &request.request_id, attempt);
            match result {
                Ok(()) => Disposition::Ack,
                Err(error) => Disposition::DeadLetterUnavailable(error),
            }
        }
    }
}
