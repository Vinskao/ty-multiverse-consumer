//! Broker topology, identical to what the Java consumer declares in
//! `RabbitMQConfig` and `EventRabbitMQConfig`. RabbitMQ rejects a redeclare
//! whose durability or arguments differ (PRECONDITION_FAILED), so the queue
//! arguments and their AMQP types mirror Spring AMQP exactly: durable,
//! non-exclusive, non-auto-delete, `x-message-ttl` as a signed 32-bit int.
use lapin::{
    options::{ExchangeDeclareOptions, QueueBindOptions, QueueDeclareOptions},
    types::{AMQPValue, FieldTable},
    Channel, ExchangeKind,
};

pub const MAIN_EXCHANGE: &str = "tymb-exchange";
pub const ASYNC_RESULT_QUEUE: &str = "async-result";
pub const EVENT_EXCHANGE: &str = "tymb-event-exchange";
pub const EVENT_STREAM: &str = "tymb-events";
/// Java `.withArgument("x-message-ttl", 300000)` (an Integer, AMQP type `I`).
pub const MESSAGE_TTL_MS: i32 = 300_000;

/// (queue, routing key on `tymb-exchange`) for every queue Java declares, including the
/// ones without a listener, so a fresh broker gets the same shape either way.
pub const JAVA_QUEUES: [(&str, &str); 21] = [
    ("people-insert", "people.insert"),
    ("people-update", "people.update"),
    ("people-insert-multiple", "people.insert.multiple"),
    ("people-get-all", "people.get.all"),
    ("people-get-by-name", "people.get.by.name"),
    ("people-get-names", "people.get.names"),
    ("people-delete", "people.delete"),
    ("people-delete-all", "people.delete.all"),
    // damage-calculation stays declared so the broker keeps the shape Java created, but nothing publishes to it and
    // nothing subscribes (the Rust consumer dropped it 2026-12-01: sendDamageCalculationRequest has no caller).
    ("damage-calculation", "people.damage.calculation"),
    ("people-batch-damage", "people.batch.damage"),
    ("async-result", "async.result"),
    ("weapon-get-all", "weapon.get.all"),
    ("weapon-get-by-name", "weapon.get.by.name"),
    ("weapon-get-by-owner", "weapon.get.by.owner"),
    ("weapon-save", "weapon.save"),
    ("weapon-insert-multiple", "weapon.insert.multiple"),
    ("weapon-delete", "weapon.delete"),
    ("weapon-delete-all", "weapon.delete.all"),
    ("weapon-exists", "weapon.exists"),
    ("weapon-update-attributes", "weapon.update.attributes"),
    ("weapon-update-base-damage", "weapon.update.base.damage"),
];

pub fn business_queue_arguments() -> FieldTable {
    let mut arguments = FieldTable::default();
    arguments.insert("x-message-ttl".into(), AMQPValue::LongInt(MESSAGE_TTL_MS));
    arguments
}

fn durable_exchange() -> ExchangeDeclareOptions {
    ExchangeDeclareOptions {
        durable: true,
        ..Default::default()
    }
}

/// Declare the Java request/reply topology (idempotent against the existing broker).
pub async fn declare(channel: &Channel, business_events: bool) -> Result<(), lapin::Error> {
    // Java also declares the unused people-response / weapon-response direct exchanges.
    for exchange in [MAIN_EXCHANGE, "people-response", "weapon-response"] {
        channel
            .exchange_declare(exchange, ExchangeKind::Direct, durable_exchange(), FieldTable::default())
            .await?;
    }
    let durable = QueueDeclareOptions {
        durable: true,
        ..Default::default()
    };
    for (queue, route) in JAVA_QUEUES {
        channel.queue_declare(queue, durable, business_queue_arguments()).await?;
        channel
            .queue_bind(queue, MAIN_EXCHANGE, route, QueueBindOptions::default(), FieldTable::default())
            .await?;
    }
    if business_events {
        channel
            .exchange_declare(EVENT_EXCHANGE, ExchangeKind::Topic, durable_exchange(), FieldTable::default())
            .await?;
        let mut stream = FieldTable::default();
        stream.insert("x-queue-type".into(), AMQPValue::LongString("stream".into()));
        stream.insert("x-max-age".into(), AMQPValue::LongString("30D".into()));
        // Java long 10_737_418_240L: AMQP type `l`.
        stream.insert("x-max-length-bytes".into(), AMQPValue::LongLongInt(10_737_418_240));
        channel.queue_declare(EVENT_STREAM, durable, stream).await?;
        channel
            .queue_bind(EVENT_STREAM, EVENT_EXCHANGE, "event.#", QueueBindOptions::default(), FieldTable::default())
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::Queue;

    #[test]
    fn every_consumed_queue_is_declared_like_java() {
        for queue in Queue::ALL {
            assert!(JAVA_QUEUES.iter().any(|(name, _)| *name == queue.name()), "{}", queue.name());
        }
        assert_eq!(
            business_queue_arguments().inner().get("x-message-ttl"),
            Some(&AMQPValue::LongInt(300_000))
        );
    }
}
