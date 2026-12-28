use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

pub struct RecordedRequest {
    pub request_line: String,
    pub authorization: Option<String>,
    pub body: serde_json::Value,
}

/// A local HTTP server that sends its replies in order and records each request.
pub struct MockServer {
    pub base_url: String,
    requests: Receiver<RecordedRequest>,
}

impl MockServer {
    pub fn replying(status: &'static str, body: &'static str) -> Self {
        Self::replying_in_turn(vec![(status, body)])
    }

    pub fn replying_in_turn(replies: Vec<(&'static str, &'static str)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (sender, requests) = mpsc::channel();

        thread::spawn(move || {
            for (status, body) in replies {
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

                let length = body.len();
                write!(
                reader.get_mut(),
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
            )
            .unwrap();

                sender
                    .send(RecordedRequest {
                        request_line: request_line.trim_end().to_string(),
                        authorization,
                        body: serde_json::from_slice(&request_body).unwrap(),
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
