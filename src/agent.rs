use std::collections::HashMap;
use std::io;
use std::time::Duration;

use serde_json::{Map, Value};
use thiserror::Error;

use crate::chat::{self, ChatError, FunctionCall, Message, Reply, ToolChoice, ToolResult};
use crate::clock;
use crate::config::Config;
use crate::context::{self, Measured};
use crate::mcp::ToolBox;
use crate::trace::Trace;

const SYSTEM_PROMPT: &str = include_str!("../prompts/system.md");
const TOOLS_PROMPT: &str = include_str!("../prompts/tools.md");
const SUMMARY_PROMPT: &str = include_str!("../prompts/summary.md");
const MAX_STEPS: usize = 30;
const REPEATED: &str = "Not run: you already made this exact call. Its result is above.";
const SKIPPED: &str = "Not run.";
const LAST_TURN: &str = "\n\nYou cannot use tools again until the user's next message. \
    Answer now with what you have found. Say what you could not confirm, \
    and do not present a guess as a fact.";
const DECLINED: &str = "The user declined this call, so it was not run.";

#[derive(Debug, Error)]
pub enum AgentError {
    #[error(transparent)]
    Chat(#[from] ChatError),
    #[error("cannot ask for approval")]
    Approval(#[source] io::Error),
    #[error("the model wrote a tool call as text twice, so it was not run")]
    WrittenCall,
    #[error("stopped: the model repeated the same call to {0}")]
    RepeatedCall(String),
    #[error("stopped: no answer after {MAX_STEPS} steps")]
    TooManySteps,
}

/// The tool and arguments of each call made for one message of the user, and the position
/// of its result in the conversation.
type CallsMade = HashMap<(String, String), usize>;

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
    /// What the user said in the part of the conversation that is now a summary.
    earlier_requests: Vec<String>,
    measured: Measured,
    /// Below this size, another summary would not help. See `summarize_above`.
    no_summary_below: usize,
    trace: Trace,
}

/// The conversation as it was before a message, kept once a summary has replaced it.
struct Checkpoint {
    messages: Vec<Message>,
    earlier_requests: Vec<String>,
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
            earlier_requests: Vec::new(),
            measured: Measured::default(),
            no_summary_below: 0,
            trace,
        }
    }

    /// Sends a message and works until the model answers. If that fails, the
    /// message and the steps that followed it are dropped from the conversation.
    pub async fn say(&mut self, message: String) -> Result<String, AgentError> {
        let limit = self.config.context_limit.between_runs();
        self.summarize_above(limit, &mut CallsMade::new(), None)
            .await;
        let start = self.messages.len();
        let measured = self.measured;
        let mut checkpoint = None;
        self.messages.push(Message::User { content: message });
        let result = self.work(start, &mut checkpoint).await;
        if result.is_err() {
            if let Some(before) = checkpoint {
                self.messages = before.messages;
                self.earlier_requests = before.earlier_requests;
            }
            self.messages.truncate(start);
            self.measured = measured;
            self.trace.truncate(start);
        }
        result
    }

    pub async fn close(self) {
        self.tools.close().await;
    }

    async fn work(
        &mut self,
        start: usize,
        checkpoint: &mut Option<Checkpoint>,
    ) -> Result<String, AgentError> {
        let limit = self.config.context_limit.during_a_run();
        let mut made = CallsMade::new();
        for step in 0..MAX_STEPS {
            if step > 0 {
                self.summarize_above(limit, &mut made, Some((start, checkpoint)))
                    .await;
            }
            let (reasoning, comment, calls) = match self.ask_model(ToolChoice::Auto).await? {
                Reply::Answer(answer) => return Ok(self.conclude(answer)),
                Reply::ToolCalls {
                    reasoning,
                    comment,
                    calls,
                } => (reasoning, comment, calls),
            };
            self.messages.push(Message::Assistant {
                content: comment.clone(),
                reasoning_content: reasoning,
                tool_calls: calls.clone(),
            });
            let mut repeated = None;
            for call in calls {
                let content = if repeated.is_some() {
                    SKIPPED.to_string().into()
                } else {
                    match self
                        .run(&call.function, comment.as_deref(), &mut made)
                        .await
                    {
                        Err(error @ AgentError::RepeatedCall(_)) => {
                            repeated = Some(error);
                            REPEATED.to_string().into()
                        }
                        result => result?,
                    }
                };
                // The API requires a result for every call, even for those that did not run.
                self.messages.push(Message::Tool {
                    tool_call_id: call.id,
                    content,
                });
                self.drop_old_images(&mut made);
            }
            if let Some(reason) = repeated {
                return self.answer_without_tools(reason).await;
            }
        }
        self.answer_without_tools(AgentError::TooManySteps).await
    }

    /// Replaces the earlier part of a conversation above this size by a summary. If that
    /// fails, the conversation stays as it is, because a long context may still work.
    async fn summarize_above(
        &mut self,
        limit: usize,
        made: &mut CallsMade,
        run: Option<(usize, &mut Option<Checkpoint>)>,
    ) {
        let size = self.measured.size(&self.messages);
        if size <= limit.max(self.no_summary_below) {
            return;
        }
        let Some(kept_from) = context::start_of_kept_part(&self.messages, limit / 4) else {
            return;
        };
        self.trace.notice(&format!(
            "the conversation takes about {size} tokens, so its earlier part is being summarized"
        ));
        match self.ask_for_summary().await {
            Ok(Reply::Answer(summary)) => {
                self.trace.summary(&summary);
                if let Some((start, checkpoint)) = run {
                    checkpoint.get_or_insert_with(|| Checkpoint {
                        messages: self.messages[..start].to_vec(),
                        earlier_requests: self.earlier_requests.clone(),
                    });
                }
                self.replace_earlier_part(kept_from, &summary, made);
            }
            _ => self
                .trace
                .notice("there is no usable summary, so the conversation stays as it is"),
        }
        // What must be kept can itself be above the limit. Do not try again at every step.
        self.no_summary_below = self.measured.size(&self.messages) + limit / 5;
    }

    /// Sends the conversation unchanged up to the question, so that the server can reuse
    /// its work on it.
    async fn ask_for_summary(&mut self) -> Result<Reply, AgentError> {
        let (length, measured) = (self.messages.len(), self.measured);
        // Part of the last result if there is one, for the same reason as the last turn.
        let result_length = match self.messages.last_mut() {
            Some(Message::Tool { content, .. }) => {
                let length = content.text.len();
                content.text.push_str("\n\n");
                content.text.push_str(SUMMARY_PROMPT.trim_end());
                Some(length)
            }
            _ => {
                self.messages.push(Message::User {
                    content: SUMMARY_PROMPT.trim_end().to_string(),
                });
                None
            }
        };
        let choice = match self.tools.definitions() {
            [] => ToolChoice::Auto,
            _ => ToolChoice::None,
        };
        let reply = self.ask_model(choice).await;

        self.messages.truncate(length);
        if let (Some(Message::Tool { content, .. }), Some(length)) =
            (self.messages.last_mut(), result_length)
        {
            content.text.truncate(length);
        }
        self.measured = measured;
        self.trace.truncate(length);
        reply
    }

    fn replace_earlier_part(&mut self, kept_from: usize, summary: &str, made: &mut CallsMade) {
        let removed = context::replace_earlier_part(
            &mut self.messages,
            kept_from,
            summary,
            &mut self.earlier_requests,
        );
        // The model can no longer see the other results, so it may make those calls again.
        made.retain(|_, result| *result >= kept_from);
        for result in made.values_mut() {
            *result -= removed;
        }
        self.measured = Measured::default();
        self.trace.truncate(self.messages.len());
    }

    /// Keeps the latest images, as many as the model accepts in one request.
    fn drop_old_images(&mut self, made: &mut CallsMade) {
        let max = self.config.max_images;
        let note = match max {
            0 => "\n[an image was left out, because you cannot see images]".to_string(),
            _ => format!(
                "\n[an image was removed, because only the last {max} images are kept: \
                 repeat the call if you need it again]"
            ),
        };
        let mut room = max;
        for (position, message) in self.messages.iter_mut().enumerate().rev() {
            let Message::Tool { content, .. } = message else {
                continue;
            };
            let excess = content.images.len().saturating_sub(room);
            room = room.saturating_sub(content.images.len());
            if excess == 0 {
                continue;
            }
            content.images.drain(..excess);
            if !content.text.contains(&note) {
                content.text.push_str(&note);
            }
            if max > 0 {
                made.retain(|_, result| *result != position);
            }
        }
    }

    /// Gives the model one last turn to answer, and fails for this reason if it does not.
    async fn answer_without_tools(&mut self, reason: AgentError) -> Result<String, AgentError> {
        // Part of the last result, because some models accept no system message at this point.
        if let Some(Message::Tool { content, .. }) = self.messages.last_mut() {
            content.text.push_str(LAST_TURN);
        }
        match self.ask_model(ToolChoice::None).await? {
            Reply::Answer(answer) => Ok(self.conclude(answer)),
            Reply::ToolCalls { .. } => Err(reason),
        }
    }

    /// Asks once more if the model writes a tool call as text. Such a reply is not kept,
    /// because the model may go on to make up the result of the call.
    async fn ask_model(&mut self, tool_choice: ToolChoice) -> Result<Reply, AgentError> {
        let reply = self.request_reply(tool_choice).await?;
        if !self.is_written_call(&reply) {
            return Ok(reply);
        }
        self.trace.retry("tool call written as text");
        let reply = self.request_reply(tool_choice).await?;
        if self.is_written_call(&reply) {
            return Err(AgentError::WrittenCall);
        }
        Ok(reply)
    }

    fn is_written_call(&self, reply: &Reply) -> bool {
        let Reply::Answer(answer) = reply else {
            return false;
        };
        let answer: String = answer.split_whitespace().collect();
        self.tools.definitions().iter().any(|tool| {
            let name = &tool.function.name;
            answer.contains(&format!("invokename=\"{name}\""))
                || answer.contains(&format!("<function={name}>"))
                || answer.contains("<tool_call>")
                    && answer.contains(&format!("\"name\":\"{name}\""))
        })
    }

    async fn request_reply(&mut self, tool_choice: ToolChoice) -> Result<Reply, ChatError> {
        let completion = chat::complete(
            &self.config,
            &self.messages,
            self.tools.definitions(),
            tool_choice,
            self.timeout,
            &mut self.trace,
        )
        .await?;
        if let Some(tokens) = completion.context_tokens {
            self.measured = Measured::new(tokens, self.messages.len());
        }
        Ok(completion.reply)
    }

    /// Drops the reasoning that led to the answer, which would only fill the context from here on.
    fn conclude(&mut self, answer: String) -> String {
        for (position, message) in self.messages.iter_mut().enumerate() {
            if let Message::Assistant {
                reasoning_content, ..
            } = message
                && let Some(reasoning) = reasoning_content.take()
            {
                self.measured.forget(position, &reasoning);
            }
        }
        self.messages.push(Message::Assistant {
            content: Some(answer.clone()),
            reasoning_content: None,
            tool_calls: Vec::new(),
        });
        answer
    }

    /// Runs one call if the user approves it, and returns what to tell the model.
    async fn run(
        &self,
        call: &FunctionCall,
        comment: Option<&str>,
        made: &mut CallsMade,
    ) -> Result<ToolResult, AgentError> {
        let arguments = parse_arguments(&call.arguments);
        // Compare parsed arguments, so that a change in spacing is still a repeat.
        let key = match &arguments {
            Some(arguments) => Value::Object(arguments.clone()).to_string(),
            None => call.arguments.clone(),
        };
        let key = (call.name.clone(), key);
        if made.contains_key(&key) {
            return Err(AgentError::RepeatedCall(call.name.clone()));
        }
        made.insert(key, self.messages.len());

        if !self.tools.contains(&call.name) {
            return Ok(format!("Error: there is no tool named {}.", call.name).into());
        }
        let Some(arguments) = arguments else {
            return Ok("Error: the arguments are not a JSON object."
                .to_string()
                .into());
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
            return Ok(DECLINED.to_string().into());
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
