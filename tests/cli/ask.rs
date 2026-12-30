use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::json;

use crate::support::*;

#[test]
fn prints_the_answer_to_the_question() {
    let server = MockServer::replying("200 OK", ANSWER);

    let output = ask(&server);

    assert!(output.status.success());
    assert_eq!(stdout(&output), "A routing protocol.\n");
}

#[test]
fn trims_blank_lines_around_the_answer() {
    let body = r#"{"choices":[{"message":{"content":"\n\nA routing\n\nprotocol.\n"}}]}"#;
    let server = MockServer::replying("200 OK", body);

    assert_eq!(stdout(&ask(&server)), "A routing\n\nprotocol.\n");
}

#[test]
fn sends_the_model_system_prompt_and_question_to_the_chat_endpoint() {
    let server = MockServer::replying("200 OK", ANSWER);

    ask(&server);

    let request = server.request();
    assert_eq!(request.request_line, "POST /v1/chat/completions HTTP/1.1");
    let instructions = &request.body["messages"][0]["content"];
    assert!(
        instructions
            .as_str()
            .unwrap()
            .starts_with(SYSTEM_PROMPT.trim_end())
    );
    assert_eq!(
        request.body,
        json!({
            "model": "test-model",
            "messages": [
                {"role": "system", "content": instructions},
                {"role": "user", "content": "What is BGP?"}
            ],
            "stream": true,
            "stream_options": {"include_usage": true}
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
fn accepts_a_reply_from_a_server_that_does_not_stream() {
    let server = MockServer::replying_exactly(vec![("200 OK", ANSWER.to_string())]);

    assert_eq!(stdout(&ask(&server)), "A routing protocol.\n");
}

#[test]
fn reports_a_stream_that_stops_or_fails_halfway() {
    let start = r#"data: {"choices":[{"delta":{"content":"A rou"}}]}"#;
    for (rest, expected) in [
        ("", "the reply ended early"),
        (
            r#"data: {"error":{"message":"out of memory"}}"#,
            "out of memory",
        ),
        ("data: {", "not a valid chat completion"),
    ] {
        let reply = ("200 OK", format!("{start}\n\n{rest}\n\n"));
        let server = MockServer::replying_exactly(vec![reply.clone(), reply]);

        assert_fails_with(&ask(&server), expected);
    }
}

#[test]
fn asks_once_more_when_a_reply_is_cut_off() {
    let unfinished = r#"data: {"choices":[{"delta":{"content":"A rou"}}]}"#;
    for broken in [CUT_OFF, unfinished] {
        let replies = [broken, ANSWER].map(|body| ("200 OK", body.to_string()));
        let server = MockServer::replying_exactly(replies.to_vec());

        let output = ask(&server);

        assert_eq!(stdout(&output), "A routing protocol.\n");
        assert_eq!(server.request().body, server.request().body);
    }
}

#[test]
fn gives_up_when_the_second_reply_is_cut_off_too() {
    let replies = [CUT_OFF, CUT_OFF, ANSWER].map(|body| ("200 OK", body.to_string()));
    let server = MockServer::replying_exactly(replies.to_vec());

    assert_fails_with(&ask(&server), "the reply was cut off");
}

#[test]
fn does_not_ask_again_after_a_refusal() {
    let refusal = ("503 Service Unavailable", "busy".to_string());
    let server = MockServer::replying_in_turn(vec![refusal, ("200 OK", ANSWER.to_string())]);

    assert_fails_with(&ask(&server), "503 Service Unavailable");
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

const SECOND_ANSWER: &str =
    r#"{"choices":[{"message":{"role":"assistant","content":"Port 179."}}]}"#;

#[test]
fn sends_the_whole_conversation_with_each_reply() {
    let server = MockServer::replying_in_turn(vec![
        ("200 OK", ANSWER.to_string()),
        ("200 OK", SECOND_ANSWER.to_string()),
    ]);

    let output = converse(
        Path::new(env!("CARGO_TARGET_TMPDIR")),
        &server,
        "Which port?\n",
    );

    assert!(output.status.success());
    assert_eq!(stdout(&output), "A routing protocol.\nPort 179.\n");
    let instructions = &server.request().body["messages"][0]["content"];
    assert_eq!(
        server.request().body["messages"],
        json!([
            {"role": "system", "content": instructions},
            {"role": "user", "content": "What is BGP?"},
            {"role": "assistant", "content": "A routing protocol."},
            {"role": "user", "content": "Which port?"}
        ])
    );
}

#[test]
fn ignores_blank_replies() {
    let server = MockServer::replying("200 OK", ANSWER);

    let output = converse(Path::new(env!("CARGO_TARGET_TMPDIR")), &server, "\n   \n");

    assert!(output.status.success());
    assert_eq!(stdout(&output), "A routing protocol.\n");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "note: conversations are summarized above 64000 tokens, \
         a default that is not calibrated for test-model (ragent --calibrate measures it)\n"
    );
}

#[test]
fn keeps_the_conversation_going_after_a_failed_reply() {
    let server = MockServer::replying_in_turn(vec![
        ("200 OK", ANSWER.to_string()),
        ("503 Service Unavailable", "busy".to_string()),
        ("200 OK", SECOND_ANSWER.to_string()),
    ]);

    let output = converse(
        Path::new(env!("CARGO_TARGET_TMPDIR")),
        &server,
        "Which port?\nWhich port, please?\n",
    );

    assert!(output.status.success());
    assert_eq!(stdout(&output), "A routing protocol.\nPort 179.\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("503 Service Unavailable"));
    server.request();
    server.request();
    let messages = &server.request().body["messages"];
    assert_eq!(messages.as_array().unwrap().len(), 4);
    assert_eq!(messages[3]["content"], "Which port, please?");
}

#[test]
fn tells_the_model_when_the_conversation_started() {
    let server = MockServer::replying("200 OK", ANSWER);
    let today = Command::new("date")
        .args(["-u", "+%A %Y-%m-%d"])
        .env("LC_ALL", "C")
        .output()
        .unwrap();

    ask(&server);

    let body = server.request().body;
    let instructions = body["messages"][0]["content"].as_str().unwrap();
    let expected = format!("This conversation started on {}", stdout(&today).trim());
    assert!(instructions.contains(&expected), "{instructions}");
}

#[test]
fn explains_an_invalid_number_of_images() {
    let output = ragent(
        &["What is BGP?"],
        &[
            ("AGENT_BASE_URL", "http://127.0.0.1:1"),
            ("AGENT_MODEL", "test-model"),
            ("AGENT_MAX_IMAGES", "many"),
        ],
    );

    assert_fails_with(&output, "AGENT_MAX_IMAGES is not a whole number");
}
