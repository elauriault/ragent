use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::support::*;

/// Creates a directory whose `mcp.json` holds these servers. The name must be unique per test.
fn directory_with_servers(name: &str, servers: Value) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&directory).unwrap();
    let config = json!({ "mcpServers": servers }).to_string();
    fs::write(directory.join("mcp.json"), config).unwrap();
    directory
}

pub fn directory_with_demo_server(name: &str) -> PathBuf {
    let demo_server = Path::new(env!("CARGO_BIN_EXE_ragent"))
        .with_file_name("examples")
        .join("demo_server");
    directory_with_servers(
        name,
        json!({"demo": {"command": demo_server, "env": {"DEMO_COLOR": "blue"}}}),
    )
}

fn calls(calls: &[(&str, Value)]) -> (&'static str, String) {
    let calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(index, (name, arguments))| {
            json!({
                "id": format!("call-{index}"),
                "type": "function",
                "function": {"name": name, "arguments": arguments.to_string()}
            })
        })
        .collect();
    let reply = json!({"choices": [{"message": {"content": null, "tool_calls": calls}}]});
    ("200 OK", reply.to_string())
}

fn answer() -> (&'static str, String) {
    ("200 OK", ANSWER.to_string())
}

/// What the servers wrote to their standard error. The demo server reports each tool it runs.
fn server_log(directory: &Path) -> String {
    fs::read_to_string(directory.join("mcp.log")).unwrap()
}

/// The results of the tool calls, as sent back to the model in its second request.
fn tool_results(server: &MockServer) -> Vec<String> {
    server.request();
    server.request().body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| message["content"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn offers_the_tools_of_the_configured_servers_to_the_model() {
    let server = MockServer::replying("200 OK", ANSWER);

    converse(&directory_with_demo_server("offers_tools"), &server, "");

    let body = server.request().body;
    let add = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "demo__add")
        .unwrap();
    assert_eq!(add["type"], "function");
    assert_eq!(add["function"]["description"], "Add two numbers");
    assert_eq!(add["function"]["parameters"]["required"], json!(["a", "b"]));
    let instructions = body["messages"][0]["content"].as_str().unwrap();
    assert!(instructions.starts_with(SYSTEM_PROMPT.trim_end()));
    assert!(instructions.contains(TOOLS_PROMPT.trim_end()));
}

#[test]
fn runs_an_approved_call_and_sends_the_result_to_the_model() {
    let call = calls(&[("demo__add", json!({"a": 2, "b": 3}))]);
    let server = MockServer::replying_in_turn(vec![call, answer()]);

    let output = converse(&directory_with_demo_server("approved"), &server, "y\n");

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "A routing protocol.\n");
    server.request();
    let messages = &server.request().body["messages"];
    assert_eq!(messages[2]["tool_calls"][0]["id"], "call-0");
    assert_eq!(messages[2]["tool_calls"][0]["type"], "function");
    assert_eq!(
        messages[3],
        json!({"role": "tool", "tool_call_id": "call-0", "content": "5"})
    );
}

fn picture(number: u32) -> (&'static str, Value) {
    ("demo__show_picture", json!({ "number": number }))
}

#[test]
fn shows_the_model_an_image_from_a_tool() {
    let server = MockServer::replying_in_turn(vec![calls(&[picture(1)]), answer()]);

    converse(&directory_with_demo_server("image"), &server, "y\n");

    server.request();
    let content = &server.request().body["messages"][3]["content"];
    assert_eq!(content[0], json!({"type": "text", "text": "Picture 1"}));
    assert_eq!(content[1]["type"], "image_url");
    let url = content[1]["image_url"]["url"].as_str().unwrap();
    assert!(url.starts_with("data:image/png;base64,iVBOR"), "{url}");
}

#[test]
fn asks_for_a_best_answer_after_an_image() {
    let mut replies: Vec<_> = (0..30).map(|n| calls(&[picture(n)])).collect();
    replies.push(answer());
    let server = MockServer::replying_in_turn(replies);
    let directory = directory_with_demo_server("image_last_turn");

    converse(&directory, &server, &"y\n".repeat(30));

    for _ in 0..30 {
        server.request();
    }
    let last_turn = server.request().body;
    let result = &last_turn["messages"].as_array().unwrap().last().unwrap()["content"];
    let text = result[0]["text"].as_str().unwrap();
    assert!(text.starts_with("Picture 29"), "{text}");
    assert!(text.contains("Answer now"), "{text}");
    assert_eq!(result[1]["type"], "image_url");
}

