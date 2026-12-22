//! Error types. Messages are shown to the model / user, so they are short,
//! actionable and never contain request query strings or credentials.

use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("invalid argument: {0}")]
    Validation(String),
    #[error("{service} rate limit reached ({detail}). {advice}")]
    RateLimited {
        service: String,
        detail: String,
        advice: String,
        retry_after: Option<Duration>,
    },
    #[error("upstream request to {service} failed: {message}")]
    Upstream { service: String, message: String },
    #[error("{service} returned an unexpected response: {message}")]
    Decode { service: String, message: String },
    #[error("local storage error: {0}")]
    Storage(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("internal error: {0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, AppError>;

impl AppError {
    pub fn validation(message: impl Into<String>) -> Self {
        Self::Validation(message.into())
    }

    pub fn upstream(service: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Upstream {
            service: service.into(),
            message: message.into(),
        }
    }

    pub fn decode(service: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Decode {
            service: service.into(),
            message: message.into(),
        }
    }

    /// Compact, model-safe message. Keeps query strings out of transport errors.
    pub fn safe_message(err: &reqwest::Error) -> String {
        if err.is_timeout() {
            return "request timed out".into();
        }
        if err.is_connect() {
            return "could not connect".into();
        }
        if let Some(status) = err.status() {
            return format!("HTTP {}", status.as_u16());
        }
        if err.is_decode() {
            return "response body could not be decoded".into();
        }
        let mut text = err.to_string();
        if let Some(pos) = text.find("https://").or_else(|| text.find("http://")) {
            text.truncate(pos);
        }
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.chars().count() > 160 {
            format!("{}…", text.chars().take(159).collect::<String>())
        } else if text.is_empty() {
            "transport error".into()
        } else {
            text
        }
    }
}

impl From<rusqlite::Error> for AppError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Storage(err.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        Self::Storage(format!("JSON error: {err}"))
    }
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        Self::Storage(err.to_string())
    }
}
