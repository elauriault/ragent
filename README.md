# ragent

An AI agent written in Rust. See [CLAUDE.md](CLAUDE.md) for the architecture, roadmap and working rules.

## Setup after a fresh clone

Git does not enable tracked hooks by itself. Run this once per clone:

```
git config core.hooksPath .githooks
```

The pre-commit hook then runs the format, lint and test checks on the staged files, and blocks the commit if any of them fails.

## Usage

Copy the example settings and fill in the model server's URL, the model name, how many tokens fit in the model's context and, if needed, the API key:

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

If a tool returns PNG, JPEG, GIF or WebP images, the model sees them. It gets at most the last 8 images, since servers limit how many they accept. Set `AGENT_MAX_IMAGES` in `.env` to change that, or to 0 for a model that does not support images.

What the servers log goes to `mcp.log`, which is replaced on each start.

A server can also be a program that already runs on this machine and listens for HTTP requests. Give its address instead of a command:

```json
"name": {
  "url": "http://127.0.0.1:8000/mcp"
}
```

`ragent` does not start or stop such a server, and its log does not go to `mcp.log`. Addresses of other machines are refused.

You are asked before every call, and only `y` or `yes` runs it. The servers themselves start without asking and run with your permissions, so only list servers you trust. `mcp.json` is ignored by Git because it can hold secrets.

### Web search

