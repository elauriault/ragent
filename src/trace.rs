use std::time::Instant;

use reqwest::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};

use crate::terminal::visible;

/// How much of the exchange with the model to show.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Verbosity {
    Quiet,
    /// What is new in each request and reply, written to be read.
    Conversation,
    /// Every request and reply in full, as JSON.
    Raw,
}

const MAX_RESULT_CHARS: usize = 400;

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
        let body = json!(body);
        let messages = body["messages"].as_array().map_or(&[][..], Vec::as_slice);
        let total = messages.len();
        let new = messages.get(self.messages_shown..).unwrap_or_default();
        let title = format!(
            "request {}: {total} messages, {} new",
            self.requests,
            new.len()
        );
        match self.verbosity {
            Verbosity::Raw => show(&format!("{title}, to {url}"), &format!("{body:#}")),
            _ => show(&title, &tell_request(&body, messages, new)),
        }
        self.messages_shown = total;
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
                match self.verbosity {
                    Verbosity::Raw => format!("{json:#}"),
                    _ if status.is_success() => tell_reply(&json),
                    _ => format!("Error: {json}"),
                }
            }
            Err(_) => format!("Error: {body}"),
        };
        show(&title, &body);
    }

    /// Notes that only this many messages are left in the conversation.
    pub fn truncate(&mut self, messages: usize) {
        self.messages_shown = self.messages_shown.min(messages);
    }
}

/// Leaves out the model's own messages, which were shown as replies.
fn tell_request(body: &Value, messages: &[Value], new: &[Value]) -> String {
    let mut lines = Vec::new();
    for message in new {
        let content = message["content"].as_str().unwrap_or_default();
        match message["role"].as_str() {
            Some("system") => {
                let length = content.chars().count();
                lines.push(format!(
                    "Instructions: {length} characters (-vv shows them)"
                ));
                let tools = names(&body["tools"]);
                if !tools.is_empty() {
                    lines.push(format!("Tools: {}", tools.join(", ")));
                }
            }
            Some("user") => lines.push(format!("You: {content}")),
            Some("tool") => {
                let tool = called_tool(messages, &message["tool_call_id"]);
                lines.push(format!("Result of {tool}: {}", shorten(content)));
            }
            _ => {}
        }
    }
    lines.join("\n")
}

/// Leaves out the answer and any comment on a tool call, because the user sees those anyway.
fn tell_reply(reply: &Value) -> String {
    let message = &reply["choices"][0]["message"];
    let mut lines = Vec::new();
    // Servers disagree on the name of this field, which is not part of the original API.
    let thoughts = message["reasoning_content"]
        .as_str()
        .or(message["reasoning"].as_str())
        .unwrap_or_default()
        .trim();
    if !thoughts.is_empty() {
        lines.push(format!("Thinking: {thoughts}"));
    }
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        let function = &call["function"];
        lines.push(format!(
            "Model calls {} {}",
            function["name"].as_str().unwrap_or_default(),
            function["arguments"].as_str().unwrap_or_default()
        ));
    }
    if message["tool_calls"].as_array().is_none_or(Vec::is_empty) {
        lines.push("Model answers".to_string());
    }
    lines.join("\n")
}

fn names(tools: &Value) -> Vec<&str> {
    tools
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect()
}

fn called_tool<'a>(messages: &'a [Value], id: &Value) -> &'a str {
    messages
        .iter()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .find(|call| call["id"] == *id)
        .and_then(|call| call["function"]["name"].as_str())
        .unwrap_or("a tool")
}

fn shorten(text: &str) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match words.char_indices().nth(MAX_RESULT_CHARS) {
        Some((end, _)) => {
            let length = text.chars().count();
            format!("{}... ({length} characters in total)", &words[..end])
        }
        None => words,
    }
}

fn show(title: &str, body: &str) {
    eprintln!("\n--- {}\n{}", visible(title), visible(body));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_only_long_results() {
        assert_eq!(shorten("31.5 C\n\n(ok)"), "31.5 C (ok)");

        let long = "é ".repeat(MAX_RESULT_CHARS);
        let shortened = shorten(&long);

        assert!(shortened.starts_with("é é"));
        assert!(shortened.ends_with("... (800 characters in total)"));
        assert_eq!(shortened.matches('é').count(), MAX_RESULT_CHARS / 2);
    }
}
