mod support;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::json;
use support::MockServer;

const SYSTEM_PROMPT: &str = include_str!("../prompts/system.md");
const ANSWER: &str =
    r#"{"choices":[{"message":{"role":"assistant","content":"A routing protocol."}}]}"#;

fn ragent(args: &[&str], env: &[(&str, &str)]) -> Output {
    ragent_in(Path::new(env!("CARGO_TARGET_TMPDIR")), args, env)
}

fn ragent_in(directory: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ragent"))
        .args(args)
        .env_clear()
        .envs(env.iter().copied())
        .current_dir(directory)
        .output()
        .unwrap()
}

/// Creates a directory holding only a `.env` file. The name must be unique per test.
fn directory_with_env_file(name: &str, contents: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(".env"), contents).unwrap();
    directory
}

fn ask(server: &MockServer) -> Output {
    ragent(
        &["What is BGP?"],
        &[
            ("AGENT_BASE_URL", &server.base_url),
            ("AGENT_MODEL", "test-model"),
        ],
    )
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn assert_fails_with(output: &Output, expected: &str) {
    let stderr = String::from_utf8(output.stderr.clone()).unwrap();
    assert_eq!(output.status.code(), Some(1), "stderr: {stderr}");
    assert!(
        stderr.contains(expected),
        "expected {expected:?} in: {stderr}"
    );
    assert_eq!(stdout(output), "");
}

#[test]
fn prints_the_answer_to_the_question() {
    let server = MockServer::replying("200 OK", ANSWER);

    let output = ask(&server);

    assert!(output.status.success());
    assert_eq!(stdout(&output), "A routing protocol.\n");
}

#[test]
fn sends_the_model_system_prompt_and_question_to_the_chat_endpoint() {
    let server = MockServer::replying("200 OK", ANSWER);

    ask(&server);

    let request = server.request();
    assert_eq!(request.request_line, "POST /v1/chat/completions HTTP/1.1");
    assert_eq!(
        request.body,
        json!({
            "model": "test-model",
            "messages": [
                {"role": "system", "content": SYSTEM_PROMPT.trim_end()},
                {"role": "user", "content": "What is BGP?"}
            ]
        })
    );
    assert_eq!(request.authorization, None);
}

#[test]
fn sends_the_api_key_and_accepts_a_trailing_slash_in_the_url() {
    let server = MockServer::replying("200 OK", ANSWER);

    ragent(
        &["What is BGP?"],
        &[
            ("AGENT_BASE_URL", &format!("{}/", server.base_url)),
            ("AGENT_MODEL", "test-model"),
            ("AGENT_API_KEY", "test-key"),
        ],
    );

    let request = server.request();
    assert_eq!(request.request_line, "POST /v1/chat/completions HTTP/1.1");
    assert_eq!(request.authorization.as_deref(), Some("Bearer test-key"));
}

#[test]
fn reports_the_status_and_message_of_a_server_error() {
    let server = MockServer::replying("404 Not Found", r#"{"error":"unknown model"}"#);

    let output = ask(&server);

    assert_fails_with(&output, "404 Not Found");
    assert_fails_with(&output, "unknown model");
}

#[test]
fn reports_a_malformed_reply() {
    let server = MockServer::replying("200 OK", "<html>not json</html>");

    assert_fails_with(&ask(&server), "not a valid chat completion");
}

#[test]
fn reports_a_reply_without_an_answer() {
    for body in [
        r#"{"choices":[]}"#,
        r#"{"choices":[{"message":{"content":null}}]}"#,
        r#"{"choices":[{"message":{"content":""}}]}"#,
    ] {
        let server = MockServer::replying("200 OK", body);

        assert_fails_with(&ask(&server), "no answer");
    }
}

#[test]
fn reports_an_unreachable_server() {
    let output = ragent(
        &["What is BGP?"],
        &[
            ("AGENT_BASE_URL", "http://127.0.0.1:1/v1"),
            ("AGENT_MODEL", "test-model"),
        ],
    );

    assert_fails_with(&output, "Connection refused");
}

#[test]
fn names_the_missing_setting() {
    let url = ("AGENT_BASE_URL", "http://127.0.0.1:1/v1");

    assert_fails_with(&ragent(&["What is BGP?"], &[]), "AGENT_BASE_URL");
    assert_fails_with(&ragent(&["What is BGP?"], &[url]), "AGENT_MODEL");
    assert_fails_with(
        &ragent(&["What is BGP?"], &[url, ("AGENT_MODEL", "")]),
        "AGENT_MODEL",
    );
}

#[test]
fn explains_usage_unless_given_exactly_one_question() {
    for args in [&[][..], &[""], &["What", "is", "BGP?"]] {
        assert_fails_with(&ragent(args, &[]), "usage: ragent");
    }
}

#[test]
fn reads_settings_from_the_env_file() {
    let server = MockServer::replying("200 OK", ANSWER);
    let directory = directory_with_env_file(
        "reads_settings",
        &format!(
            "# Model server\n\nAGENT_BASE_URL={}\nAGENT_MODEL = \"file-model\"\nAGENT_API_KEY='key=with=equals'\n",
            server.base_url
        ),
    );

    let output = ragent_in(&directory, &["What is BGP?"], &[]);

    assert_eq!(stdout(&output), "A routing protocol.\n");
    let request = server.request();
    assert_eq!(request.body["model"], "file-model");
    assert_eq!(
        request.authorization.as_deref(),
        Some("Bearer key=with=equals")
    );
}

#[test]
fn prefers_the_environment_over_the_env_file() {
    let server = MockServer::replying("200 OK", ANSWER);
    let directory = directory_with_env_file(
        "prefers_environment",
        &format!(
            "AGENT_BASE_URL={}\nAGENT_MODEL=file-model\n",
            server.base_url
        ),
    );

    ragent_in(
        &directory,
        &["What is BGP?"],
        &[("AGENT_MODEL", "environment-model")],
    );

    assert_eq!(server.request().body["model"], "environment-model");
}

#[test]
fn locates_a_malformed_env_line_without_revealing_it() {
    let directory = directory_with_env_file(
        "malformed_line",
        "AGENT_MODEL=test-model\nAGENT_API_KEY secret-key\n",
    );

    let output = ragent_in(&directory, &["What is BGP?"], &[]);

    assert_fails_with(&output, ".env line 2");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("secret-key"));
}

#[test]
fn reports_an_unreadable_env_file() {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join("unreadable");
    fs::create_dir_all(directory.join(".env")).unwrap();

    assert_fails_with(
        &ragent_in(&directory, &["What is BGP?"], &[]),
        "cannot read .env",
    );
}

/// Asks "What is BGP?" and then sends `input` as if typed in the terminal.
fn converse(server: &MockServer, input: &str) -> Output {
    let mut program = Command::new(env!("CARGO_BIN_EXE_ragent"))
        .arg("What is BGP?")
        .env_clear()
        .env("AGENT_BASE_URL", &server.base_url)
        .env("AGENT_MODEL", "test-model")
        .current_dir(env!("CARGO_TARGET_TMPDIR"))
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

const SECOND_ANSWER: &str =
    r#"{"choices":[{"message":{"role":"assistant","content":"Port 179."}}]}"#;

#[test]
fn sends_the_whole_conversation_with_each_reply() {
    let server = MockServer::replying_in_turn(vec![("200 OK", ANSWER), ("200 OK", SECOND_ANSWER)]);

    let output = converse(&server, "Which port?\n");

    assert!(output.status.success());
    assert_eq!(stdout(&output), "A routing protocol.\nPort 179.\n");
    server.request();
    assert_eq!(
        server.request().body["messages"],
        json!([
            {"role": "system", "content": SYSTEM_PROMPT.trim_end()},
            {"role": "user", "content": "What is BGP?"},
            {"role": "assistant", "content": "A routing protocol."},
            {"role": "user", "content": "Which port?"}
        ])
    );
}

#[test]
fn ignores_blank_replies() {
    let server = MockServer::replying("200 OK", ANSWER);

    let output = converse(&server, "\n   \n");

    assert!(output.status.success());
    assert_eq!(stdout(&output), "A routing protocol.\n");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
}

#[test]
fn keeps_the_conversation_going_after_a_failed_reply() {
    let server = MockServer::replying_in_turn(vec![
        ("200 OK", ANSWER),
        ("503 Service Unavailable", "busy"),
        ("200 OK", SECOND_ANSWER),
    ]);

    let output = converse(&server, "Which port?\nWhich port, please?\n");

    assert!(output.status.success());
    assert_eq!(stdout(&output), "A routing protocol.\nPort 179.\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("503 Service Unavailable"));
    server.request();
    server.request();
    let messages = &server.request().body["messages"];
    assert_eq!(messages.as_array().unwrap().len(), 4);
    assert_eq!(messages[3]["content"], "Which port, please?");
}
