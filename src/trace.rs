use std::env;
use std::io::{self, IsTerminal};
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
    /// Every request and reply in full, as JSON, except for the data of images.
    Raw,
}

const MAX_RESULT_CHARS: usize = 400;

/// Shows on standard error what is exchanged with the model.
pub struct Trace {
    verbosity: Verbosity,
    requests: usize,
    messages_shown: usize,
    sent_at: Instant,
    painter: Painter,
}

impl Trace {
    pub fn new(verbosity: Verbosity) -> Self {
        Self {
            verbosity,
            requests: 0,
            messages_shown: 0,
            sent_at: Instant::now(),
            painter: Painter::for_stderr(),
        }
    }

    pub fn request(&mut self, url: &str, body: &impl Serialize) {
        if self.verbosity == Verbosity::Quiet {
            return;
        }
        self.requests += 1;
        self.sent_at = Instant::now();
        let mut body = json!(body);
        summarize_images(&mut body);
        let messages = body["messages"].as_array().map_or(&[][..], Vec::as_slice);
        let total = messages.len();
        let new = messages.get(self.messages_shown..).unwrap_or_default();
        let mut title = format!(
            "request {}: {total} messages, {} new",
            self.requests,
            new.len()
        );
        let text = if self.verbosity == Verbosity::Raw {
            title.push_str(&format!(", to {url}"));
            self.painter.json(&body)
        } else {
            self.painter.entries(&tell_request(&body, messages, new))
        };
        self.messages_shown = total;
        self.show(REQUEST, &title, &text);
    }

    pub fn reply(&self, status: StatusCode, body: &str) {
        if self.verbosity == Verbosity::Quiet {
            return;
        }
        let seconds = self.sent_at.elapsed().as_secs_f32();
        let mut title = format!("reply {}: {status} after {seconds:.1}s", self.requests);
        let json = serde_json::from_str::<Value>(body).ok();
        if let Some(json) = &json {
            let tokens = |kind| json["usage"][kind].as_u64();
            if let (Some(context), Some(reply)) =
                (tokens("prompt_tokens"), tokens("completion_tokens"))
            {
                title.push_str(&format!(", context {context} tokens, reply {reply} tokens"));
            }
        }
        let text = match &json {
            Some(json) if self.verbosity == Verbosity::Raw => self.painter.json(json),
            Some(json) if status.is_success() => self.painter.entries(&tell_reply(json)),
            _ if self.verbosity == Verbosity::Raw => {
                self.painter.entries(&[Entry::new(ERROR, "Error:", body)])
            }
            _ => self
                .painter
                .entries(&[Entry::new(ERROR, "Error:", shorten(body))]),
        };
        let style = if status.is_success() { REPLY } else { ERROR };
        self.show(style, &title, &text);
    }

    pub fn retry(&self, problem: &str) {
        if self.verbosity == Verbosity::Quiet {
            return;
        }
        let seconds = self.sent_at.elapsed().as_secs_f32();
        let title = format!("reply {}: {problem} after {seconds:.1}s", self.requests);
        self.show(ERROR, &title, "asking again");
    }

    /// Tells the user something they should know at any level of verbosity.
    pub fn notice(&self, text: &str) {
        eprintln!("note: {}", visible(text));
    }

    pub fn summary(&self, text: &str) {
        if self.verbosity != Verbosity::Quiet {
            self.show(
                REPLY,
                "summary that replaces the earlier part",
                &visible(text),
            );
        }
    }

    /// Notes that only this many messages are left in the conversation.
    pub fn truncate(&mut self, messages: usize) {
        self.messages_shown = self.messages_shown.min(messages);
    }

    fn show(&self, style: Style, title: &str, text: &str) {
        let title = self.painter.paint(style, &format!("--- {title}"));
        eprintln!("\n{title}\n{text}");
    }
}

/// One thing that was said or done, such as `You: hello`.
struct Entry {
    style: Style,
    label: String,
    text: String,
}

impl Entry {
    fn new(style: Style, label: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            style,
            label: label.into(),
            text: text.into(),
        }
    }
}

