use crate::delivery::{Queue, RETRY_DELAYS_SECS};
use futures_lite::StreamExt;
use lapin::{
    message::Delivery,
    options::*,
    publisher_confirm::Confirmation,
    types::{AMQPValue, FieldTable},
    BasicProperties, Channel, Connection, Consumer,
};
use std::{error::Error, fmt};

pub const DEAD_LETTER_QUEUE: &str = "ty-consumer-rs.dead-letter";
const ATTEMPT_HEADER: &str = "x-ty-consumer-attempt";

#[derive(Debug)]
pub enum TransportError {
    Broker(lapin::Error),
    Unconfirmed,
    ConfirmTimeout,
    InvalidAttempt,
}

impl From<lapin::Error> for TransportError {
    fn from(error: lapin::Error) -> Self {
        Self::Broker(error)
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Broker(error) => write!(f, "{error}"),
            Self::Unconfirmed => f.write_str("mandatory publish was not confirmed and routed"),
            Self::ConfirmTimeout => f.write_str("publisher confirm timed out"),
            Self::InvalidAttempt => f.write_str("invalid Consumer retry attempt"),
        }
    }
}

impl Error for TransportError {}

fn retry_queue(queue: Queue, attempt: u16) -> Result<String, TransportError> {
    let index = attempt
        .checked_sub(1)
        .ok_or(TransportError::InvalidAttempt)?;
    let delay = RETRY_DELAYS_SECS
        .get(usize::from(index))
        .ok_or(TransportError::InvalidAttempt)?;
    Ok(format!("ty-consumer-rs.retry.{}.{delay}s", queue.name()))
}

pub fn retry_attempt(properties: &BasicProperties) -> Result<u16, TransportError> {
    match properties
        .headers()
        .as_ref()
        .and_then(|headers| headers.inner().get(ATTEMPT_HEADER))
    {
        None => Ok(0),
        Some(AMQPValue::ShortUInt(value))
            if (1..=RETRY_DELAYS_SECS.len() as u16).contains(value) =>
        {
            Ok(*value)
        }
        _ => Err(TransportError::InvalidAttempt),
    }
}

pub struct Publisher {
    channel: Channel,
}

impl Publisher {
    pub async fn open(connection: &Connection, queues: &[Queue]) -> Result<Self, TransportError> {
        let channel = connection.create_channel().await?;
        channel
            .confirm_select(ConfirmSelectOptions::default())
            .await?;
        let durable = QueueDeclareOptions {
            durable: true,
            ..Default::default()
        };
        channel
            .queue_declare(DEAD_LETTER_QUEUE, durable, FieldTable::default())
            .await?;
        for &queue in queues.iter().filter(|queue| !queue.is_read_only()) {
            for (index, delay) in RETRY_DELAYS_SECS.into_iter().enumerate() {
                let name = retry_queue(queue, index as u16 + 1)?;
                let mut arguments = FieldTable::default();
                arguments.insert(
                    "x-queue-type".into(),
                    AMQPValue::LongString("quorum".into()),
                );
                arguments.insert(
                    "x-dead-letter-strategy".into(),
                    AMQPValue::LongString("at-least-once".into()),
                );
                arguments.insert(
                    "x-overflow".into(),
                    AMQPValue::LongString("reject-publish".into()),
                );
                arguments.insert(
                    "x-message-ttl".into(),
                    AMQPValue::LongUInt((delay * 1_000) as u32),
                );
                arguments.insert(
                    "x-dead-letter-exchange".into(),
                    AMQPValue::LongString("".into()),
                );
                arguments.insert(
                    "x-dead-letter-routing-key".into(),
                    AMQPValue::LongString(queue.name().into()),
                );
                channel.queue_declare(&name, durable, arguments).await?;
            }
        }
        Ok(Self { channel })
    }

    pub async fn reply(&self, body: &[u8]) -> Result<(), TransportError> {
        self.publish("tymb-exchange", "async.result", body, FieldTable::default())
            .await
    }

