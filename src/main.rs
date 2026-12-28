mod agent;
mod chat;
mod clock;
mod config;
mod mcp;
mod terminal;
mod trace;

use std::env;
use std::error::Error;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use agent::Agent;
use config::Config;
use mcp::ToolBox;
use terminal::Terminal;
use trace::Trace;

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
    let options = options_from_args()?;
    let config = Config::load()?;
    let mut agent = Agent::new(
        config,
        REPLY_TIMEOUT,
        ToolBox::open().await?,
        Terminal,
        Trace::new(options.debug),
    );
    let result = converse(&mut agent, options.question).await;
    agent.close().await;
    result
}

async fn converse(agent: &mut Agent<Terminal>, question: String) -> Result<(), Box<dyn Error>> {
    let answer = agent.say(question).await?;
    writeln!(io::stdout(), "{answer}")?;

    while let Some(reply) = terminal::read_reply().await? {
        match agent.say(reply).await {
            Ok(answer) => writeln!(io::stdout(), "{answer}")?,
            Err(error) => eprintln!("error: {}", describe(&error)),
        }
    }
    Ok(())
}

struct Options {
    question: String,
    debug: bool,
}

fn options_from_args() -> Result<Options, &'static str> {
    let (flags, questions): (Vec<_>, Vec<_>) = env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .partition(|arg| arg == "-d" || arg == "--debug");
    match questions.as_slice() {
        [question] if !question.is_empty() => Ok(Options {
            question: question.clone(),
            debug: !flags.is_empty(),
        }),
        _ => Err("usage: ragent [-d | --debug] \"<question>\""),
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