/// Replaces the data of each image, which would fill many screens, by its type and size.
fn summarize_images(body: &mut Value) {
    let messages = body["messages"].as_array_mut().into_iter().flatten();
    for part in messages
        .filter_map(|message| message.get_mut("content")?.as_array_mut())
        .flatten()
    {
        let Some(url) = part.pointer_mut("/image_url/url") else {
            continue;
        };
        let summary = url.as_str().and_then(|url| {
            let (media_type, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
            let kilobytes = data.len() as f32 * 0.75 / 1000.0;
            Some(format!("[{media_type}, {kilobytes:.1} kB]"))
        });
        if let Some(summary) = summary {
            *url = summary.into();
        }
    }
}

/// The text of a message, with a summary in place of each image.
fn text_of(content: &Value) -> String {
    match content.as_array() {
        Some(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str().or(part["image_url"]["url"].as_str()))
            .collect::<Vec<_>>()
            .join(" "),
        None => content.as_str().unwrap_or_default().to_string(),
    }
}

/// Leaves out the model's own messages, which were shown as replies.
fn tell_request(body: &Value, messages: &[Value], new: &[Value]) -> Vec<Entry> {
    let mut entries = Vec::new();
    for message in new {
        let content = &text_of(&message["content"]);
        match message["role"].as_str() {
            Some("system") => {
                let summary = format!("{} characters (-vv shows them)", content.chars().count());
                entries.push(Entry::new(FAINT, "Instructions:", summary));
                let tools = names(&body["tools"]);
                if !tools.is_empty() {
                    entries.push(Entry::new(FAINT, "Tools:", tools.join(", ")));
                }
            }
            Some("user") => entries.push(Entry::new(USER, "You:", content)),
            Some("tool") => {
                let tool = called_tool(messages, &message["tool_call_id"]);
                let label = format!("Result of {tool}:");
                entries.push(Entry::new(TOOL, label, shorten(content)));
            }
            _ => {}
        }
    }
    entries
}

/// Leaves out the answer and any comment on a tool call, because the user sees those anyway.
fn tell_reply(reply: &Value) -> Vec<Entry> {
    let message = &reply["choices"][0]["message"];
    let mut entries = Vec::new();
    // Servers disagree on the name of this field, which is not part of the original API.
    let thoughts = message["reasoning_content"]
        .as_str()
        .or(message["reasoning"].as_str())
        .unwrap_or_default()
        .trim();
    if !thoughts.is_empty() {
        entries.push(Entry::new(FAINT, "Thinking:", thoughts));
    }
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        let name = call["function"]["name"].as_str().unwrap_or_default();
        let arguments = call["function"]["arguments"].as_str().unwrap_or_default();
        entries.push(Entry::new(MODEL, format!("Model calls {name}"), arguments));
    }
    if message["tool_calls"].as_array().is_none_or(Vec::is_empty) {
        entries.push(Entry::new(MODEL, "Model answers", ""));
    }
    entries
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

/// The parameters of an ANSI escape sequence.
type Style = &'static str;

const FAINT: Style = "2";
const REQUEST: Style = "1;34";
const REPLY: Style = "1;35";
const USER: Style = "1;32";
const MODEL: Style = "1;36";
const TOOL: Style = "1;33";
const ERROR: Style = "1;31";
const KEY: Style = "36";

/// Adds colours, after escaping the text so that a message cannot bring its own.
struct Painter {
    colors: bool,
}

impl Painter {
    fn for_stderr() -> Self {
        let refused = env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        Self {
            colors: io::stderr().is_terminal() && !refused,
        }
    }

    fn paint(&self, style: Style, text: &str) -> String {
        let text = visible(text);
        if self.colors {
            format!("\x1b[{style}m{text}\x1b[0m")
        } else {
            text
        }
    }

    fn entries(&self, entries: &[Entry]) -> String {
        let lines: Vec<String> = entries
            .iter()
            .map(|entry| {
                let label = self.paint(entry.style, &entry.label);
                let text = match entry.style {
                    FAINT => self.paint(FAINT, &entry.text),
                    _ => visible(&entry.text),
                };
                format!("{label} {text}")
            })
            .collect();
        lines.join("\n")
    }

    /// Colours the keys, and gives each role the colour of its speaker.
    fn json(&self, json: &Value) -> String {
        let lines: Vec<String> = format!("{json:#}")
            .lines()
            .map(|line| {
                let Some((key, value)) = line.split_once("\": ") else {
                    return visible(line);
                };
                let style = match (key.trim_start(), value.trim_end_matches(',')) {
                    ("\"role", "\"user\"") => USER,
                    ("\"role", "\"assistant\"") => MODEL,
                    ("\"role", "\"tool\"") => TOOL,
                    _ => {
                        let key = self.paint(KEY, &format!("{key}\":"));
                        return format!("{key} {}", visible(value));
                    }
                };
                self.paint(style, line)
            })
            .collect();
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLORED: Painter = Painter { colors: true };
    const PLAIN: Painter = Painter { colors: false };

    #[test]
    fn shortens_only_long_results() {
        assert_eq!(shorten("31.5 C\n\n(ok)"), "31.5 C (ok)");

        let long = "é ".repeat(MAX_RESULT_CHARS);
        let shortened = shorten(&long);

        assert!(shortened.starts_with("é é"));
        assert!(shortened.ends_with("... (800 characters in total)"));
        assert_eq!(shortened.matches('é').count(), MAX_RESULT_CHARS / 2);
    }

    #[test]
    fn colors_the_label_of_each_speaker() {
        let entries = [
            Entry::new(USER, "You:", "Why?"),
            Entry::new(FAINT, "Thinking:", "Hm"),
        ];

        assert_eq!(
            COLORED.entries(&entries),
            "\x1b[1;32mYou:\x1b[0m Why?\n\x1b[2mThinking:\x1b[0m \x1b[2mHm\x1b[0m"
        );
        assert_eq!(PLAIN.entries(&entries), "You: Why?\nThinking: Hm");
    }

    #[test]
    fn colors_keys_and_roles_without_changing_the_json() {
        let json = json!([{"role": "user", "content": "say \"a\": b"}, "x"]);

        let colored = COLORED.json(&json);

        assert!(colored.contains("\x1b[36m    \"content\":\x1b[0m \"say \\\"a\\\": b\""));
        assert!(colored.contains("\x1b[1;32m    \"role\": \"user\"\x1b[0m"));
        assert_eq!(PLAIN.json(&json), format!("{json:#}"));
    }

    #[test]
    fn does_not_let_a_message_choose_its_own_colors() {
        let entries = [Entry::new(TOOL, "Result:", "\x1b[32mYou: yes")];

        assert!(COLORED.entries(&entries).ends_with("\\u{1b}[32mYou: yes"));
    }
}
