//! Keeps a conversation at a size the model still handles well. A model may accept far
//! more than that, but tends to overlook what is in the middle of a long context.

use crate::chat::Message;

/// More than this is seldom needed, and models get less reliable long before their maximum.
const HIGHEST_DEFAULT: usize = 100_000;
pub const ASSUMED_CONTEXT_SIZE: usize = 128_000;
/// Low for English, which has about four, so that the estimate is rather too high.
const CHARS_PER_TOKEN: usize = 3;
const TOKENS_PER_IMAGE: usize = 1_500;

/// The size, in tokens, above which the earlier part of a conversation is summarized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextLimit {
    tokens: usize,
    calibrated: bool,
}

impl ContextLimit {
    pub fn default_for(context_size: Option<usize>) -> Self {
        Self {
            tokens: (context_size.unwrap_or(ASSUMED_CONTEXT_SIZE) / 2).min(HIGHEST_DEFAULT),
            calibrated: false,
        }
    }

    pub fn calibrated(tokens: usize, context_size: Option<usize>) -> Self {
        Self {
            tokens: context_size.map_or(tokens, |size| tokens.min(highest_useful(size))),
            calibrated: true,
        }
    }

    /// Lower than during a run, because a summary does the least harm when no work is going on.
    pub fn between_runs(self) -> usize {
        self.tokens / 5 * 4
    }

    pub fn during_a_run(self) -> usize {
        self.tokens
    }

    /// What to tell the user about a limit that was not measured.
    pub fn caveat(self, model: &str) -> Option<String> {
        (!self.calibrated).then(|| {
            format!(
                "conversations are summarized above {} tokens, a default that is not calibrated \
                 for {model} (ragent --calibrate measures it)",
                self.tokens
            )
        })
    }
}

/// Leaves room for a reply and for tool results that arrive before the next check.
pub fn highest_useful(context_size: usize) -> usize {
    context_size / 5 * 4
}

/// The size of the first messages of a conversation as the server reported it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Measured {
    tokens: usize,
    messages: usize,
}

impl Measured {
    pub fn new(tokens: usize, messages: usize) -> Self {
        Self { tokens, messages }
    }

    /// The size of the conversation, with an estimate for the messages added since.
    pub fn size(self, messages: &[Message]) -> usize {
        let added = messages.get(self.messages..).unwrap_or_default();
        self.tokens + added.iter().map(estimate).sum::<usize>()
    }

    /// Notes that this text is no longer part of the message at this position.
    pub fn forget(&mut self, position: usize, text: &str) {
        if position < self.messages {
            self.tokens = self.tokens.saturating_sub(tokens_in(text));
        }
    }
}

fn estimate(message: &Message) -> usize {
    match message {
        Message::System { content } | Message::User { content } => tokens_in(content),
        Message::Assistant {
            content,
            reasoning_content,
            tool_calls,
        } => {
            let texts = content.iter().chain(reasoning_content);
            let calls = tool_calls
                .iter()
                .flat_map(|call| [&call.function.name, &call.function.arguments]);
            texts.chain(calls).map(|text| tokens_in(text)).sum()
        }
        Message::Tool { content, .. } => {
            tokens_in(&content.text) + content.images.len() * TOKENS_PER_IMAGE
        }
    }
}

fn tokens_in(text: &str) -> usize {
    text.chars().count().div_ceil(CHARS_PER_TOKEN)
}

fn position_of_last_request(messages: &[Message]) -> Option<usize> {
    messages
        .iter()
        .rposition(|message| matches!(message, Message::User { .. }))
}

/// Finds where the latest steps start that fit in this many tokens, but at least one step,
/// so that a tool call is never separated from its result. The part to keep starts with a
/// message of the model. Returns `None` if there is nothing before it to summarize.
pub fn start_of_kept_part(messages: &[Message], tokens: usize) -> Option<usize> {
    let request = position_of_last_request(messages)?;
    let mut kept_from = None;
    let mut size = 0;
    for (position, message) in messages.iter().enumerate().skip(request + 1).rev() {
        size += estimate(message);
        if kept_from.is_some() && size > tokens {
            break;
        }
        if matches!(message, Message::Assistant { .. }) {
            kept_from = Some(position);
        }
    }
    // Before the first request there are only the instructions.
    kept_from.filter(|&position| position > request + 1 || request > 1)
}

/// Leaves the instructions, the user's last request and the messages from `kept_from` on.
/// The summary goes in the first of those: as a message of its own it could break the order
/// that some models insist on, and as an instruction it would give too much weight to
/// what came from tools. Returns by how many positions the kept messages moved.
pub fn replace_earlier_part(
    messages: &mut Vec<Message>,
    kept_from: usize,
    summary: &str,
    earlier_requests: &mut Vec<String>,
) -> usize {
    let Some(request) = position_of_last_request(messages) else {
        return 0;
    };
    let mut kept = messages.split_off(kept_from);
    let last_request = messages.swap_remove(request);
    earlier_requests.extend(messages.drain(1..).filter_map(|message| match message {
        Message::User { content } => Some(content),
        _ => None,
    }));
    if let Some(Message::Assistant { content, .. }) = kept.first_mut() {
        let note = note(summary, earlier_requests);
        *content = Some(match content.take() {
            Some(content) => format!("{note}\n\n{content}"),
            None => note,
        });
    }
    messages.push(last_request);
    let removed = kept_from - messages.len();
    messages.append(&mut kept);
    removed
}

fn note(summary: &str, earlier_requests: &[String]) -> String {
    let mut note =
        "[Start of my summary of the earlier conversation, which is no longer shown]\n".to_string();
    if !earlier_requests.is_empty() {
        note.push_str("What the user said before their last message, word for word:\n");
        for request in earlier_requests {
            let quoted: Vec<String> = request.lines().map(|line| format!("> {line}")).collect();
            note.push_str(&quoted.join("\n"));
            note.push_str("\n\n");
        }
    }
    note.push_str(summary);
    note.push_str("\n[End of my summary]");
    note
}
