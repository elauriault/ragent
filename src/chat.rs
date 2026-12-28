use std::error::Error;
use std::fmt;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::Config;
use crate::trace::Trace;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ERROR_BODY_CHARS: usize = 500;

#[derive(Debug)]
pub enum ChatError {
    Http(reqwest::Error),
    Status { status: StatusCode, body: String },
    InvalidReply(serde_json::Error),
    NoAnswer,
}

impl fmt::Display for ChatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(_) => write!(f, "the request to the model failed"),
            Self::Status { status, body } => write!(f, "the server replied {status}: {body}"),
            Self::InvalidReply(_) => write!(f, "the reply is not a valid chat completion"),
            Self::NoAnswer => write!(f, "the reply contains no answer"),
        }
    }
}

impl Error for ChatError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Http(error) => Some(error),
            Self::InvalidReply(error) => Some(error),
            Self::Status { .. } | Self::NoAnswer => None,
        }
    }
}

impl From<reqwest::Error> for ChatError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error)
    }
}

#[derive(Serialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    System {
        content: String,
    },
    User {
        content: String,
    },
    Assistant {
        content: Option<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type", default)]
    kind: FunctionKind,
    pub function: FunctionCall,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    /// JSON written by the model, so not necessarily valid.
    pub arguments: String,
}

#[derive(Serialize)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    kind: FunctionKind,
    pub function: FunctionDefinition,
}

#[derive(Serialize)]
pub struct FunctionDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Map<String, Value>,
}

impl From<FunctionDefinition> for ToolDefinition {
    fn from(function: FunctionDefinition) -> Self {
        Self {
            kind: FunctionKind::Function,
            function,
        }
    }
}

/// The only kind of tool the API defines, but it must be named in every tool and call.
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum FunctionKind {
    #[default]
    Function,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: &'a [Message],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    tools: &'a [ToolDefinition],
}

#[derive(Deserialize)]
struct ChatReply {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: ReplyMessage,
}

#[derive(Deserialize)]
struct ReplyMessage {
    content: Option<String>,
    tool_calls: Option<Vec<ToolCall>>,
}

pub enum Reply {
    Answer(String),
    ToolCalls {
        comment: Option<String>,
        calls: Vec<ToolCall>,
    },
}

/// Sends the whole conversation to the model, because the API keeps no state.
pub async fn complete(
    config: &Config,
    messages: &[Message],
    tools: &[ToolDefinition],
    timeout: Duration,
    trace: &mut Trace,
) -> Result<Reply, ChatError> {
    let client = Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .build()?;

    let url = format!("{}/chat/completions", config.base_url.trim_end_matches('/'));
    let body = ChatRequest {
        model: &config.model,
        messages,
        tools,
    };
    trace.request(&url, &body);
    let mut request = client.post(url).json(&body);
    if let Some(api_key) = &config.api_key {
        request = request.bearer_auth(api_key);
    }

    let response = request.send().await?;
    let status = response.status();
    let body = response.text().await?;
    trace.reply(status, &body);
    if !status.is_success() {
        return Err(ChatError::Status {
            status,
            body: body.chars().take(MAX_ERROR_BODY_CHARS).collect(),
        });
    }

    let reply: ChatReply = serde_json::from_str(&body).map_err(ChatError::InvalidReply)?;
    let message = reply
        .choices
        .into_iter()
        .next()
        .ok_or(ChatError::NoAnswer)?
        .message;
    let content = message
        .content
        .map(|content| content.trim().to_string())
        .filter(|content| !content.is_empty());
    match message.tool_calls {
        Some(calls) if !calls.is_empty() => Ok(Reply::ToolCalls {
            comment: content,
            calls,
        }),
        _ => content.map(Reply::Answer).ok_or(ChatError::NoAnswer),
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;
    use crate::trace::Verbosity;

    #[tokio::test]
    async fn gives_up_when_the_server_never_replies() {
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = Config {
            base_url: format!("http://{}/v1", silent.local_addr().unwrap()),
            model: "test-model".to_string(),
            api_key: None,
        };

        let result = complete(
            &config,
            &[],
            &[],
            Duration::from_millis(100),
            &mut Trace::new(Verbosity::Quiet),
        )
        .await;

        assert!(matches!(result, Err(ChatError::Http(error)) if error.is_timeout()));
    }
}
