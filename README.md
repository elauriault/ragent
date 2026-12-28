# ragent

An AI agent written in Rust. See [CLAUDE.md](CLAUDE.md) for the architecture, roadmap and working rules.

## Setup after a fresh clone

Git does not enable tracked hooks by itself. Run this once per clone:

```
git config core.hooksPath .githooks
```

The pre-commit hook then runs the format, lint and test checks on the staged files, and blocks the commit if any of them fails.
