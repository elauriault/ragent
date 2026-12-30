use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::config::Config;
use crate::stream::{self, StreamError};
use crate::trace::Trace;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ERROR_BODY_CHARS: usize = 500;

#[derive(Debug, Error)]
pub enum ChatError {
    #[error("the request to the model failed")]
    Http(#[from] reqwest::Error),
    #[error("the reply was cut off")]
    CutOff(#[source] reqwest::Error),
    #[error("the server replied {status}: {body}")]
    Status { status: StatusCode, body: String },
    #[error("the reply is not a valid chat completion")]
    InvalidReply(#[source] serde_json::Error),
    #[error(transparent)]
    Stream(#[from] StreamError),
    #[error("the reply contains no answer")]
    NoAnswer,
}

impl ChatError {
    fn is_cut_off(&self) -> bool {
        matches!(
            self,
            Self::CutOff(_) | Self::Stream(StreamError::Interrupted)
        )
    }
}

#[derive(Clone, Serialize)]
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
        /// Not part of the original API, so only sent to a server that sent it first.
        #[serde(skip_serializing_if = "Option::is_none")]
        reasoning_content: Option<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        tool_call_id: String,
        content: ToolResult,
    },
}

/// What a tool returned.
#[derive(Clone, Default)]
pub struct ToolResult {
    pub text: String,
    pub images: Vec<Image>,
}

#[derive(Clone)]
pub struct Image {
    pub media_type: String,
    /// In base64.
    pub data: String,
}

impl From<String> for ToolResult {
    fn from(text: String) -> Self {
        Self {
            text,
            images: Vec::new(),
        }
    }
}

impl Serialize for ToolResult {
    /// Stays plain text without images, which every server accepts.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.images.is_empty() {
            return self.text.serialize(serializer);
        }
        let mut parts = Vec::new();
        if !self.text.is_empty() {
            parts.push(json!({"type": "text", "text": self.text}));
        }
        for image in &self.images {
            let url = format!("data:{};base64,{}", image.media_type, image.data);
            parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
        }
        parts.serialize(serializer)
    }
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

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolChoice {
    Auto,
    None,
}

impl ToolChoice {
    fn is_auto(&self) -> bool {
        *self == Self::Auto
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: &'a [Message],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    tools: &'a [ToolDefinition],
    #[serde(skip_serializing_if = "ToolChoice::is_auto")]
    tool_choice: ToolChoice,
    stream: bool,
    stream_options: StreamOptions,
}

#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Deserialize)]
struct ChatReply {
    choices: Vec<Choice>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: Option<usize>,
}

#[derive(Deserialize)]
struct Choice {
    message: ReplyMessage,
}

#[derive(Deserialize)]
struct ReplyMessage {
    content: Option<String>,
    reasoning_content: Option<String>,
    reasoning: Option<String>,
    tool_calls: Option<Vec<ToolCall>>,
}

pub enum Reply {
    Answer(String),
    ToolCalls {
        reasoning: Option<String>,
        comment: Option<String>,
        calls: Vec<ToolCall>,
    },
}

pub struct Completion {
    pub reply: Reply,
    /// The size of the request in tokens, if the server reports it.
    pub context_tokens: Option<usize>,
}

/// Sends the whole conversation to the model, because the API keeps no state.
/// Asks once more if the reply is cut off, which a proxy in between may do.
pub async fn complete(
    config: &Config,
    messages: &[Message],
    tools: &[ToolDefinition],
    tool_choice: ToolChoice,
    timeout: Duration,
    trace: &mut Trace,
) -> Result<Completion, ChatError> {
    match attempt(config, messages, tools, tool_choice, timeout, trace).await {
        Err(error) if error.is_cut_off() => {
            trace.retry("cut off");
            attempt(config, messages, tools, tool_choice, timeout, trace).await
        }
        result => result,
    }
}

async fn attempt(
    config: &Config,
    messages: &[Message],
    tools: &[ToolDefinition],
    tool_choice: ToolChoice,
    timeout: Duration,
    trace: &mut Trace,
) -> Result<Completion, ChatError> {
    let client = Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .build()?;

    let url = format!("{}/chat/completions", config.base_url.trim_end_matches('/'));
    let body = ChatRequest {
        model: &config.model,
        messages,
        tools,
        tool_choice,
        stream: true,
        stream_options: StreamOptions {
            include_usage: true,
        },
    };
    trace.request(&url, &body);
    let mut request = client.post(url).json(&body);
    if let Some(api_key) = &config.api_key {
        request = request.bearer_auth(api_key);
    }

    let response = request.send().await?;
    let status = response.status();
    let streamed = response
        .headers()
        .get(CONTENT_TYPE)
        .is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"));
    let mut body = response.text().await.map_err(|error| {
        if error.is_timeout() {
            ChatError::Http(error)
        } else {
            ChatError::CutOff(error)
        }
    })?;
    if streamed && status.is_success() {
        match stream::assemble(&body) {
            Ok(reply) => body = reply.to_string(),
            Err(error) => {
                trace.reply(status, &body);
                return Err(error.into());
            }
        }
    }
    trace.reply(status, &body);
    if !status.is_success() {
        return Err(ChatError::Status {
            status,
            body: body.chars().take(MAX_ERROR_BODY_CHARS).collect(),
        });
    }

    let reply: ChatReply = serde_json::from_str(&body).map_err(ChatError::InvalidReply)?;
    let context_tokens = reply.usage.and_then(|usage| usage.prompt_tokens);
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
    let reply = match message.tool_calls {
        Some(calls) if !calls.is_empty() => Reply::ToolCalls {
            reasoning: message.reasoning_content.or(message.reasoning),
            comment: content,
            calls,
        },
        _ => Reply::Answer(content.ok_or(ChatError::NoAnswer)?),
    };
    Ok(Completion {
        reply,
        context_tokens,
    })
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;
    use crate::context::ContextLimit;
    use crate::trace::Verbosity;

    #[tokio::test]
    async fn gives_up_when_the_server_never_replies() {
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = Config {
            base_url: format!("http://{}/v1", silent.local_addr().unwrap()),
            model: "test-model".to_string(),
            api_key: None,
            max_images: 0,
            context_size: None,
            context_limit: ContextLimit::default_for(None),
        };

        let result = complete(
            &config,
            &[],
            &[],
            ToolChoice::Auto,
            Duration::from_millis(100),
            &mut Trace::new(Verbosity::Quiet),
        )
        .await;

        assert!(matches!(result, Err(ChatError::Http(error)) if error.is_timeout()));
    }
}
