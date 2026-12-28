use std::time::Instant;

use reqwest::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};

use crate::terminal::visible;

/// Shows on standard error what is exchanged with the model, if enabled.
pub struct Trace {
    enabled: bool,
    requests: usize,
    messages_shown: usize,
    sent_at: Instant,
}

impl Trace {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            requests: 0,
            messages_shown: 0,
            sent_at: Instant::now(),
        }
    }

    /// Shows the first request in full. Later ones repeat it, so only new messages are shown.
    pub fn request(&mut self, url: &str, body: &impl Serialize) {
        if !self.enabled {
            return;
        }
        self.requests += 1;
        self.sent_at = Instant::now();
        let mut body = json!(body);
        let mut note = String::new();
        if let Some(messages) = body["messages"].as_array() {
            let total = messages.len();
            if self.messages_shown > 0 {
                let new = messages.iter().skip(self.messages_shown);
                note = format!(" (after {} messages already shown)", self.messages_shown);
                body = json!({ "messages": new.collect::<Vec<_>>() });
            }
            self.messages_shown = total;
        }
        show(
            &format!("request {} to {url}{note}", self.requests),
            &format!("{body:#}"),
        );
    }

    pub fn reply(&self, status: StatusCode, body: &str) {
        if !self.enabled {
            return;
        }
        let seconds = self.sent_at.elapsed().as_secs_f32();
        let body = match serde_json::from_str::<Value>(body) {
            Ok(json) => format!("{json:#}"),
            Err(_) => body.to_string(),
        };
        show(
            &format!("reply {} after {seconds:.1}s: {status}", self.requests),
            &body,
        );
    }

    /// Notes that only this many messages are left in the conversation.
    pub fn truncate(&mut self, messages: usize) {
        self.messages_shown = self.messages_shown.min(messages);
    }
}

fn show(title: &str, body: &str) {
    eprintln!("\n--- debug: {}\n{}", visible(title), visible(body));
}
