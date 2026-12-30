use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::{Value, json};

use crate::support::*;
use crate::tools::directory_with_demo_server;

/// A reply to a request that took this many tokens.
fn reply(message: Value, tokens: u32) -> (&'static str, String) {
    let usage = json!({"prompt_tokens": tokens, "completion_tokens": 5});
    let body = json!({"choices": [{"message": message}], "usage": usage});
    ("200 OK", body.to_string())
}

fn says(content: &str, tokens: u32) -> (&'static str, String) {
    reply(json!({ "content": content }), tokens)
}

/// A call with this number in its arguments and in its id. The comment takes about 3,000
/// tokens, so that the part to keep, a quarter of the limit, has room for one step only.
fn adds(number: u32, tokens: u32) -> (&'static str, String) {
    let arguments = json!({"a": number, "b": 0}).to_string();
    let call = json!({
        "id": format!("call-{number}"),
        "type": "function",
        "function": {"name": "demo__add", "arguments": arguments}
    });
    let comment = "Let me add. ".repeat(750);
    reply(json!({"content": comment, "tool_calls": [call]}), tokens)
}

/// With a context of 20,000 tokens the limit is 10,000 during a run and 8,000 between runs.
fn run(directory: &Path, server: &MockServer, input: &str) -> Output {
    let env_file = directory.join(".env");
    std::fs::write(env_file, "AGENT_CONTEXT_SIZE=20000").unwrap();
    converse(directory, server, input)
}

fn directory(name: &str) -> PathBuf {
    directory_with_demo_server(&format!("context_{name}"))
}

/// The messages of the request with this number, after checking that a server would accept
/// their order: each result belongs to a call just before it, and no role follows itself.
fn messages(requests: &[Value], number: usize) -> Vec<Value> {
    let messages = requests[number - 1]["messages"].as_array().unwrap().clone();
    let mut open: Vec<Value> = Vec::new();
    let mut previous = Value::Null;
    for message in &messages {
        if message["role"] == "tool" {
            let id = &message["tool_call_id"];
            assert!(open.contains(id), "no call for {id} in {messages:#?}");
            open.retain(|call| call != id);
        } else {
            assert!(open.is_empty(), "no result for {open:?}");
            assert_ne!(message["role"], previous, "{messages:#?}");
            let calls = message["tool_calls"].as_array().into_iter().flatten();
            open = calls.map(|call| call["id"].clone()).collect();
        }
        previous = message["role"].clone();
    }
    messages
}

fn requests(server: &MockServer, count: usize) -> Vec<Value> {
    (0..count).map(|_| server.request().body).collect()
}

fn text(message: &Value) -> &str {
    message["content"].as_str().unwrap_or_default()
}

#[test]
fn summarizes_the_earlier_steps_of_a_run_that_gets_too_long() {
    let server = MockServer::replying_in_turn(vec![
        adds(1, 3000),
        adds(2, 11_000),
        says("One plus nothing is one.", 11_100),
        says("Done.", 900),
    ]);

    let output = run(&directory("during"), &server, "y\ny\n");

    assert_eq!(stdout(&output), "Done.\n", "{}", stderr(&output));
    assert!(stderr(&output).contains("is being summarized"));
    let requests = requests(&server, 4);
    let asked = messages(&requests, 3);
    assert!(text(asked.last().unwrap()).starts_with("2\n\nThe conversation has become long"));
    assert_eq!(requests[2]["tool_choice"], "none");
    let after = messages(&requests, 4);
    let roles: Vec<&Value> = after.iter().map(|message| &message["role"]).collect();
    assert_eq!(roles, ["system", "user", "assistant", "tool"]);
    assert_eq!(text(&after[1]), "What is BGP?");
    assert!(text(&after[2]).contains("One plus nothing is one."));
    assert_eq!(after[2]["tool_calls"][0]["id"], "call-2");
    assert_eq!(text(&after[3]), "2");
}

#[test]
fn summarizes_between_runs_at_a_lower_size_and_keeps_what_the_user_said() {
    let server = MockServer::replying_in_turn(vec![
        says("First answer.", 100),
        says("Second answer.", 9000),
        says("We talked about BGP.", 9100),
        says("Third answer.", 500),
    ]);

    let output = run(&directory("between"), &server, "Two?\nThree?\n");

    assert_eq!(
        stdout(&output),
        "First answer.\nSecond answer.\nThird answer.\n"
    );
    let requests = requests(&server, 4);
    let asked = messages(&requests, 3);
    assert_eq!(text(&asked[4]), "Second answer.");
    assert!(text(&asked[5]).starts_with("The conversation has become long"));
    let after = messages(&requests, 4);
    assert_eq!(after.len(), 4);
    assert_eq!(text(&after[1]), "Two?");
    let kept = text(&after[2]);
    assert!(kept.contains("> What is BGP?"), "{kept}");
    assert!(kept.contains("We talked about BGP."), "{kept}");
    assert!(kept.ends_with("Second answer."), "{kept}");
    assert_eq!(text(&after[3]), "Three?");
}

// The second step brings the estimate to about 9,000, between the two limits.
#[test]
fn does_not_summarize_during_a_run_at_the_size_for_between_runs() {
    let server =
        MockServer::replying_in_turn(vec![adds(1, 3000), adds(2, 6000), says("Done.", 9000)]);

    let output = run(&directory("below"), &server, "y\ny\n");

    assert_eq!(stdout(&output), "Done.\n");
    assert_eq!(messages(&requests(&server, 3), 3).len(), 6);
}

