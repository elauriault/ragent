//! Puts a streamed reply back together. Streaming is only a way to keep the connection
//! busy: a proxy in between may give up on a server that stays silent while it thinks.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StreamError {
    #[error("the reply is not a valid chat completion")]
    Invalid(#[from] serde_json::Error),
    #[error("the server reported an error: {0}")]
    Reported(Value),
    #[error("the reply ended early")]
    Interrupted,
}

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<Value>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    // Servers disagree on the name of this field, which is not part of the original API.
    reasoning_content: Option<String>,
    reasoning: Option<String>,
    tool_calls: Option<Vec<CallPiece>>,
}

#[derive(Deserialize)]
struct CallPiece {
    index: usize,
    id: Option<String>,
    #[serde(default)]
    function: FunctionPiece,
}

#[derive(Default, Deserialize)]
struct FunctionPiece {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Default)]
struct Call {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

/// Turns the events of a stream into the body of the same reply sent in one piece.
pub fn assemble(events: &str) -> Result<Value, StreamError> {
    let mut content = None;
    let mut reasoning = None;
    let mut calls = BTreeMap::<usize, Call>::new();
    let mut finish_reason = None;
    let mut usage = None;
    let mut done = false;

    let data = events.lines().filter_map(|line| line.strip_prefix("data:"));
    for data in data.map(str::trim) {
        if data == "[DONE]" {
            done = true;
            break;
        }
        let chunk: Chunk = serde_json::from_str(data)?;
        if let Some(error) = chunk.error {
            return Err(StreamError::Reported(error));
        }
        usage = chunk.usage.or(usage);
        for choice in chunk.choices {
            append(&mut content, choice.delta.content);
            append(
                &mut reasoning,
                choice.delta.reasoning_content.or(choice.delta.reasoning),
            );
            for piece in choice.delta.tool_calls.into_iter().flatten() {
                let call = calls.entry(piece.index).or_default();
                call.id = call.id.take().or(piece.id);
                call.name = call.name.take().or(piece.function.name);
                call.arguments
                    .push_str(&piece.function.arguments.unwrap_or_default());
            }
            finish_reason = choice.finish_reason.or(finish_reason);
        }
    }
    // Not every server sends the final marker.
    if !done && finish_reason.is_none() {
        return Err(StreamError::Interrupted);
    }

    let calls: Vec<Value> = calls
        .into_values()
        .map(|call| {
            json!({
                "id": call.id,
                "type": "function",
                "function": {"name": call.name, "arguments": call.arguments}
            })
        })
        .collect();
    Ok(json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "reasoning_content": reasoning,
                "content": content,
                "tool_calls": calls
            },
            "finish_reason": finish_reason
        }],
        "usage": usage
    }))
}

fn append(text: &mut Option<String>, piece: Option<String>) {
    if let Some(piece) = piece {
        text.get_or_insert_default().push_str(&piece);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_reasoning_under_either_name_or_both() {
        for delta in [
            r#"{"reasoning":"Hm"}"#,
            r#"{"reasoning_content":"Hm"}"#,
            r#"{"reasoning":"Hm","reasoning_content":"Hm"}"#,
        ] {
            let events = format!("data: {{\"choices\":[{{\"delta\":{delta}}}]}}\n\ndata: [DONE]\n");

            let reply = assemble(&events).unwrap();

            assert_eq!(reply["choices"][0]["message"]["reasoning_content"], "Hm");
        }
    }
}