[searxng/](searxng/) runs [SearXNG](https://docs.searxng.org), a search engine that combines results from others, in Docker. It listens on this machine only, on port 8888. Create its secret once, then start it:

```
echo "SEARXNG_SECRET=$(openssl rand -hex 32)" > searxng/.env
docker compose -f searxng/compose.yaml up -d
```

It starts again with Docker until you stop it with `docker compose -f searxng/compose.yaml down`. To let the model use it, add this server to `mcp.json` (it needs Node.js):

```json
"search": {
  "command": "npx",
  "args": ["-y", "mcp-searxng@2.15.0"],
  "env": {
    "SEARXNG_URL": "http://127.0.0.1:8888"
  }
}
```

The model can then read a long page in parts, or only one section of it. Setting `SEARXNG_LITE_TOOLS` to `"true"` takes that away, but makes every request about 2,500 tokens shorter.

The engines it uses are set in [searxng/settings.yml](searxng/settings.yml). Restart it after a change. Free engines may block a machine for a while after many searches.

#### Alternative: DuckDuckGo

To search DuckDuckGo alone, without Docker, use this server in `mcp.json` instead (it needs [uv](https://docs.astral.sh/uv/)):

```json
"search": {
  "command": "uvx",
  "args": ["duckduckgo-mcp-server@0.8.0"]
}
```

### Running Python

The `python_sandbox` program in this repo is an MCP server that runs the model's Python programs in Docker. Every run gets a new container without network access, which can only write temporary files and is stopped after 60 seconds. It also limits memory, processes and output. Build the image, which holds Python and some common libraries, and the server:

```
docker build -t ragent-python:1 sandbox
cargo build --release
```

Then add the server to `mcp.json`, with the full path:

```json
"python": {
  "command": "/path/to/ragent/target/release/python_sandbox"
}
```

To let the programs read files, make a folder for them and add it as `"args": ["/path/to/folder"]`. They can read everything in it but change nothing. Do not use a folder that holds secrets, such as this repo with its `.env`, because what a program prints goes to the model.

A program can show the model an image, such as a chart or an enlarged part of a photo, by saving it as `/tmp/show.png`. Large images are made smaller first.

The server also has the tool `view_image`, with which the model can look at an image on the web. The server itself downloads the image, up to 20 MB, and opens it in a container without network access. It refuses private addresses, such as those of your machine and home network, also when a name or a redirect leads there. It makes no use of a proxy.

Containers share the kernel of your machine, so this is weaker than a virtual machine.

`cargo test` uses a stand-in for Docker. After changing the sandbox, also check it with real containers, which takes about a minute and downloads two small files:

```
cargo build
python3 sandbox/test_sandbox.py
```

### Searching a source tree

[code_search/](code_search/) is an MCP server, written in Python, that lets the model search a large source tree such as the Linux kernel. It has three tools: search for words, find where a name is defined, and read part of a file. It matches words, not meaning, and uses no embeddings.

It needs [uv](https://docs.astral.sh/uv/) and [Universal Ctags](https://ctags.io). Index a folder first. The kernel takes about 3 minutes and 800 MB of disk space:

```
uv run code_search/server.py index /usr/src/linux-source-7.0.0
```

Then start the server and leave it running. It listens on this machine only, on port 8765, unless you add `--port`:

```
uv run code_search/server.py serve
```

Add it to `mcp.json`. `ragent` then does not start unless the server is running:

```json
"code": {
  "url": "http://127.0.0.1:8765/mcp"
}
```

There is one index, in `code_search/data`. Index again after the files change, or to switch to another folder, and restart the server. To keep several, put `--database` with a path before `index` and `serve`.

Hidden, binary and linked files are left out, and files over 1 MB can be read but not searched. Any program on this machine can use the server without your approval, so do not index a folder that holds secrets.

Test it with:

```
python3 code_search/test_code_index.py
uv run code_search/test_server.py
```

### Long conversations

Models tend to overlook what is in the middle of a long context, well before they reach their maximum. So when a conversation gets long, the model writes a summary that replaces its earlier part. The instructions, everything you said and the latest steps stay word for word. The instructions for the summary are in [prompts/summary.md](prompts/summary.md).

Tell `ragent` how much fits in the model's context with `AGENT_CONTEXT_SIZE` in `.env`, because not every server reports it. The limit is half of that, and 100,000 tokens at most. Without the setting it is 64,000. `ragent` summarizes:

- between your messages, above 80% of the limit
- while it works on an answer, only above the limit itself, and never between a tool call and its result

That limit is a guess, and a note at the start says so. To measure what suits your model, run:

```
cargo run --release -- --calibrate
```

It asks the model 20 questions about facts hidden in a long text, starting at 16,000 tokens. It doubles the size until the model gets more than one in ten wrong, or until 80% of `AGENT_CONTEXT_SIZE`. A size that goes badly gets a second try. It first says how many tokens this takes, and asks before it starts. The new limit is 90% of the last size that went well. It is saved in `calibration.json` in the current directory, for this model on this server, and used from then on. Delete the file to return to the default.

Finding facts in a text is easier than real work, so take the result as the most that makes sense. For a model that does well at every size, the limit becomes so high that conversations are hardly ever summarized. To lower it, change `tokens` in `calibration.json`.

Details that the summary leaves out are lost to the model. It may then repeat a tool call whose result is gone. Use `-v` to see the summary.

### Seeing what the model sees

Add `-v` to follow the exchange with the model: its reasoning, the tools it calls and what they return.

```
cargo run -- -v "What is BGP?"
```

Long results are shortened. Use `-vv` to see every request and reply in full, as JSON. Images are shown as their type and size. The headings show how the context grows, in messages and tokens.

Both use colours in a terminal. Set `NO_COLOR=1` to turn them off.

The API key is never shown, but your questions and the tool results are.

### Output

Answers go to standard output. Errors and notes go to standard error. If the first question fails, the exit code is non-zero; a later failure is reported and you can try again.

## Benchmark

[bench/gaia.py](bench/gaia.py) measures `ragent` on [GAIA](https://huggingface.co/datasets/gaia-benchmark/GAIA), using its validation questions. By default it asks those of Level 1 that need no attached file. It needs [uv](https://docs.astral.sh/uv/), and the calculator and web search in `mcp.json`.

Accept the terms on the GAIA page, log in, and download the questions:

```
uvx --from huggingface_hub hf auth login
uvx --from huggingface_hub hf download gaia-benchmark/GAIA 2023/validation/metadata.level1.parquet --repo-type dataset --local-dir bench/data
```

Then run it. Use `--limit 5` for a quick try:

```
cargo build --release
uv run bench/gaia.py
```

For the questions with an attached file, set up the [Python sandbox](#running-python) and download the files. This fetches all of Level 1, 2 and 3:

```
uvx --from huggingface_hub hf download gaia-benchmark/GAIA --include "2023/validation/*" --repo-type dataset --local-dir bench/data
uv run bench/gaia.py --files
```

Use `--questions` with the path of another `metadata.level….parquet` for another level.

It approves web search, page reading, images from the web, the calculator and sandboxed Python by itself, and declines every other tool. The questions, answers and logs stay in `bench/data`, which Git ignores because GAIA's terms forbid sharing them.

Test the runner itself with `python3 bench/test_gaia.py`.
