use crate::AsyncRequest;
use serde_json::Value;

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
    Requeue(E),
    PauseUnacked(E),
}

pub trait Processor {
    type Error;

    /// Save the reply, mutation and outbox event atomically for a write.
    /// An existing (queue, request ID) must replay the saved result.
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
}

/// Determine settlement without acknowledging an uncommitted mutation or an
/// unconfirmed reply. The transport owns the AMQP settlement and backoff.
pub fn process<P: Processor>(
    processor: &mut P,
    queue: Queue,
    body: &[u8],
    redelivered: bool,
) -> Disposition<P::Error> {
    let request: AsyncRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => return Disposition::RejectMalformed,
    };
    if request.request_id.trim().is_empty() {
        return Disposition::RejectMalformed;
    }

    match processor
        .execute_or_replay(queue, &request)
        .and_then(|reply| processor.publish_confirmed(&request.request_id, reply))
    {
        Ok(()) => Disposition::Ack,
        // Keep repeated infrastructure failures unsettled so the adapter can
        // stop accepting work and back off without losing the delivery.
        Err(error) if redelivered => Disposition::PauseUnacked(error),
        Err(error) => Disposition::Requeue(error),
    }
}