/// The images and texts of the tool results in the next request.
fn pictures_sent(server: &MockServer) -> (usize, Vec<String>) {
    let body = server.request().body;
    let messages = body["messages"].as_array().unwrap().iter();
    let mut images = 0;
    let mut texts = Vec::new();
    for message in messages.filter(|message| message["role"] == "tool") {
        match message["content"].as_array() {
            Some(parts) => {
                texts.push(parts[0]["text"].as_str().unwrap().to_string());
                images += parts.len() - 1;
            }
            None => texts.push(message["content"].as_str().unwrap().to_string()),
        }
    }
    (images, texts)
}

#[test]
fn keeps_only_the_latest_images_and_lets_the_model_get_one_again() {
    let first_nine: Vec<_> = (1..=9).map(picture).collect();
    let replies = vec![
        calls(&first_nine),
        calls(&[picture(1)]),
        calls(&[picture(1)]),
        answer(),
    ];
    let server = MockServer::replying_in_turn(replies);
    let directory = directory_with_demo_server("many_images");

    converse(&directory, &server, &"y\n".repeat(10));

    server.request();
    let (images, texts) = pictures_sent(&server);
    assert_eq!(images, 8);
    assert!(texts[0].contains("only the last 8 images"), "{texts:?}");
    assert_eq!(texts[1], "Picture 2");

    let (images, texts) = pictures_sent(&server);
    assert_eq!(images, 8);
    assert_eq!(texts[9], "Picture 1");
    assert!(texts[1].contains("only the last 8 images"), "{texts:?}");

    // This time the image is still there, so the call is a repeat.
    let (_, texts) = pictures_sent(&server);
    assert!(texts[10].contains("Not run"), "{texts:?}");
}

#[test]
fn sends_no_images_to_a_model_that_cannot_see_them() {
    let replies = vec![calls(&[picture(1)]), calls(&[picture(1)]), answer()];
    let server = MockServer::replying_in_turn(replies);
    let directory = directory_with_demo_server("no_images");
    fs::write(directory.join(".env"), "AGENT_MAX_IMAGES=0").unwrap();

    converse(&directory, &server, "y\n");

    server.request();
    let (images, texts) = pictures_sent(&server);
    assert_eq!(images, 0);
    assert!(texts[0].contains("you cannot see images"), "{texts:?}");
    let (_, texts) = pictures_sent(&server);
    assert!(texts[1].contains("Not run"), "{texts:?}");
}

#[test]
fn reminds_the_model_of_its_reasoning_until_it_has_answered() {
    let mut replies = Vec::new();
    for field in ["reasoning_content", "reasoning"] {
        let (status, body) = calls(&[("demo__add", json!({"a": 2, "b": 3}))]);
        let mut body: Value = serde_json::from_str(&body).unwrap();
        body["choices"][0]["message"][field] = json!("I need the sum first.");
        replies.extend([(status, body.to_string()), answer()]);
    }
    let server = MockServer::replying_exactly(replies);
    let directory = directory_with_demo_server("reasoning");

    converse(&directory, &server, "y\nWhich port?\ny\n");

    let reasoning_sent = || -> Vec<Value> {
        let body = server.request().body;
        let messages = body["messages"].as_array().unwrap().iter();
        messages
            .filter_map(|message| message.get("reasoning_content").cloned())
            .collect()
    };
    assert!(reasoning_sent().is_empty());
    assert_eq!(reasoning_sent(), ["I need the sum first."]);
    assert!(reasoning_sent().is_empty());
    assert_eq!(reasoning_sent(), ["I need the sum first."]);
}

#[test]
fn shows_the_tool_and_its_arguments_before_asking() {
    let call = calls(&[("demo__add", json!({"a": 2, "b": 3}))]);
    let server = MockServer::replying_in_turn(vec![call, answer()]);

    let directory = directory_with_demo_server("shows_call");

    let output = converse(&directory, &server, "y\n");

    let stderr = stderr(&output);
    let question = stderr.find("Allow?").unwrap();
    assert!(stderr[..question].contains("demo__add"));
    assert!(stderr[..question].contains("\"a\": 2"));
    assert!(server_log(&directory).contains("running add"));
    assert!(!stderr.contains("running add"));
}

