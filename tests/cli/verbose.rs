use std::path::Path;
use std::process::Output;

use serde_json::json;

use crate::support::*;
use crate::tools::directory_with_demo_server;

fn ask_verbosely(args: &[&str], server: &MockServer, input: &str) -> Output {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR"));
    converse_with(args, directory, server, input)
}

#[test]
fn shows_the_request_and_the_raw_reply() {
    for args in [["-vv", "What is BGP?"], ["What is BGP?", "-vv"]] {
        let server = MockServer::replying("200 OK", ANSWER);

        let output = ask_verbosely(&args, &server, "");

        let stderr = stderr(&output);
        let reply = stderr.find("reply 1").unwrap();
        assert!(stderr[..reply].contains("request 1"));
        assert!(stderr[..reply].contains("\"model\": \"test-model\""));
        assert!(stderr[..reply].contains("\"content\": \"What is BGP?\""));
        assert!(stderr[reply..].contains("200 OK"));
        assert!(stderr[reply..].contains("\"role\": \"assistant\""));
        assert_eq!(stdout(&output), "A routing protocol.\n");
    }
}

#[test]
fn never_shows_the_api_key() {
    let server = MockServer::replying("200 OK", ANSWER);

    let output = ask_verbosely(&["-vv", "What is BGP?"], &server, "");

    let request = server.request();
    assert_eq!(request.authorization.as_deref(), Some("Bearer test-key"));
    assert!(!stderr(&output).contains("test-key"));
}

#[test]
fn tells_the_exchange_as_a_conversation() {
    for flag in ["-v", "--verbose"] {
        let call = json!({"choices": [{"message": {
            "content": null,
            "reasoning_content": "I should add these.",
            "tool_calls": [{"id": "call-0", "type": "function", "function": {
                "name": "demo__add", "arguments": "{\"a\": 2, \"b\": 3}"
            }}]
        }}]});
        let replies = vec![("200 OK", call.to_string()), ("200 OK", ANSWER.to_string())];
        let server = MockServer::replying_in_turn(replies);
        let directory = directory_with_demo_server(&format!("conversation{flag}"));

        let output = converse_with(&[flag, "What is BGP?"], &directory, &server, "y\n");

        let stderr = stderr(&output);
        let mut rest = stderr.as_str();
        for expected in [
            "request 1: 2 messages",
            "Tools: demo__add, demo__read_setting",
            "You: What is BGP?",
            "reply 1: 200 OK",
            "Thinking: I should add these.",
            "Model calls demo__add {\"a\": 2, \"b\": 3}",
            "request 2: 4 messages, 2 new",
            "Result of demo__add: 5",
            "reply 2: 200 OK",
        ] {
            let position = rest.find(expected);
            assert!(
                position.is_some(),
                "expected {expected:?} next in: {stderr}"
            );
            rest = &rest[position.unwrap()..];
        }
        assert!(!stderr.contains("\"role\""));
        assert!(!stderr.contains('\u{1b}'), "colours outside a terminal");
        assert!(!stderr.contains(SYSTEM_PROMPT.lines().next().unwrap()));
        assert_eq!(stdout(&output), "A routing protocol.\n");
    }
}

#[test]
fn keeps_the_conversation_readable_after_a_failure() {
    let answer = || ("200 OK", ANSWER.to_string());
    let failure = ("503 Service Unavailable", "busy".to_string());
    let server = MockServer::replying_in_turn(vec![answer(), failure, answer()]);

    let output = ask_verbosely(&["-v", "What is BGP?"], &server, "Which port?\nWhy?\n");

    let stderr = stderr(&output);
    let second = stderr.find("request 2").unwrap();
    let third = stderr.find("request 3").unwrap();
    assert!(!stderr[second..].contains("What is BGP?"));
    assert!(stderr[second..third].contains("You: Which port?"));
    assert!(stderr[second..third].contains("Error: busy"));
    assert!(stderr[third..].contains("You: Why?"));
}

#[test]
fn shows_the_whole_context_every_time_when_doubly_verbose() {
    for flags in [&["-vv"][..], &["-v", "-v"], &["--verbose", "--verbose"]] {
        let answer = || ("200 OK", ANSWER.to_string());
        let server = MockServer::replying_in_turn(vec![answer(), answer()]);
        let args = [flags, &["What is BGP?"]].concat();

        let output = ask_verbosely(&args, &server, "Which port?\n");

        let stderr = stderr(&output);
        let second = &stderr[stderr.find("request 2").unwrap()..];
        assert!(second.contains("4 messages, 2 new"));
        assert!(second.contains("\"model\": \"test-model\""));
        assert!(second.contains("\"content\": \"What is BGP?\""));
        assert!(second.contains("\"content\": \"Which port?\""));
    }
}

#[test]
fn shows_what_arrived_of_a_broken_stream() {
    let piece = r#"data: {"choices":[{"delta":{"content":"A rou"}}]}"#;
    for flag in ["-v", "-vv"] {
        let server = MockServer::replying_exactly(vec![("200 OK", piece.to_string())]);

        let output = ask_verbosely(&[flag, "What is BGP?"], &server, "");

        assert!(stderr(&output).contains("reply 1: 200 OK"));
        assert!(stderr(&output).contains("A rou"));
    }
}

#[test]
fn mentions_that_it_asks_again_after_a_cut_off_reply() {
    let replies = [CUT_OFF, ANSWER].map(|body| ("200 OK", body.to_string()));
    let server = MockServer::replying_exactly(replies.to_vec());

    let output = ask_verbosely(&["-v", "What is BGP?"], &server, "");

    assert!(stderr(&output).contains("reply 1: cut off"));
    assert!(stderr(&output).contains("asking again"));
}

#[test]
fn shows_how_many_tokens_the_context_takes() {
    let body = r#"{"choices":[{"message":{"content":"Hi"}}],"usage":{"prompt_tokens":1760,"completion_tokens":65}}"#;
    let server = MockServer::replying("200 OK", body);

    let output = ask_verbosely(&["-v", "What is BGP?"], &server, "");

    assert!(stderr(&output).contains("context 1760 tokens, reply 65 tokens"));
}

#[test]
fn describes_an_image_instead_of_showing_its_data() {
    for flag in ["-v", "-vv"] {
        let call = json!({"choices": [{"message": {
            "content": null,
            "tool_calls": [{"id": "call-0", "type": "function", "function": {
                "name": "demo__show_picture", "arguments": "{\"number\": 1}"
            }}]
        }}]});
        let replies = vec![("200 OK", call.to_string()), ("200 OK", ANSWER.to_string())];
        let server = MockServer::replying_in_turn(replies);
        let directory = directory_with_demo_server(&format!("describes_image{flag}"));

        let output = converse_with(&[flag, "What is BGP?"], &directory, &server, "y\n");

        let stderr = stderr(&output);
        assert!(stderr.contains("Picture 1"), "{stderr}");
        assert!(stderr.contains("image/png, 0.1 kB"), "{stderr}");
        assert!(!stderr.contains("iVBOR"), "{stderr}");
    }
}
