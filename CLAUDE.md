# Rust AI Agent

An AI agent written in Rust. It sends a prompt to an LLM, lets the model call tools (first tool: run Python code), feeds the results back, and loops until the task is done.

## Architecture

- The LLM is an open model on our own cluster, behind an OpenAI-compatible chat completions endpoint.
- Base URL, model name and API key come from environment variables: `AGENT_BASE_URL`, `AGENT_MODEL`, `AGENT_API_KEY`. Never hardcode them. Switching models must not require a code change.
- HTTP uses `reqwest`, JSON uses `serde` and `serde_json`. Do not add an LLM SDK or agent framework.
- Tools come from MCP servers, through the official `rmcp` SDK. Only local servers are supported for now. Keep everything outside `connect` in `src/mcp.rs` independent of how a server is reached, so that remote servers can be added there.
- The user approves every tool call. Do not add a way around this without asking me.
- Model-generated Python runs only in a sandbox, never directly on the host. It needs a timeout, an output size limit, and no network by default. Ask me which sandbox to use before implementing it.
- The agent loop has a maximum number of iterations and stops calling tools when the model repeats the same tool call with the same arguments. In both cases the model gets one last turn without tools to give its best answer.

## Roadmap

This is tentative. We agree on the next step in conversation, so do not start one that I have not asked for.

1. Done: send one prompt to the endpoint and print the reply.
2. Done: hold a conversation, with a system prompt.
3. Done: call tools from local MCP servers in a loop until the model gives a final answer.
4. Run Python in a sandbox, possibly as an MCP server.
5. Add reflection on the results of its actions.

## Working rules

- Work in small increments, one logical change per commit.
- If a request is ambiguous, or you are less than 95% sure of the solution, ask before writing code.
- Prefer the standard library. Ask before adding any dependency not named in this file.
- Every behaviour change comes with a test. Tests must not call the real endpoint; use a local mock server.
- Never weaken, skip or delete a test to make a check pass.
- Comment only what is not obvious from the code.

## Checks before every commit

Run all three and fix any failure before committing:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

Never bypass git hooks with `--no-verify`.

## Commits

- Short imperative subject line, with a body only when the reason is not obvious.
- No mention of AI, Claude or any assistant, and no co-author trailers for them.
- Never commit secrets or `.env` files.

## Communication

- I often work by voice. End each step with a short plain-language summary: what changed, whether the checks passed, and what behaviour I should verify.
- Shell commands you give me to run must work in fish. Use bash for your own tool calls.
- Do not use em dashes or emoticons.