#[test]
fn does_not_run_a_call_without_a_clear_yes() {
    for (name, input) in [
        ("denied_no", "n\n"),
        ("denied_blank", "\n"),
        ("denied_other", "yellow\n"),
        ("denied_end", ""),
    ] {
        let call = calls(&[("demo__add", json!({"a": 2, "b": 3}))]);
        let server = MockServer::replying_in_turn(vec![call, answer()]);

        let directory = directory_with_demo_server(name);
        converse(&directory, &server, input);

        assert!(
            !server_log(&directory).contains("running add"),
            "ran for {input:?}"
        );
        assert!(tool_results(&server)[0].contains("declined"));
    }
}

#[test]
fn asks_separately_about_each_call() {
    let both = calls(&[
        ("demo__add", json!({"a": 2, "b": 3})),
        ("demo__add", json!({"a": 4, "b": 5})),
    ]);
    let server = MockServer::replying_in_turn(vec![both, answer()]);

    converse(
        &directory_with_demo_server("asks_each"),
        &server,
        "yes\nno\n",
    );

    let results = tool_results(&server);
    assert_eq!(results[0], "5");
    assert!(results[1].contains("declined"));
}

#[test]
fn tells_the_model_when_a_tool_fails() {
    let call = calls(&[("demo__read_setting", json!({"name": "MISSING"}))]);
    let server = MockServer::replying_in_turn(vec![call, answer()]);

    converse(&directory_with_demo_server("tool_fails"), &server, "y\n");

    let results = tool_results(&server);
    assert!(results[0].contains("error"), "{results:?}");
    assert!(results[0].contains("MISSING is not set"), "{results:?}");
}

#[test]
fn tells_the_model_about_calls_that_cannot_be_made_without_asking_the_user() {
    let call = calls(&[
        ("demo__unknown", json!({})),
        ("demo__add", json!("not an object")),
    ]);
    let server = MockServer::replying_in_turn(vec![call, answer()]);

    let output = converse(&directory_with_demo_server("impossible"), &server, "");

    assert!(!stderr(&output).contains("Allow?"));
    let results = tool_results(&server);
    assert!(results[0].contains("no tool named"), "{results:?}");
    assert!(results[1].contains("JSON object"), "{results:?}");
}

#[test]
fn gives_servers_their_own_settings_but_not_the_api_key() {
    let call = calls(&[
        ("demo__read_setting", json!({"name": "DEMO_COLOR"})),
        ("demo__read_setting", json!({"name": "AGENT_API_KEY"})),
    ]);
    let server = MockServer::replying_in_turn(vec![call, answer()]);

    converse(
        &directory_with_demo_server("server_settings"),
        &server,
        "y\ny\n",
    );

    let results = tool_results(&server);
    assert_eq!(results[0], "blue");
    assert!(results[1].contains("AGENT_API_KEY is not set"));
}

#[test]
fn asks_for_a_best_answer_when_the_model_repeats_a_call() {
    let add = |a| ("demo__add", json!({"a": a, "b": 3}));
    let replies = vec![
        calls(&[add(2)]),
        calls(&[add(2), add(7)]),
        answer(),
        answer(),
    ];
    let server = MockServer::replying_in_turn(replies);
    let directory = directory_with_demo_server("repeats_then_answers");

    let output = converse(&directory, &server, "y\nWhich port?\n");

    assert_eq!(
        stdout(&output),
        "A routing protocol.\nA routing protocol.\n"
    );
    assert_eq!(server_log(&directory).matches("running add").count(), 1);
    assert_eq!(server.request().body.get("tool_choice"), None);
    assert_eq!(server.request().body.get("tool_choice"), None);
    let last_turn = server.request().body;
    assert_eq!(last_turn["tool_choice"], "none");
    let messages = last_turn["messages"].as_array().unwrap();
    let [.., repeated, skipped] = messages.as_slice() else {
        panic!("expected two results in: {messages:?}");
    };
    assert!(repeated["content"].as_str().unwrap().contains("Not run"));
    let skipped = skipped["content"].as_str().unwrap();
    assert!(skipped.contains("Not run"));
    assert!(skipped.contains("Answer now"));
    assert_eq!(server.request().body.get("tool_choice"), None);
}

