use lapin::{options::*, types::FieldTable, Connection, ConnectionProperties};
use std::time::{Duration, Instant};
use ty_multiverse_consumer::{
    delivery::Queue,
    rabbitmq::{Publisher, Subscription, TransportError, DEAD_LETTER_QUEUE},
};

/// Run against a disposable RabbitMQ vhost. This declares business-named queues.
#[tokio::test]
#[ignore = "requires a disposable RabbitMQ server"]
async fn confirms_routes_delays_cancels_and_requeues() {
    let uri = std::env::var("CONSUMER_TEST_AMQP_URL").expect("disposable RabbitMQ URL required");
    let connection = Connection::connect(&uri, ConnectionProperties::default())
        .await
        .unwrap();
    let admin = connection.create_channel().await.unwrap();
    let queue = Queue::PeopleInsert;
    for name in [queue.name(), "async-result"] {
        admin
            .queue_declare(name, QueueDeclareOptions::default(), FieldTable::default())
            .await
            .unwrap();
    }
    admin
        .exchange_declare(
            "tymb-exchange",
            lapin::ExchangeKind::Direct,
            ExchangeDeclareOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    admin
        .queue_bind(
            "async-result",
            "tymb-exchange",
            "async.result",
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    let publisher = Publisher::open(&connection, &[queue]).await.unwrap();
    let mut subscription = Subscription::open(&connection, queue).await.unwrap();
    subscription.cancel().await.unwrap();

    let body = br#"{"requestId":"isolated-test"}"#;
    let started = Instant::now();
    publisher.retry(queue, body, 1).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(admin
        .basic_get(queue.name(), BasicGetOptions::default())
        .await
        .unwrap()
        .is_none());
    subscription.resume().await.unwrap();
    let delivery = tokio::time::timeout(Duration::from_secs(8), subscription.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(started.elapsed() >= Duration::from_secs(5));
    assert_eq!(delivery.data, body);
    assert_eq!(
        ty_multiverse_consumer::rabbitmq::retry_attempt(&delivery.properties).unwrap(),
        1
    );

    subscription.cancel().await.unwrap();
    let counts = admin
        .queue_declare(
            queue.name(),
            QueueDeclareOptions {
                passive: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .unwrap();
    assert_eq!(counts.consumer_count(), 0);
    assert_eq!(counts.message_count(), 0); // still unacked
    delivery
        .nack(BasicNackOptions {
            requeue: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let redelivered = admin
        .basic_get(queue.name(), BasicGetOptions::default())
        .await
        .unwrap()
        .unwrap();
    assert!(redelivered.delivery.redelivered);
    publisher.reply(body).await.unwrap();
    assert!(admin
        .basic_get("async-result", BasicGetOptions { no_ack: true })
        .await
        .unwrap()
        .is_some());
    publisher.dead_letter(queue, body, 3).await.unwrap();
    assert!(admin
        .basic_get(DEAD_LETTER_QUEUE, BasicGetOptions { no_ack: true })
        .await
        .unwrap()
        .is_some());
    redelivered
        .delivery
        .ack(BasicAckOptions::default())
        .await
        .unwrap();

    admin
        .queue_unbind(
            "async-result",
            "tymb-exchange",
            "async.result",
            FieldTable::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        publisher.reply(body).await,
        Err(TransportError::Unconfirmed)
    ));
    admin
        .exchange_declare(
            "tymb-event-exchange",
            lapin::ExchangeKind::Topic,
            ExchangeDeclareOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    admin
        .queue_declare(
            "fixture-events",
            QueueDeclareOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    admin
        .queue_bind(
            "fixture-events",
            "tymb-event-exchange",
            "event.people.insert.succeeded",
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    publisher
        .event("fixture-event", "people.insert.succeeded", body)
        .await
        .unwrap();
    let event = admin
        .basic_get("fixture-events", BasicGetOptions { no_ack: true })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.delivery.data, body);
    assert_eq!(
        event
            .delivery
            .properties
            .message_id()
            .as_ref()
            .unwrap()
            .as_str(),
        "fixture-event"
    );
    subscription.close().await.unwrap();
}
