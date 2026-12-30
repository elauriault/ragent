use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::{Value, json};

use crate::support::*;

fn directory(name: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("calibration_{name}"));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(".env"), "AGENT_CONTEXT_SIZE=100000").unwrap();
    directory
}

fn tokens_in(request: &Value) -> usize {
    request["messages"][0]["content"].as_str().unwrap().len() / 4
}

/// Answers the questions as a model with a perfect memory would.
fn answer(request: &Value) -> (&'static str, String) {
    let text = request["messages"][0]["content"].as_str().unwrap();
    let (text, questions) = text.split_once("Answer these questions").unwrap();
    let facts: HashMap<&str, &str> = text
        .split(['.', '\n'])
        .flat_map(|sentence| {
            [" is kept in ", " looks after ", " has a house in "]
                .iter()
                .filter_map(|verb| sentence.trim().split_once(verb))
                .map(|(who, what)| match what.strip_prefix("the ") {
                    Some(object) => (object, who),
                    None => (who.trim_start_matches("The "), what),
                })
        })
        .collect();
    let lines: Vec<String> = questions
        .lines()
        .filter_map(|line| line.split_once(": In which town "))
        .map(|(number, question)| {
            let object = question.split("the ").last().unwrap();
            let object: Vec<&str> = object.split([' ', '?']).take(2).collect();
            let found = facts[object.join(" ").as_str()];
            let town = facts.get(found).unwrap_or(&found);
            format!("{number}: {town}")
        })
        .collect();
    assert_eq!(lines.len(), 20);
    says(&lines.join("\n"), request)
}

fn says(content: &str, request: &Value) -> (&'static str, String) {
    let body = json!({
        "choices": [{"message": {"content": content}}],
        "usage": {"prompt_tokens": tokens_in(request), "completion_tokens": 5}
    });
    ("200 OK", body.to_string())
}

fn calibrate(directory: &Path, server: &MockServer) -> Output {
    converse_with(&["--calibrate"], directory, server, "y\n")
}

fn saved(directory: &Path) -> Value {
    let contents = fs::read_to_string(directory.join("calibration.json")).unwrap();
    serde_json::from_str(&contents).unwrap()
}

fn assert_near(tokens: &Value, expected: u64) {
    let tokens = tokens.as_u64().unwrap();
    assert!(tokens.abs_diff(expected) < expected / 20, "{tokens}");
}

#[test]
fn saves_a_little_less_than_the_last_size_that_went_well() {
    let directory = directory("limited");
    let server = MockServer::computing(|request| match tokens_in(request) {
        0..50_000 => answer(request),
        _ => says("1: Nowhere", request),
    });

    let output = calibrate(&directory, &server);

    assert!(output.status.success(), "{}", stderr(&output));
    let entry = &saved(&directory)[0];
    assert_eq!(entry["model"], "test-model");
    assert_near(&entry["tokens"], 32_000 / 10 * 9);
    let stdout = stdout(&output);
    assert_eq!(stdout.matches("20 of 20 correct").count(), 2, "{stdout}");
    // A second try at the size that failed, and no larger size after that.
    assert_eq!(stdout.matches("0 of 20 correct").count(), 4, "{stdout}");
}

#[test]
fn stops_at_the_size_of_the_context() {
    let directory = directory("whole");

    calibrate(&directory, &MockServer::computing(answer));

    assert_near(&saved(&directory)[0]["tokens"], 80_000 / 10 * 9);
}

#[test]
fn keeps_the_last_good_size_when_a_longer_text_is_refused() {
    let directory = directory("refused");
    let server = MockServer::computing(|request| match tokens_in(request) {
        0..30_000 => answer(request),
        _ => ("400 Bad Request", "too long".to_string()),
    });

    let output = calibrate(&directory, &server);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("too long"));
    // The first text is longer than planned, because it takes fewer characters per token
    // here than usual. What counts is the size that the server reported.
    assert_near(&saved(&directory)[0]["tokens"], 18_000 / 10 * 9);
}

#[test]
fn saves_nothing_when_even_the_shortest_text_fails() {
    for (name, status) in [("bad", "200 OK"), ("down", "401 Unauthorized")] {
        let directory = directory(name);
        let server = MockServer::computing(move |request| (status, says("?", request).1));

        let output = calibrate(&directory, &server);

        assert_eq!(output.status.code(), Some(1));
        assert!(!directory.join("calibration.json").exists());
    }
}

#[test]
fn asks_before_it_sends_anything() {
    let directory = directory("declined");
    let server = MockServer::computing(|_| panic!("nothing should be sent"));

    let output = converse_with(&["--calibrate"], &directory, &server, "\n");

    assert!(output.status.success());
    // 16,000 + 32,000 + 64,000 + 80,000
    assert!(stdout(&output).contains("about 192000 tokens"));
    assert!(!directory.join("calibration.json").exists());
}

#[test]
fn uses_the_measured_size_only_for_the_same_model_and_server() {
    let directory = directory("used");
    let server = MockServer::computing(|request| match request["messages"][1].is_null() {
        true => answer(request),
        false => ("200 OK", ANSWER.to_string()),
    });
    calibrate(&directory, &server);

    let output = converse(&directory, &server, "");
    assert_eq!(stderr(&output), "");

    let env = [
        ("AGENT_BASE_URL", server.base_url.as_str()),
        ("AGENT_MODEL", "other-model"),
    ];
    let output = ragent_in(&directory, &["What is BGP?"], &env);
    assert!(stderr(&output).contains("not calibrated for other-model"));
}

#[test]
fn keeps_other_models_when_saving_and_reports_a_broken_file() {
    let directory = directory("others");
    let file = directory.join("calibration.json");
    let other = json!([{"base_url": "http://x/v1", "model": "other", "tokens": 5000}]);
    fs::write(&file, other.to_string()).unwrap();
    for _ in 0..2 {
        calibrate(&directory, &MockServer::computing(answer));
    }
    assert_eq!(saved(&directory)[0], other[0]);

    fs::write(&file, "broken").unwrap();
    let output = converse(&directory, &MockServer::replying("200 OK", ANSWER), "");
    assert_fails_with(&output, "calibration.json is not valid");
}
