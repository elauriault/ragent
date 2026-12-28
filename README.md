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

The instructions given to the model are in [prompts/system.md](prompts/system.md), plus [prompts/tools.md](prompts/tools.md) when there are tools. Rebuild after changing them.

### Tools

`ragent` can use tools from local [MCP](https://modelcontextprotocol.io) servers. List them in `mcp.json` in the current directory. To try the harmless demo server in this repo:

```
cp mcp.example.json mcp.json
cargo run -- "Use your tool to add 1234 and 5678"
```

What the servers log goes to `mcp.log`, which is replaced on each start.

You are asked before every call, and only `y` or `yes` runs it. The servers themselves start without asking and run with your permissions, so only list servers you trust. `mcp.json` is ignored by Git because it can hold secrets.

### Seeing what the model sees

Add `-v` to follow the exchange with the model: its reasoning, the tools it calls and what they return.

```
cargo run -- -v "What is BGP?"
```

Long results are shortened. Use `-vv` to see every request and reply in full, as JSON. The headings show how the context grows, in messages and tokens.

Both use colours in a terminal. Set `NO_COLOR=1` to turn them off.

The API key is never shown, but your questions and the tool results are.

### Output

Answers go to standard output. Errors go to standard error. If the first question fails, the exit code is non-zero; a later failure is reported and you can try again.
