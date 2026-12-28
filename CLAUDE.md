# Rust AI Agent

An AI agent written in Rust. It sends a prompt to an LLM, lets the model call tools (first tool: run Python code), feeds the results back, and loops until the task is done.

## Architecture

- The LLM is an open model on our own cluster, behind an OpenAI-compatible chat completions endpoint.
- Base URL, model name and API key come from environment variables: `AGENT_BASE_URL`, `AGENT_MODEL`, `AGENT_API_KEY`. Never hardcode them. Switching models must not require a code change.
- HTTP uses `reqwest`, JSON uses `serde` and `serde_json`. Do not add an LLM SDK or agent framework.
- Model-generated Python runs only in a sandbox, never directly on the host. It needs a timeout, an output size limit, and no network by default. Ask me which sandbox to use before implementing it.
- The agent loop has a maximum number of iterations and stops when the model repeats the same tool call with the same arguments.

## Roadmap

Do these in order. Do not start a step until I confirm the previous one.

1. Send one prompt to the endpoint and print the reply.
2. Hold a conversation: a system prompt, and replies that carry the earlier messages.
3. Add the sandboxed Python tool.
4. Loop: send tool results back until the model gives a final answer.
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
