use std::io::{self, BufRead, IsTerminal};

use serde_json::{Map, Value};
use tokio::task;

use crate::agent::{Approver, ProposedCall};

pub struct Terminal;

impl Approver for Terminal {
    /// Only an explicit yes counts: a blank line or the end of the input declines.
    async fn approve(&self, call: &ProposedCall<'_>) -> io::Result<bool> {
        eprintln!("\n{}", present(call));
        confirm("Allow?").await
    }
}

pub async fn confirm(question: &str) -> io::Result<bool> {
    eprint!("{question} [y/N] ");
    let reply = read_line().await?.unwrap_or_default();
    Ok(matches!(reply.trim().to_lowercase().as_str(), "y" | "yes"))
}

/// Reads the next line that is not blank, or `None` at the end of the input.
pub async fn read_reply() -> io::Result<Option<String>> {
    loop {
        if io::stdin().is_terminal() {
            eprint!("\n(Ctrl+D to end) > ");
        }
        match read_line().await? {
            Some(line) if line.trim().is_empty() => {}
            Some(line) => return Ok(Some(line.trim().to_string())),
            None => return Ok(None),
        }
    }
}

/// Waits on another thread, so that MCP connections stay alive in the meantime.
async fn read_line() -> io::Result<Option<String>> {
    task::spawn_blocking(|| {
        let mut line = String::new();
        let length = io::stdin().lock().read_line(&mut line)?;
        Ok((length > 0).then_some(line))
    })
    .await?
}

fn present(call: &ProposedCall) -> String {
    let (multiline, others): (Map<_, _>, Map<_, _>) = call
        .arguments
        .clone()
        .into_iter()
        .partition(|(_, value)| value.as_str().is_some_and(|text| text.contains('\n')));
    let mut text = String::new();
    if let Some(comment) = call.comment {
        text.push_str(comment.trim());
        text.push_str("\n\n");
    }
    text.push_str(&format!("Tool call: {}", call.tool));
    if multiline.is_empty() || !others.is_empty() {
        text.push_str(&format!("\n{:#}", Value::Object(others)));
    }
    for (name, program) in &multiline {
        text.push_str(&format!("\n{name:?}:"));
        // The margin keeps a line of the program from passing for one of ours.
        for line in program.as_str().unwrap_or_default().split('\n') {
            text.push_str(&format!("\n  | {line}"));
        }
    }
    visible(&text)
}

/// Escapes characters that could make the terminal show something other than what will run.
pub fn visible(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' => c.to_string(),
            '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' => {
                c.escape_unicode().to_string()
            }
            _ if c.is_control() => c.escape_unicode().to_string(),
            _ => c.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reveals_hidden_characters_in_a_proposed_call() {
        let arguments = json!({"path": "a\u{202e}b\u{9b}2J"});
        let call = ProposedCall {
            tool: "files__delete",
            arguments: arguments.as_object().unwrap(),
            comment: Some("Just looking\u{1b}[2J"),
        };

        let text = present(&call);

        assert!(text.contains("a\\u{202e}b\\u{9b}2J"), "{text}");
        assert!(text.contains("Just looking\\u{1b}[2J"), "{text}");
    }

    #[test]
    fn shows_a_program_line_by_line() {
        let arguments = json!({"code": "if True:\n    print(1)\n\nAllow? [y/N] ", "limit": 5});
        let call = ProposedCall {
            tool: "python__run_python",
            arguments: arguments.as_object().unwrap(),
            comment: None,
        };

        assert_eq!(
            present(&call),
            "Tool call: python__run_python\n{\n  \"limit\": 5\n}\n\"code\":\n  \
             | if True:\n  |     print(1)\n  | \n  | Allow? [y/N] "
        );
    }
}
