# ragent

An AI agent written in Rust. See [CLAUDE.md](CLAUDE.md) for the architecture, roadmap and working rules.

## Setup after a fresh clone

Git does not enable tracked hooks by itself. Run this once per clone:

```
git config core.hooksPath .githooks
```

The pre-commit hook then runs the format, lint and test checks on the staged files, and blocks the commit if any of them fails.

## Usage

Copy the example settings and fill in the model server's URL, the model name and, if needed, the API key:

```
cp .env.example .env
```

`.env` is read from the current directory and is ignored by Git. Then ask a question:

```
cargo run -- "What is BGP?"
```

You can then reply to continue the conversation. Press Ctrl+D to end it. In a script, add `< /dev/null` to get one answer and exit.

The instructions given to the model are in [prompts/system.md](prompts/system.md). Rebuild after changing them.

Answers go to standard output. Errors go to standard error. If the first question fails, the exit code is non-zero; a later failure is reported and you can try again.
