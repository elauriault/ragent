use std::path::Path;
use std::process::Output;

use crate::support::*;

fn debug(args: &[&str], server: &MockServer, input: &str) -> Output {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR"));
    converse_with(args, directory, server, input)
}

#[test]
fn shows_the_request_and_the_raw_reply() {
    for args in [["-d", "What is BGP?"], ["What is BGP?", "--debug"]] {
        let server = MockServer::replying("200 OK", ANSWER);

        let output = debug(&args, &server, "");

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

    let output = debug(&["-d", "What is BGP?"], &server, "");

    let request = server.request();
    assert_eq!(request.authorization.as_deref(), Some("Bearer test-key"));
    assert!(!stderr(&output).contains("test-key"));
}

#[test]
fn shows_only_what_is_new_in_later_requests() {
    let answer = || ("200 OK", ANSWER.to_string());
    let failure = ("503 Service Unavailable", "busy".to_string());
    let server = MockServer::replying_in_turn(vec![answer(), failure, answer()]);

    let output = debug(&["-d", "What is BGP?"], &server, "Which port?\nWhy?\n");

    let stderr = stderr(&output);
    let second = stderr.find("request 2").unwrap();
    let third = stderr.find("request 3").unwrap();
    assert!(!stderr[second..].contains("What is BGP?"));
    assert!(stderr[second..third].contains("\"content\": \"Which port?\""));
    assert!(stderr[second..third].contains("busy"));
    assert!(stderr[third..].contains("\"content\": \"Why?\""));
}
