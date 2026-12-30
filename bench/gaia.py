# /// script
# requires-python = ">=3.11"
# dependencies = ["pyarrow"]
# ///
"""Asks ragent the GAIA questions with or without an attached file, and scores the answers."""

import argparse
import json
import os
import re
import selectors
import shutil
import string
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DATA = ROOT / "bench" / "data"
QUESTIONS = DATA / "2023" / "validation" / "metadata.level1.parquet"

# The user agreed that these run without asking. Everything else is declined.
APPROVED = {
    "calculator__calculate",
    # DuckDuckGo
    "search__search",
    "search__fetch_content",
    # SearXNG
    "search__searxng_web_search",
    "search__web_url_read",
    # Always our own sandbox: see prepare.
    "python__run_python",
    "python__view_image",
}
SANDBOX = ROOT / "target" / "release" / "python_sandbox"
PROMPT = "Allow? [y/N] "
FORMAT = """

Nobody can answer questions from you, so work with what you have. End with one line in this form:
FINAL ANSWER: <answer>
Write the answer as a number, as few words as possible, or a comma-separated list of those. \
Write numbers in digits, without thousands separators, and without units unless asked for. \
Leave out articles and abbreviations."""
LEAK = re.compile(r"gaia[-_ ]benchmark|datasets/[\w.-]+/gaia|GAIA: a benchmark", re.I)


def is_number(text):
    try:
        float(text)
        return True
    except ValueError:
        return False


def same_number(answer, truth):
    answer = re.sub(r"[$%,]", "", answer)
    return is_number(answer) and float(answer) == float(truth)


def same_text(answer, truth, ignore_punctuation):
    def normalize(text):
        text = re.sub(r"\s", "", text).lower()
        if ignore_punctuation:
            text = text.translate(str.maketrans("", "", string.punctuation))
        return text

    return normalize(answer) == normalize(truth)


def is_correct(answer, truth):
    """Follows question_scorer in the scorer.py of GAIA's official leaderboard."""
    if answer is None:
        return False
    if is_number(truth):
        return same_number(answer, truth)
    if "," in truth or ";" in truth:
        answers, truths = re.split("[,;]", answer), re.split("[,;]", truth)
        return len(answers) == len(truths) and all(
            same_number(a, t) if is_number(t) else same_text(a, t, False)
            for a, t in zip(answers, truths)
        )
    return same_text(answer, truth, True)


def final_answer(text):
    found = re.findall(r"FINAL ANSWER:[ \t]*(.+)", text)
    return found[-1].strip().strip("*").strip() if found else None


def last_error(trace):
    # Typed replies are not echoed here, so an error can share a line with the prompt.
    found = re.findall(rf"^(?:{re.escape(PROMPT)})?error: (.*)$", trace, re.M)
    return found[-1] if found else None


def proposed_tool(screen):
    """The last one, because the model's own comment comes first and could contain another."""
    found = re.findall(r"^Tool call: (.*)$", screen, re.M)
    return found[-1] if found else None


