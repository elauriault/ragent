use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

pub const SYSTEM_PROMPT: &str = include_str!("../../prompts/system.md");
pub const TOOLS_PROMPT: &str = include_str!("../../prompts/tools.md");
pub const ANSWER: &str =
    r#"{"choices":[{"message":{"role":"assistant","content":"A routing protocol."}}]}"#;

/// A reply whose connection closes before all of it has arrived.
pub const CUT_OFF: &str = "data: {";

pub fn ragent(args: &[&str], env: &[(&str, &str)]) -> Output {
    ragent_in(Path::new(env!("CARGO_TARGET_TMPDIR")), args, env)
}

pub fn ragent_in(directory: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ragent"))
        .args(args)
        .env_clear()
        .envs(env.iter().copied())
        .current_dir(directory)
        .output()
        .unwrap()
}

/// Creates a directory holding only a `.env` file. The name must be unique per test.
pub fn directory_with_env_file(name: &str, contents: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(".env"), contents).unwrap();
    directory
}

pub fn ask(server: &MockServer) -> Output {
    ragent(
        &["What is BGP?"],
        &[
            ("AGENT_BASE_URL", &server.base_url),
            ("AGENT_MODEL", "test-model"),
        ],
    )
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

pub fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

pub fn assert_fails_with(output: &Output, expected: &str) {
    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains(expected),
        "expected {expected:?} in: {stderr}"
    );
    assert_eq!(stdout(output), "");
}

/// Asks "What is BGP?" and then sends `input` as if typed in the terminal.
pub fn converse(directory: &Path, server: &MockServer, input: &str) -> Output {
    converse_with(&["What is BGP?"], directory, server, input)
}

pub fn converse_with(args: &[&str], directory: &Path, server: &MockServer, input: &str) -> Output {
    let mut program = Command::new(env!("CARGO_BIN_EXE_ragent"))
        .args(args)
        .env_clear()
        .env("AGENT_BASE_URL", &server.base_url)
        .env("AGENT_MODEL", "test-model")
        .env("AGENT_API_KEY", "test-key")
        .current_dir(directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    program
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    program.wait_with_output().unwrap()
}

pub struct RecordedRequest {
    pub request_line: String,
    pub authorization: Option<String>,
    pub body: serde_json::Value,
}

/// A local HTTP server that sends its replies in order and records each request.
/// It streams every chat completion, as the program asks, unless told otherwise.
pub struct MockServer {
    pub base_url: String,
    requests: Receiver<RecordedRequest>,
}

impl MockServer {
    pub fn replying(status: &'static str, body: &str) -> Self {
        Self::replying_in_turn(vec![(status, body.to_string())])
    }

    pub fn replying_in_turn(replies: Vec<(&'static str, String)>) -> Self {
        let replies = replies
            .into_iter()
            .map(|(status, body)| (status, stream(&body).unwrap_or(body)))
            .collect();
        Self::replying_exactly(replies)
    }

    pub fn replying_exactly(replies: Vec<(&'static str, String)>) -> Self {
        let count = replies.len();
        let mut replies = replies.into_iter();
        Self::serving(count, move |_| replies.next().unwrap())
    }

    /// Works out each reply from the body of the request, for as long as requests come.
    pub fn computing(reply: impl Fn(&Value) -> (&'static str, String) + Send + 'static) -> Self {
        Self::serving(usize::MAX, move |request| {
            let (status, body) = reply(request);
            (status, stream(&body).unwrap_or(body))
        })
    }

    fn serving(
        count: usize,
        mut reply: impl FnMut(&Value) -> (&'static str, String) + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (sender, requests) = mpsc::channel();

        thread::spawn(move || {
            for _ in 0..count {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);

                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();

                let mut authorization = None;
                let mut content_length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let Some((name, value)) = line.trim_end().split_once(": ") else {
                        break;
                    };
                    match name.to_ascii_lowercase().as_str() {
                        "authorization" => authorization = Some(value.to_string()),
                        "content-length" => content_length = value.parse().unwrap(),
                        _ => {}
                    }
                }

                let mut request_body = vec![0; content_length];
                reader.read_exact(&mut request_body).unwrap();
                let request_body = serde_json::from_slice(&request_body).unwrap();
                let (status, body) = reply(&request_body);

                let length = body.len() + usize::from(body == CUT_OFF);
                let content_type = if body.starts_with("data:") {
                    "text/event-stream; charset=utf-8"
                } else {
                    "application/json"
                };
                write!(
                reader.get_mut(),
                "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
            )
            .unwrap();

                sender
                    .send(RecordedRequest {
                        request_line: request_line.trim_end().to_string(),
                        authorization,
                        body: request_body,
                    })
                    .unwrap();
            }
        });

        Self { base_url, requests }
    }

    pub fn request(&self) -> RecordedRequest {
        self.requests
            .recv_timeout(Duration::from_secs(5))
            .expect("the program should have sent a request")
    }
}

/// Cuts a chat completion into small pieces, or returns `None` if the body is something else.
fn stream(body: &str) -> Option<String> {
    let body: Value = serde_json::from_str(body).ok()?;
    let choices = body["choices"].as_array()?;
    let mut deltas = Vec::new();
    if let Some(choice) = choices.first() {
        let message = &choice["message"];
        deltas.push(json!({"role": "assistant", "content": null}));
        for field in ["reasoning_content", "content"] {
            for piece in pieces(&message[field]) {
                deltas.push(json!({field: piece}));
            }
        }
        for (index, call) in message["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let mut start = call.clone();
            start["index"] = json!(index);
            start["function"]["arguments"] = json!("");
            deltas.push(json!({"tool_calls": [start]}));
            for piece in pieces(&call["function"]["arguments"]) {
                let function = json!({"arguments": piece});
                deltas.push(json!({"tool_calls": [{"index": index, "function": function}]}));
            }
        }
    }
    let mut events: Vec<Value> = deltas
        .into_iter()
        .map(|delta| json!({"choices": [{"index": 0, "delta": delta}]}))
        .collect();
    events.push(json!({"choices": [], "usage": body["usage"]}));
    let mut text: String = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    text.push_str("data: [DONE]\n\n");
    Some(text)
}

fn pieces(text: &Value) -> Vec<String> {
    let characters: Vec<char> = text.as_str().unwrap_or_default().chars().collect();
    characters.chunks(3).map(String::from_iter).collect()
}
