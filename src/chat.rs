use std::error::Error;
use std::fmt;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};

use crate::config::Config;

const SYSTEM_PROMPT: &str = include_str!("../prompts/system.md");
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
struct ChatRequest<'a> {
    model: &'a str,
    messages: [Message<'a>; 2],
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'a str,
    content: &'a str,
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
}

/// Sends one question to the model and returns its answer.
pub async fn ask(config: &Config, question: &str, timeout: Duration) -> Result<String, ChatError> {
    let client = Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .build()?;

    let url = format!("{}/chat/completions", config.base_url.trim_end_matches('/'));
    let mut request = client.post(url).json(&ChatRequest {
        model: &config.model,
        messages: [
            Message {
                role: "system",
                content: SYSTEM_PROMPT.trim_end(),
            },
            Message {
                role: "user",
                content: question,
            },
        ],
    });
    if let Some(api_key) = &config.api_key {
        request = request.bearer_auth(api_key);
    }

    let response = request.send().await?;
    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        return Err(ChatError::Status {
            status,
            body: body.chars().take(MAX_ERROR_BODY_CHARS).collect(),
        });
    }

    let reply: ChatReply = serde_json::from_str(&body).map_err(ChatError::InvalidReply)?;
    reply
        .choices
        .into_iter()
        .next()
        .and_then(|choice| choice.message.content)
        .filter(|answer| !answer.is_empty())
        .ok_or(ChatError::NoAnswer)
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn gives_up_when_the_server_never_replies() {
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = Config {
            base_url: format!("http://{}/v1", silent.local_addr().unwrap()),
            model: "test-model".to_string(),
            api_key: None,
        };

        let result = ask(&config, "What is BGP?", Duration::from_millis(100)).await;

        assert!(matches!(result, Err(ChatError::Http(error)) if error.is_timeout()));
    }
}