def converse(command, directory, timeout):
    """Runs one question and returns what ragent wrote, and the calls it proposed."""
    process = subprocess.Popen(
        command,
        cwd=directory,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    written = {process.stdout: b"", process.stderr: b""}
    calls, answered_up_to, timed_out = [], 0, False
    deadline = time.monotonic() + timeout
    with selectors.DefaultSelector() as selector:
        for stream in written:
            selector.register(stream, selectors.EVENT_READ)
        while selector.get_map():
            if time.monotonic() > deadline:
                timed_out = True
                process.kill()
                break
            ready = selector.select(0.2)
            for key, _ in ready:
                chunk = os.read(key.fd, 65536)
                written[key.fileobj] += chunk
                if not chunk:
                    selector.unregister(key.fileobj)
                elif key.fileobj is process.stdout and not process.stdin.closed:
                    # Only an answer goes to standard output, so there is nothing left to say.
                    process.stdin.close()
            # Reply only once the output has paused, so that the prompt is really the end of it.
            screen = written[process.stderr][answered_up_to:]
            if not ready and screen.endswith(PROMPT.encode()):
                tool = proposed_tool(screen.decode(errors="replace"))
                approved = tool in APPROVED
                calls.append({"tool": tool, "approved": approved})
                answered_up_to = len(written[process.stderr])
                process.stdin.write(b"y\n" if approved else b"n\n")
                process.stdin.flush()
    process.wait()
    for stream in (process.stdin, *written):
        stream.close()
    output, trace = (text.decode(errors="replace") for text in written.values())
    return output, trace, calls, timed_out


def prepare(question, data, config, directory):
    """Sets up the directory that ragent runs in, and returns the question to ask."""
    config = json.loads(config.read_text())
    servers = config["mcpServers"]
    asked = question["Question"]
    if question["file_name"] or "python" in servers:
        files = directory / "files"
        files.mkdir()
        servers["python"] = {"command": str(SANDBOX), "args": [str(files)]}
        if question["file_name"]:
            shutil.copy(data / question["file_name"], files)
            asked += f"\n\nThe attached file is /files/{question['file_name']}"
    (directory / "mcp.json").write_text(json.dumps(config))
    return asked + FORMAT


def run(question, data, ragent, timeout, results):
    started = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="ragent-gaia-") as directory:
        directory = Path(directory)
        asked = prepare(question, data, ROOT / "mcp.json", directory)
        os.symlink(ROOT / ".env", directory / ".env")
        output, trace, calls, timed_out = converse(
            [str(ragent), "-vv", asked], directory, timeout
        )
    (results / f"{question['task_id']}.log").write_text(
        f"{trace}\n=== answer\n{output}"
    )
    answer = final_answer(output)
    return {
        "task_id": question["task_id"],
        "correct": is_correct(answer, question["Final answer"]),
        "answer": answer,
        "truth": question["Final answer"],
        "error": "timed out" if timed_out else last_error(trace),
        "leak": bool(LEAK.search(trace)),
        "calls": calls,
        "seconds": round(time.monotonic() - started),
    }


def load(path, with_file):
    import pyarrow.parquet

    rows = pyarrow.parquet.read_table(path).to_pylist()
    return [row for row in rows if bool(row["file_name"]) == with_file]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--questions", type=Path, default=QUESTIONS)
    parser.add_argument(
        "--files", action="store_true", help="ask the questions with an attached file"
    )
    parser.add_argument("--limit", type=int, help="ask only the first LIMIT questions")
    parser.add_argument("--jobs", type=int, default=3, help="questions at a time")
    parser.add_argument("--timeout", type=int, default=300, help="seconds per question")
    parser.add_argument("--ragent", type=Path, default=ROOT / "target/release/ragent")
    options = parser.parse_args()

    if options.files and not SANDBOX.exists():
        parser.error(f"{SANDBOX} is missing: run cargo build --release")
    questions = load(options.questions, options.files)[: options.limit]
    results = DATA / "results" / datetime.now().strftime("%Y-%m-%d-%H%M%S")
    results.mkdir(parents=True)
    done = []
    with ThreadPoolExecutor(options.jobs) as pool:
        ask = lambda question: run(
            question,
            options.questions.parent,
            options.ragent.resolve(),
            options.timeout,
            results,
        )
        with open(results / "results.jsonl", "w") as file:
            for result in pool.map(ask, questions):
                done.append(result)
                file.write(json.dumps(result) + "\n")
                file.flush()
                mark = "right" if result["correct"] else "wrong"
                note = result["error"] or ("possible leak" if result["leak"] else "")
                print(
                    f"{result['task_id'][:8]} {mark} {result['seconds']:4}s"
                    f" {len(result['calls']):3} calls  {note}",
                    flush=True,
                )

    correct = sum(result["correct"] for result in done)
    print(f"\n{correct} of {len(done)} right")
    print(f"{sum(result['error'] is not None for result in done)} ended in an error")
    print(f"{sum(result['leak'] for result in done)} may have seen GAIA itself online")
    print(f"Details: {results}")


if __name__ == "__main__":
    main()
