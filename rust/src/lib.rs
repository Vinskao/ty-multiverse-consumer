use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod config;
pub mod delivery;
pub mod handlers;
pub mod postgres;
pub mod rabbitmq;
pub mod runtime;
pub mod telegram;
pub mod topology;
pub mod writes;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AsyncRequest {
    pub request_id: String,
    pub endpoint: Option<String>,
    pub method: Option<String>,
    pub payload: Option<Value>,
    pub timestamp: Option<i64>,
    pub source: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AsyncResult<'a> {
    request_id: &'a str,
    status: &'static str,
    data: Value,
    error: Option<&'a str>,
    timestamp: &'a str,
    source: &'static str,
}

impl<'a> AsyncResult<'a> {
    pub fn completed(request_id: &'a str, data: Value, timestamp: &'a str) -> Self {
        Self {
            request_id,
            status: "completed",
            data,
            error: None,
            timestamp,
            source: "consumer",
        }
    }

    pub fn failed(request_id: &'a str, error: &'a str, timestamp: &'a str) -> Self {
        Self {
            request_id,
            status: "failed",
            data: Value::Null,
            error: Some(error),
            timestamp,
            source: "consumer",
        }
    }
}
