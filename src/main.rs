mod agent;
mod calibration;
mod chat;
mod clock;
mod config;
mod context;
mod mcp;
mod stream;
mod terminal;
mod trace;

use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Result, bail};

use agent::Agent;
use config::Config;
use mcp::ToolBox;
use terminal::Terminal;
use trace::{Trace, Verbosity};

// Generous, because a self-hosted model can take minutes on a long answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(300);

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(&error);
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args == ["--calibrate"] {
        return calibration::run(&Config::load()?).await;
    }
    let options = options_from(args)?;
    let config = Config::load()?;
    let trace = Trace::new(options.verbosity);
    if let Some(caveat) = config.context_limit.caveat(&config.model) {
        trace.notice(&caveat);
    }
    let mut agent = Agent::new(
        config,
        REPLY_TIMEOUT,
        ToolBox::open().await?,
        Terminal,
        trace,
    );
    let result = converse(&mut agent, options.question).await;
    agent.close().await;
    result
}

async fn converse(agent: &mut Agent<Terminal>, question: String) -> Result<()> {
    let answer = agent.say(question).await?;
    writeln!(io::stdout(), "{answer}")?;

    while let Some(reply) = terminal::read_reply().await? {
        match agent.say(reply).await {
            Ok(answer) => writeln!(io::stdout(), "{answer}")?,
            Err(error) => report(&error.into()),
        }
    }
    Ok(())
}

struct Options {
    question: String,
    verbosity: Verbosity,
}

fn options_from(args: Vec<OsString>) -> Result<Options> {
    let mut verbose = 0;
    let mut questions = Vec::new();
    for arg in args {
        match arg.to_string_lossy().as_ref() {
            "-v" | "--verbose" => verbose += 1,
            "-vv" => verbose += 2,
            question => questions.push(question.to_string()),
        }
    }
    let verbosity = match verbose {
        0 => Verbosity::Quiet,
        1 => Verbosity::Conversation,
        _ => Verbosity::Raw,
    };
    match questions.pop() {
        Some(question) if questions.is_empty() && !question.is_empty() => Ok(Options {
            question,
            verbosity,
        }),
        _ => bail!("usage: ragent [-v | -vv] \"<question>\"\n       ragent --calibrate"),
    }
}

/// Shows an error with its causes, since the useful detail is often the last one.
fn report(error: &anyhow::Error) {
    eprintln!("error: {error:#}");
}