#[test]
fn does_not_summarize_again_at_once_when_that_did_not_help() {
    let server = MockServer::replying_in_turn(vec![
        adds(1, 3000),
        adds(2, 11_000),
        says("Summary.", 11_100),
        adds(3, 10_500),
        says("Done.", 10_600),
    ]);
    let directory = directory("again");
    // The user's own message stays, and is above the limit by itself.
    let question = "BGP? ".repeat(7000);
    std::fs::write(directory.join(".env"), "AGENT_CONTEXT_SIZE=20000").unwrap();

    let output = converse_with(&[&question], &directory, &server, "y\ny\ny\n");

    assert_eq!(stdout(&output), "Done.\n", "{}", stderr(&output));
}

#[test]
fn keeps_the_conversation_as_it_is_without_a_usable_summary() {
    for (name, failure) in [
        ("calls", adds(9, 11_100)),
        ("fails", ("500 Internal Server Error", "{}".to_string())),
    ] {
        let server = MockServer::replying_in_turn(vec![
            adds(1, 3000),
            adds(2, 11_000),
            failure,
            says("Done.", 11_100),
        ]);

        let output = run(&directory(name), &server, "y\ny\n");

        assert_eq!(stdout(&output), "Done.\n", "{}", stderr(&output));
        let after = messages(&requests(&server, 4), 4);
        assert_eq!(after.len(), 6);
        assert_eq!(text(&after[5]), "2");
    }
}

#[test]
fn returns_to_the_conversation_before_a_run_that_fails_after_a_summary() {
    let server = MockServer::replying_in_turn(vec![
        says("First answer.", 100),
        adds(1, 3000),
        adds(2, 11_000),
        says("Summary.", 11_100),
        ("500 Internal Server Error", "{}".to_string()),
        says("Third answer.", 200),
    ]);

    let output = run(&directory("failed_run"), &server, "Two?\ny\ny\nThree?\n");

    assert_eq!(stdout(&output), "First answer.\nThird answer.\n");
    let after = messages(&requests(&server, 6), 6);
    let texts: Vec<&str> = after[1..].iter().map(text).collect();
    assert_eq!(texts, ["What is BGP?", "First answer.", "Three?"]);
}

#[test]
fn allows_only_calls_again_whose_result_is_no_longer_shown() {
    let server = MockServer::replying_in_turn(vec![
        adds(1, 3000),
        adds(2, 11_000),
        says("Summary.", 11_100),
        adds(1, 900),
        adds(2, 1000),
        says("Done.", 1100),
    ]);

    let output = run(&directory("repeat"), &server, "y\ny\ny\n");

    assert_eq!(stdout(&output), "Done.\n", "{}", stderr(&output));
    let requests = requests(&server, 6);
    assert_eq!(text(messages(&requests, 5).last().unwrap()), "1");
    let last = messages(&requests, 6);
    assert!(text(last.last().unwrap()).contains("already made this exact call"));
}

#[test]
fn estimates_the_size_when_the_server_does_not_report_it() {
    let unmeasured = |content: &str| {
        let body = json!({"choices": [{"message": {"content": content}}]});
        ("200 OK", body.to_string())
    };
    let server = MockServer::replying_in_turn(vec![
        unmeasured("First answer."),
        unmeasured(&"long ".repeat(6000)),
        unmeasured("Summary."),
        unmeasured("Third answer."),
    ]);

    let output = run(&directory("unmeasured"), &server, "Two?\nThree?\n");

    assert!(stdout(&output).ends_with("Third answer.\n"));
    assert_eq!(messages(&requests(&server, 4), 4).len(), 4);
}

#[test]
fn shows_the_summary_when_verbose() {
    let server = MockServer::replying_in_turn(vec![
        says("First answer.", 100),
        says("Second answer.", 9000),
        says("We talked about BGP.", 9100),
        says("Third answer.", 500),
    ]);
    let directory = directory("verbose");
    std::fs::write(directory.join(".env"), "AGENT_CONTEXT_SIZE=20000").unwrap();

    let args = ["-v", "What is BGP?"];
    let output = converse_with(&args, &directory, &server, "Two?\nThree?\n");

    let stderr = stderr(&output);
    assert!(stderr.contains("We talked about BGP."), "{stderr}");
    assert!(stderr.contains("You: Three?"), "{stderr}");
}

#[test]
fn says_which_limit_is_used_and_that_it_is_a_default() {
    for (size, limit) in [
        ("", "64000"),
        ("128000", "64000"),
        ("1048576", "100000"),
        ("20000", "10000"),
    ] {
        let server = MockServer::replying("200 OK", ANSWER);
        let output = ragent(
            &["What is BGP?"],
            &[
                ("AGENT_BASE_URL", &server.base_url),
                ("AGENT_MODEL", "test-model"),
                ("AGENT_CONTEXT_SIZE", size),
            ],
        );

        let stderr = stderr(&output);
        assert!(
            stderr.contains(&format!("above {limit} tokens")),
            "{stderr}"
        );
        assert!(stderr.contains("not calibrated for test-model"), "{stderr}");
    }
}

#[test]
fn explains_an_invalid_context_size() {
    for size in ["1M", "0", "-5"] {
        let env = [
            ("AGENT_BASE_URL", "http://127.0.0.1:9/v1"),
            ("AGENT_MODEL", "test-model"),
            ("AGENT_CONTEXT_SIZE", size),
        ];
        assert_fails_with(&ragent(&["What is BGP?"], &env), "AGENT_CONTEXT_SIZE");
    }
}
