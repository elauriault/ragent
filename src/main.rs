mod agent;
mod chat;
mod clock;
mod config;
mod mcp;
mod terminal;

use std::env;
use std::error::Error;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use agent::Agent;
use config::Config;
use mcp::ToolBox;
use terminal::Terminal;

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
    let config = Config::load()?;
    let mut agent = Agent::new(config, REPLY_TIMEOUT, ToolBox::open().await?, Terminal);
    let result = converse(&mut agent, question).await;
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
