//! Operational alerts for exhausted retries. Metadata only (queue, request ID,
//! attempt): message payloads can hold personal data and never leave the cluster.
//! Same Bot API call as maya-sawa `telegram_notify.py`: POST `sendMessage` with
//! `chat_id`, `text`, `disable_web_page_preview`.
use crate::delivery::Queue;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

pub const DEDUPE_WINDOW: Duration = Duration::from_secs(3600);

pub struct Alerter {
    target: Option<Target>,
    client: reqwest::Client,
    sent: Mutex<HashMap<String, Instant>>,
}

struct Target {
    url: String,
    chat_id: String,
}

impl Alerter {
    /// A no-op alerter unless both the bot token and the chat ID are non-empty.
    pub fn new(bot_token: Option<String>, chat_id: Option<String>) -> Self {
        Self::with_api_base("https://api.telegram.org", bot_token, chat_id)
    }

    pub fn with_api_base(api_base: &str, bot_token: Option<String>, chat_id: Option<String>) -> Self {
        let token = bot_token.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty());
        let chat_id = chat_id.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty());
        let target = token.zip(chat_id).map(|(token, chat_id)| Target {
            url: format!("{api_base}/bot{token}/sendMessage"),
            chat_id,
        });
        Self {
            target,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("static HTTP client configuration"),
            sent: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.target.is_some()
    }

    /// At most one alert per request ID per hour; also forgets entries older than the window.
    pub fn should_send(&self, request_id: &str, now: Instant) -> bool {
        let mut sent = self.sent.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        sent.retain(|_, at| now.saturating_duration_since(*at) < DEDUPE_WINDOW);
        if sent.contains_key(request_id) {
            return false;
        }
        sent.insert(request_id.to_owned(), now);
        true
    }

    pub fn text(queue: Queue, request_id: &str, attempt: u16) -> String {
        format!(
            "[ty-multiverse-consumer] retries exhausted, moved to dead-letter\nqueue: {}\nrequestId: {request_id}\nattempt: {attempt}",
            queue.name()
        )
    }

    /// Send (deduplicated) and report whether a request was made. Errors are logged, never raised.
    pub async fn alert(&self, queue: Queue, request_id: &str, attempt: u16) -> bool {
        let Some(target) = &self.target else {
            return false;
        };
        if !self.should_send(request_id, Instant::now()) {
            return false;
        }
        let body = serde_json::json!({
            "chat_id": target.chat_id,
            "text": Self::text(queue, request_id, attempt),
            "disable_web_page_preview": true,
        });
        match self.client.post(&target.url).json(&body).send().await {
            Ok(response) if response.status().is_success() => {}
            Ok(response) => eprintln!("telegram alert rejected: HTTP {}", response.status()),
            // reqwest errors can include the URL, which holds the bot token.
            Err(_) => eprintln!("telegram alert failed: request error"),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupes_per_request_id_for_one_hour() {
        let alerter = Alerter::new(Some("t".into()), Some("c".into()));
        let start = Instant::now();
        assert!(alerter.should_send("r1", start));
        assert!(!alerter.should_send("r1", start + Duration::from_secs(3599)));
        assert!(alerter.should_send("r2", start + Duration::from_secs(10)));
        assert!(alerter.should_send("r1", start + DEDUPE_WINDOW));
    }

    #[test]
    fn text_has_metadata_only() {
        let text = Alerter::text(Queue::WeaponSave, "req-1", 3);
        assert!(text.contains("queue: weapon-save"));
        assert!(text.contains("requestId: req-1"));
        assert!(text.contains("attempt: 3"));
    }

    #[tokio::test]
    async fn unconfigured_is_a_no_op() {
        for alerter in [
            Alerter::new(None, None),
            Alerter::new(Some("token".into()), Some("  ".into())),
            Alerter::new(Some("".into()), Some("chat".into())),
        ] {
            assert!(!alerter.is_configured());
            assert!(!alerter.alert(Queue::WeaponSave, "r", 3).await);
        }
    }

    #[tokio::test]
    async fn posts_send_message_once_per_request() {
        use std::sync::{Arc, Mutex as StdMutex};
        let seen: Arc<StdMutex<Vec<(String, serde_json::Value)>>> = Arc::default();
        let record = seen.clone();
        let app = axum::Router::new().route(
            "/{*path}",
            axum::routing::post(move |uri: axum::http::Uri, axum::Json(body): axum::Json<serde_json::Value>| {
                let record = record.clone();
                async move {
                    record.lock().unwrap().push((uri.path().to_owned(), body));
                    "{\"ok\":true}"
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let alerter = Alerter::with_api_base(&base, Some("TOKEN".into()), Some("42".into()));
        assert!(alerter.alert(Queue::PeopleInsert, "dup", 3).await);
        assert!(!alerter.alert(Queue::PeopleInsert, "dup", 3).await);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "/botTOKEN/sendMessage");
        assert_eq!(seen[0].1["chat_id"], "42");
        assert_eq!(seen[0].1["disable_web_page_preview"], true);
        assert!(seen[0].1["text"].as_str().unwrap().contains("people-insert"));
    }
}
