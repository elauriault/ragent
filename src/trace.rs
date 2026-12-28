use std::time::Instant;

use reqwest::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};

use crate::terminal::visible;

/// How much of the exchange with the model to show.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verbosity {
    Quiet,
    /// The first request in full, then only the messages that are new.
    NewMessages,
    /// Every request in full.
    WholeContext,
}

/// Shows on standard error what is exchanged with the model.
pub struct Trace {
    verbosity: Verbosity,
    requests: usize,
    messages_shown: usize,
    sent_at: Instant,
}

impl Trace {
    pub fn new(verbosity: Verbosity) -> Self {
        Self {
            verbosity,
            requests: 0,
            messages_shown: 0,
            sent_at: Instant::now(),
        }
    }

    pub fn request(&mut self, url: &str, body: &impl Serialize) {
        if self.verbosity == Verbosity::Quiet {
            return;
        }
        self.requests += 1;
        self.sent_at = Instant::now();
        let mut body = json!(body);
        let messages = body["messages"].as_array().map_or(&[][..], Vec::as_slice);
        let total = messages.len();
        let new = messages.get(self.messages_shown..).unwrap_or_default();
        let title = format!(
            "request {}: {total} messages, {} new, to {url}",
            self.requests,
            new.len()
        );
        if self.messages_shown > 0 && self.verbosity < Verbosity::WholeContext {
            body = json!({ "messages": new });
        }
        self.messages_shown = total;
        show(&title, &format!("{body:#}"));
    }

    pub fn reply(&self, status: StatusCode, body: &str) {
        if self.verbosity == Verbosity::Quiet {
            return;
        }
        let seconds = self.sent_at.elapsed().as_secs_f32();
        let mut title = format!("reply {}: {status} after {seconds:.1}s", self.requests);
        let body = match serde_json::from_str::<Value>(body) {
            Ok(json) => {
                let tokens = |kind| json["usage"][kind].as_u64();
                if let (Some(context), Some(reply)) =
                    (tokens("prompt_tokens"), tokens("completion_tokens"))
                {
                    title.push_str(&format!(", context {context} tokens, reply {reply} tokens"));
                }
                format!("{json:#}")
            }
            Err(_) => body.to_string(),
        };
        show(&title, &body);
    }

    /// Notes that only this many messages are left in the conversation.
    pub fn truncate(&mut self, messages: usize) {
        self.messages_shown = self.messages_shown.min(messages);
    }
}

fn show(title: &str, body: &str) {
    eprintln!("\n--- {}\n{}", visible(title), visible(body));
}
