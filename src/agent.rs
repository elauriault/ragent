use std::collections::HashSet;
use std::io;
use std::time::Duration;

use serde_json::{Map, Value};
use thiserror::Error;

use crate::chat::{self, ChatError, FunctionCall, Message, Reply};
use crate::clock;
use crate::config::Config;
use crate::mcp::ToolBox;
use crate::trace::Trace;

const SYSTEM_PROMPT: &str = include_str!("../prompts/system.md");
const TOOLS_PROMPT: &str = include_str!("../prompts/tools.md");
const MAX_STEPS: usize = 10;
const DECLINED: &str = "The user declined this call, so it was not run.";

#[derive(Debug, Error)]
pub enum AgentError {
    #[error(transparent)]
    Chat(#[from] ChatError),
    #[error("cannot ask for approval")]
    Approval(#[source] io::Error),
    #[error("stopped: the model repeated the same call to {0}")]
    RepeatedCall(String),
    #[error("stopped: no answer after {MAX_STEPS} steps")]
    TooManySteps,
}

/// A tool call the model wants to make, as presented to the user.
pub struct ProposedCall<'a> {
    pub tool: &'a str,
    pub arguments: &'a Map<String, Value>,
    pub comment: Option<&'a str>,
}

/// Decides whether a tool call may run.
pub trait Approver {
    async fn approve(&self, call: &ProposedCall<'_>) -> io::Result<bool>;
}

pub struct Agent<A> {
    config: Config,
    timeout: Duration,
    tools: ToolBox,
    approver: A,
    messages: Vec<Message>,
    trace: Trace,
}

impl<A: Approver> Agent<A> {
    pub fn new(
        config: Config,
        timeout: Duration,
        tools: ToolBox,
        approver: A,
        trace: Trace,
    ) -> Self {
        let mut instructions = SYSTEM_PROMPT.trim_end().to_string();
        if !tools.definitions().is_empty() {
            instructions.push_str("\n\n");
            instructions.push_str(TOOLS_PROMPT.trim_end());
        }
        instructions.push_str(&format!(
            "\n\nThis conversation started on {}. Your training data is older than that.",
            clock::now()
        ));
        Self {
            config,
            timeout,
            tools,
            approver,
            messages: vec![Message::System {
                content: instructions,
            }],
            trace,
        }
    }

    /// Sends a message and works until the model answers. If that fails, the
    /// message and the steps that followed it are dropped from the conversation.
    pub async fn say(&mut self, message: String) -> Result<String, AgentError> {
        let start = self.messages.len();
        self.messages.push(Message::User { content: message });
        let result = self.work().await;
        if result.is_err() {
            self.messages.truncate(start);
            self.trace.truncate(start);
        }
        result
    }

    pub async fn close(self) {
        self.tools.close().await;
    }

    async fn work(&mut self) -> Result<String, AgentError> {
        let mut made = HashSet::new();
        for _ in 0..MAX_STEPS {
            let definitions = self.tools.definitions();
            match chat::complete(
                &self.config,
                &self.messages,
                definitions,
                self.timeout,
                &mut self.trace,
            )
            .await?
            {
                Reply::Answer(answer) => {
                    self.messages.push(Message::Assistant {
                        content: Some(answer.clone()),
                        tool_calls: Vec::new(),
                    });
                    return Ok(answer);
                }
                Reply::ToolCalls { comment, calls } => {
                    self.messages.push(Message::Assistant {
                        content: comment.clone(),
                        tool_calls: calls.clone(),
                    });
                    for call in calls {
                        let content = self
                            .run(&call.function, comment.as_deref(), &mut made)
                            .await?;
                        self.messages.push(Message::Tool {
                            tool_call_id: call.id,
                            content,
                        });
                    }
                }
            }
        }
        Err(AgentError::TooManySteps)
    }

    /// Runs one call if the user approves it, and returns what to tell the model.
    async fn run(
        &self,
        call: &FunctionCall,
        comment: Option<&str>,
        made: &mut HashSet<(String, String)>,
    ) -> Result<String, AgentError> {
        let arguments = parse_arguments(&call.arguments);
        // Compare parsed arguments, so that a change in spacing is still a repeat.
        let key = match &arguments {
            Some(arguments) => Value::Object(arguments.clone()).to_string(),
            None => call.arguments.clone(),
        };
        if !made.insert((call.name.clone(), key)) {
            return Err(AgentError::RepeatedCall(call.name.clone()));
        }

        if !self.tools.contains(&call.name) {
            return Ok(format!("Error: there is no tool named {}.", call.name));
        }
        let Some(arguments) = arguments else {
            return Ok("Error: the arguments are not a JSON object.".to_string());
        };
        let proposed = ProposedCall {
            tool: &call.name,
            arguments: &arguments,
            comment,
        };
        if !self
            .approver
            .approve(&proposed)
            .await
            .map_err(AgentError::Approval)?
        {
            return Ok(DECLINED.to_string());
        }
        Ok(self.tools.call(&call.name, arguments).await)
    }
}

/// Some models send nothing at all for a tool without parameters.
fn parse_arguments(arguments: &str) -> Option<Map<String, Value>> {
    if arguments.trim().is_empty() {
        return Some(Map::new());
    }
    serde_json::from_str(arguments).ok()
}
