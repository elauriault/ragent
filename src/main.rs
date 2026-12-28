mod chat;
mod config;

use std::env;
use std::error::Error;
use std::io::{self, BufRead, IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;

use chat::Conversation;
use config::Config;

// Generous, because a self-hosted model can take minutes on a long answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(300);

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {}", describe(error.as_ref()));
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn Error>> {
    let question = question_from_args()?;
    let mut conversation = Conversation::new(Config::load()?, REPLY_TIMEOUT);
    let answer = conversation.say(question).await?;
    writeln!(io::stdout(), "{answer}")?;

    // Blocking on input is fine here: nothing else runs while waiting for the user.
    while let Some(reply) = read_reply()? {
        match conversation.say(reply).await {
            Ok(answer) => writeln!(io::stdout(), "{answer}")?,
            Err(error) => eprintln!("error: {}", describe(&error)),
        }
    }
    Ok(())
}

/// Reads the next line that is not blank, or `None` at the end of the input.
fn read_reply() -> io::Result<Option<String>> {
    let mut input = io::stdin().lock();
    loop {
        if input.is_terminal() {
            eprint!("\n(Ctrl+D to end) > ");
        }
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let reply = line.trim();
        if !reply.is_empty() {
            return Ok(Some(reply.to_string()));
        }
    }
}

fn question_from_args() -> Result<String, &'static str> {
    let mut args = env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(question), None) if !question.is_empty() => {
            Ok(question.to_string_lossy().into_owned())
        }
        _ => Err("usage: ragent \"<question>\""),
    }
}

/// Joins an error with its causes, since the useful detail is often the last one.
fn describe(error: &dyn Error) -> String {
    let mut description = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        description.push_str(&format!(": {error}"));
        cause = error.source();
    }
    description
}