    pub async fn event(
        &self,
        event_id: &str,
        event_type: &str,
        body: &[u8],
    ) -> Result<(), TransportError> {
        let route = format!("event.{event_type}");
        let properties = BasicProperties::default()
            .with_message_id(event_id.into())
            .with_content_encoding("UTF-8".into());
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.publish_with_properties("tymb-event-exchange", &route, body, properties),
        )
        .await
        .map_err(|_| TransportError::ConfirmTimeout)?
    }

    pub async fn retry(
        &self,
        queue: Queue,
        body: &[u8],
        attempt: u16,
    ) -> Result<(), TransportError> {
        if queue.is_read_only() {
            return Err(TransportError::InvalidAttempt);
        }
        let mut headers = FieldTable::default();
        headers.insert(ATTEMPT_HEADER.into(), AMQPValue::ShortUInt(attempt));
        self.publish("", &retry_queue(queue, attempt)?, body, headers)
            .await
    }

    pub async fn dead_letter(
        &self,
        queue: Queue,
        body: &[u8],
        attempt: u16,
    ) -> Result<(), TransportError> {
        if queue.is_read_only() {
            return Err(TransportError::InvalidAttempt);
        }
        let mut headers = FieldTable::default();
        headers.insert(ATTEMPT_HEADER.into(), AMQPValue::ShortUInt(attempt));
        headers.insert(
            "x-ty-consumer-source-queue".into(),
            AMQPValue::LongString(queue.name().into()),
        );
        self.publish("", DEAD_LETTER_QUEUE, body, headers).await
    }

    async fn publish(
        &self,
        exchange: &str,
        route: &str,
        body: &[u8],
        headers: FieldTable,
    ) -> Result<(), TransportError> {
        self.publish_with_properties(
            exchange,
            route,
            body,
            BasicProperties::default().with_headers(headers),
        )
        .await
    }

    async fn publish_with_properties(
        &self,
        exchange: &str,
        route: &str,
        body: &[u8],
        properties: BasicProperties,
    ) -> Result<(), TransportError> {
        let confirm = self
            .channel
            .basic_publish(
                exchange,
                route,
                BasicPublishOptions {
                    mandatory: true,
                    ..Default::default()
                },
                body,
                properties
                    .with_delivery_mode(2)
                    .with_content_type("application/json".into()),
            )
            .await?
            .await?;
        match confirm {
            Confirmation::Ack(None) => Ok(()),
            _ => Err(TransportError::Unconfirmed),
        }
    }
}

pub struct Subscription {
    channel: Channel,
    queue: Queue,
    consumer: Option<Consumer>,
}

impl Subscription {
    pub async fn open(connection: &Connection, queue: Queue) -> Result<Self, TransportError> {
        let channel = connection.create_channel().await?;
        channel
            .basic_qos(queue.prefetch(), BasicQosOptions::default())
            .await?;
        let mut subscription = Self {
            channel,
            queue,
            consumer: None,
        };
        subscription.resume().await?;
        Ok(subscription)
    }

    pub async fn next(&mut self) -> Option<lapin::Result<Delivery>> {
        self.consumer.as_mut()?.next().await
    }

    pub async fn cancel(&mut self) -> Result<(), TransportError> {
        if let Some(consumer) = &self.consumer {
            self.channel
                .basic_cancel(consumer.tag().as_str(), BasicCancelOptions::default())
                .await?;
            self.consumer = None;
        }
        Ok(())
    }

    pub async fn resume(&mut self) -> Result<(), TransportError> {
        if self.consumer.is_none() {
            self.consumer = Some(
                self.channel
                    .basic_consume(
                        self.queue.name(),
                        "",
                        BasicConsumeOptions::default(),
                        FieldTable::default(),
                    )
                    .await?,
            );
        }
        Ok(())
    }

    /// Return any delivery still unacknowledged when the channel closes.
    pub async fn close(self) -> Result<(), TransportError> {
        self.channel.close(200, "Consumer stopped").await?;
        Ok(())
    }
}