#[test]
fn asks_for_a_best_answer_after_too_many_steps() {
    let mut replies: Vec<_> = (0..30)
        .map(|a| calls(&[("demo__add", json!({"a": a, "b": 0}))]))
        .collect();
    replies.push(answer());
    let server = MockServer::replying_in_turn(replies);
    let directory = directory_with_demo_server("many_steps_then_answers");

    let output = converse(&directory, &server, &"y\n".repeat(30));

    assert_eq!(stdout(&output), "A routing protocol.\n");
    for _ in 0..30 {
        server.request();
    }
    let last_turn = server.request().body;
    assert_eq!(last_turn["tool_choice"], "none");
    let result = last_turn["messages"].as_array().unwrap().last().unwrap();
    let result = result["content"].as_str().unwrap();
    assert!(result.starts_with("29"), "{result}");
    assert!(result.contains("Answer now"), "{result}");
}

fn says(content: &str) -> (&'static str, String) {
    let reply = json!({"choices": [{"message": {"content": content}}]});
    ("200 OK", reply.to_string())
}

#[test]
fn asks_again_when_the_model_writes_a_call_as_text() {
    for (name, text) in [
        (
            "written_invoke",
            "<\ninvoke name=\"demo__add\">\n<parameter name=\"a\">2</parameter>\n</invoke>\n5",
        ),
        (
            "written_function",
            "<tool_call>\n<function=demo__add>\n<parameter=a>\n2\n</parameter>",
        ),
        (
            "written_json",
            "<tool_call>\n{\"name\": \"demo__add\", \"arguments\": {\"a\": 2}}\n</tool_call>",
        ),
    ] {
        let server = MockServer::replying_in_turn(vec![says(text), answer()]);
        let directory = directory_with_demo_server(name);

        let output = converse_with(&["-v", "What is BGP?"], &directory, &server, "");

        assert_eq!(stdout(&output), "A routing protocol.\n", "{name}");
        assert!(stderr(&output).contains("tool call written as text"));
        assert_eq!(server.request().body, server.request().body);
    }
}

#[test]
fn fails_when_the_model_writes_a_call_as_text_twice() {
    let text = says("<tool_call><function=demo__add></function></tool_call> The sum is 5.");
    let server = MockServer::replying_in_turn(vec![text.clone(), text]);

    let output = converse(&directory_with_demo_server("written_twice"), &server, "");

    assert_fails_with(&output, "wrote a tool call as text");
}

#[test]
fn accepts_an_answer_that_only_mentions_tools() {
    let text = "Write <tool_call> or <function=lookup> and demo__add gets called.";
    let server = MockServer::replying_in_turn(vec![says(text)]);

    let output = converse(&directory_with_demo_server("mentions_tools"), &server, "");

    assert_eq!(stdout(&output), format!("{text}\n"));
}

#[test]
fn stops_when_the_model_repeats_a_call_and_still_does_not_answer() {
    let call = calls(&[("demo__add", json!({"a": 2, "b": 3}))]);
    let server = MockServer::replying_in_turn(vec![call.clone(), call.clone(), call]);

    let directory = directory_with_demo_server("repeats");

    let output = converse(&directory, &server, "y\ny\n");

    assert_fails_with(&output, "repeated the same call to demo__add");
    assert_eq!(server_log(&directory).matches("running add").count(), 1);
}

#[test]
fn stops_after_too_many_steps() {
    let replies = (0..40)
        .map(|a| calls(&[("demo__add", json!({"a": a, "b": 0}))]))
        .collect();
    let server = MockServer::replying_in_turn(replies);

    let output = converse(
        &directory_with_demo_server("too_many_steps"),
        &server,
        &"y\n".repeat(40),
    );

    assert_fails_with(&output, "no answer after 30 steps");
}

