---
name: verify
description: Prove that a change to ragent works by running the program and observing its behaviour. Use after any behaviour change, before reporting it as done.
---

# Verify ragent

Passing checks are not proof that the agent works. Run it and look at what it does.

1. State the behaviour the change should produce, as something visible from outside the program: output, exit code, or the request it sends.
2. Run the three checks listed in CLAUDE.md.
3. Run the real binary with `cargo run` and compare what happens with step 1. Point `AGENT_BASE_URL` at a local mock server, never at the real endpoint unless the user asks for it.
4. Try at least one failure that matters for the change, such as a missing environment variable, an HTTP error, a malformed reply or a timeout. The program must exit with a clear error, not panic or hang.
5. Confirm the new test can fail: break the behaviour, see the test fail, then restore the code.

Report in plain language, since the user often works by voice: what was run, what was observed, and what was not verified. If a step could not be done, say so instead of calling the change verified.