#[test]
fn explains_what_is_wrong_with_the_server_configuration() {
    let server = MockServer::replying("200 OK", ANSWER);
    let ask_with = |name, servers| converse(&directory_with_servers(name, servers), &server, "");

    let output = ask_with("invalid_server", json!({"broken": {"program": "x"}}));
    assert_fails_with(&output, "mcp.json");
    assert_fails_with(&output, "a server needs a \"command\"");

    let output = ask_with(
        "missing_program",
        json!({"broken": {"command": "/no/such"}}),
    );
    assert_fails_with(&output, "\"broken\"");
    assert_fails_with(&output, "No such file");

    let output = ask_with("not_mcp", json!({"broken": {"command": "true"}}));
    assert_fails_with(&output, "\"broken\"");

    let url = json!({"far": {"url": "https://example.com/mcp"}});
    let output = ask_with("remote_server", url);
    assert_fails_with(&output, "\"far\"");
    assert_fails_with(&output, "remote servers are not supported yet");
}

fn mcp_result(id: u32, result: Value) -> (&'static str, String) {
    let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
    ("200 OK", reply.to_string())
}

/// What an MCP server replies when a client connects and lists its tools.
fn mcp_introduction() -> Vec<(&'static str, String)> {
    let discovery = json!({
        "resultType": "complete",
        "supportedVersions": ["2026-07-28"],
        "capabilities": {"tools": {}},
        "cacheScope": "private",
        "ttlMs": 0
    });
    let tools = json!({
        "resultType": "complete",
        "tools": [{"name": "add", "description": "Add", "inputSchema": {"type": "object"}}],
        "cacheScope": "private",
        "ttlMs": 0
    });
    vec![mcp_result(0, discovery), mcp_result(1, tools)]
}

#[test]
fn uses_a_tool_of_a_server_that_listens_on_this_machine() {
    let mut replies = mcp_introduction();
    let content = json!([{"type": "text", "text": "5"}]);
    replies.push(mcp_result(
        2,
        json!({"resultType": "complete", "content": content}),
    ));
    let tools = MockServer::replying_in_turn(replies);
    let directory = directory_with_servers("http", json!({"net": {"url": tools.base_url}}));
    let call = calls(&[("net__add", json!({"a": 2, "b": 3}))]);
    let server = MockServer::replying_in_turn(vec![call, answer()]);

    let output = converse(&directory, &server, "y\n");

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(tool_results(&server), ["5"]);
    let requests = [tools.request(), tools.request(), tools.request()];
    assert_eq!(requests[2].body["method"], "tools/call");
    assert_eq!(
        requests[2].body["params"]["arguments"],
        json!({"a": 2, "b": 3})
    );
    // The model's key is no business of the servers.
    assert!(requests.iter().all(|it| it.authorization.is_none()));
}

#[test]
fn does_not_call_a_declined_tool_of_a_server_that_listens_on_this_machine() {
    let tools = MockServer::replying_in_turn(mcp_introduction());
    let directory =
        directory_with_servers("http_declined", json!({"net": {"url": tools.base_url}}));
    let call = calls(&[("net__add", json!({}))]);
    let server = MockServer::replying_in_turn(vec![call, answer()]);

    converse(&directory, &server, "n\n");

    assert!(tool_results(&server)[0].contains("declined"));
}

#[test]
fn does_not_follow_a_server_that_redirects() {
    let elsewhere = MockServer::replying_in_turn(mcp_introduction());
    let redirect: &'static str =
        format!("307 Temporary Redirect\r\nlocation: {}", elsewhere.base_url).leak();
    let tools = MockServer::replying_in_turn(vec![(redirect, "{}".to_string()); 2]);
    let directory = directory_with_servers("redirect", json!({"net": {"url": tools.base_url}}));

    let output = converse(&directory, &MockServer::replying("200 OK", ANSWER), "");

    assert_fails_with(&output, "\"net\"");
}

#[test]
fn says_when_a_server_on_this_machine_is_not_running() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let url = format!("http://127.0.0.1:{port}/mcp");
    let directory = directory_with_servers("not_running", json!({"net": {"url": url}}));

    let output = converse(&directory, &MockServer::replying("200 OK", ANSWER), "");

    assert_fails_with(
        &output,
        &format!("cannot reach MCP server \"net\" at {url}"),
    );
}
