"""An index of a source tree: full-text search, plus where each name is defined."""

import json
import os
import re
import sqlite3
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path

# Larger files are nearly always generated tables, which would crowd out the real code.
MAX_SEARCHED_BYTES = 1_000_000
MIN_CHUNK_LINES = 40
MAX_CHUNK_LINES = 120
SNIPPET_LINES = 12
MAX_READ_LINES = 400
MAX_LINE_CHARS = 300
MAX_RESULTS = 30
# Names inside structs and enums would bury the definitions people look for.
SKIPPED_KINDS = {"member", "enumerator", "externvar", "prototype", "local"}
STOP_WORDS = set(
    "a an and are as at be by can do does for from how in is it not of on or that the this to "
    "what when where which why with".split()
)

SCHEMA = """
CREATE TABLE about (root TEXT NOT NULL);
CREATE TABLE files (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE);
CREATE TABLE chunks (
    id INTEGER PRIMARY KEY, file INTEGER NOT NULL, first INTEGER NOT NULL, last INTEGER NOT NULL
);
CREATE TABLE symbols (
    name TEXT NOT NULL COLLATE NOCASE, kind TEXT NOT NULL,
    file INTEGER NOT NULL, line INTEGER NOT NULL
);
-- The tokenizer splits names at underscores, so that both whole names and words in them match.
CREATE VIRTUAL TABLE words USING fts5(path, body, content='', tokenize='porter unicode61');
"""


def build(root: Path, database: Path) -> dict[str, int]:
    """Indexes the tree, and only then replaces an earlier index."""
    root = root.resolve()
    if not root.is_dir():
        raise NotADirectoryError(f"{root} is not a folder")
    database.parent.mkdir(parents=True, exist_ok=True)
    unfinished = database.with_name(database.name + ".new")
    unfinished.unlink(missing_ok=True)
    with closing(sqlite3.connect(unfinished)) as db:
        db.executescript("PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;")
        db.execute("PRAGMA cache_size=-200000")
        db.executescript(SCHEMA)
        db.execute("INSERT INTO about VALUES (?)", (str(root),))
        searched, counts = _add_text(db, root)
        with tempfile.TemporaryDirectory(dir=database.parent) as work:
            counts["definitions"] = _add_symbols(db, root, searched, Path(work))
        db.execute("CREATE INDEX symbols_by_name ON symbols (name)")
        db.commit()
    os.replace(unfinished, database)
    return counts


def _add_text(
    db: sqlite3.Connection, root: Path
) -> tuple[dict[str, int], dict[str, int]]:
    searched = {}
    counts = {"files": 0, "too large to search": 0, "lines": 0}
    for path in _text_files(root):
        name = path.relative_to(root).as_posix()
        file = db.execute("INSERT INTO files (path) VALUES (?)", (name,)).lastrowid
        counts["files"] += 1
        if path.stat().st_size > MAX_SEARCHED_BYTES:
            counts["too large to search"] += 1
            continue
        searched[name] = file
        lines = _lines(path)
        counts["lines"] += len(lines)
        for first, last in _chunks(lines):
            chunk = db.execute(
                "INSERT INTO chunks (file, first, last) VALUES (?, ?, ?)",
                (file, first, last),
            ).lastrowid
            body = "\n".join(lines[first - 1 : last])
            db.execute(
                "INSERT INTO words (rowid, path, body) VALUES (?, ?, ?)",
                (chunk, name, body),
            )
    return searched, counts


def _text_files(root: Path):
    for folder, folders, names in os.walk(root):
        folders[:] = sorted(name for name in folders if not name.startswith("."))
        for name in sorted(names):
            path = Path(folder, name)
            if name.startswith(".") or path.is_symlink() or not path.is_file():
                continue
            try:
                path.relative_to(root).as_posix().encode()
                with path.open("rb") as file:
                    if b"\0" not in file.read(8192):
                        yield path
            except (OSError, UnicodeEncodeError):
                continue


def _lines(path: Path) -> list[str]:
    # Only at newlines, unlike splitlines, so that the numbers agree with editors and ctags.
    text = path.read_bytes().decode(errors="replace").replace("\r\n", "\n")
    return text.removesuffix("\n").split("\n")


def _chunks(lines: list[str]):
    """Splits a file into parts, where possible after the end of a function or paragraph."""
    first = 1
    for number, line in enumerate(lines, 1):
        length = number - first + 1
        ends_block = line == "" or line.startswith("}")
        if length >= MAX_CHUNK_LINES or (length >= MIN_CHUNK_LINES and ends_block):
            yield first, number
            first = number + 1
    if first <= len(lines):
        yield first, len(lines)


def _add_symbols(
    db: sqlite3.Connection, root: Path, files: dict[str, int], work: Path
) -> int:
    names = [name for name in files if "\n" not in name]
    parts = min(8, os.cpu_count() or 1)
    # In files, because the output for a large tree would take gigabytes of memory.
    outputs = [work / f"tags{part}" for part in range(parts)]
    with ThreadPoolExecutor(parts) as pool:
        shares = [names[part::parts] for part in range(parts)]
        list(pool.map(_run_ctags, [root] * parts, shares, outputs))
    for output in outputs:
        with output.open(errors="replace") as tags:
            db.executemany(
                "INSERT INTO symbols VALUES (?, ?, ?, ?)", _symbols(tags, files)
            )
    return db.execute("SELECT count(*) FROM symbols").fetchone()[0]


def _symbols(tags, files: dict[str, int]):
    for line in tags:
        tag = json.loads(line)
        if tag.get("_type") == "tag" and tag.get("kind") not in SKIPPED_KINDS:
            yield tag["name"], tag.get("kind", "name"), files[tag["path"]], tag["line"]


def _run_ctags(root: Path, names: list[str], output: Path) -> None:
    # Without --options=NONE, ctags would take settings from the tree itself.
    command = ["ctags", "--options=NONE", "--output-format=json", "--fields=+nK"]
    subprocess.run(
        [*command, "-f", str(output.resolve()), "-L", "-"],
        cwd=root,
        input="\n".join(names).encode(),
        stderr=subprocess.DEVNULL,
        check=True,
    )


class CodeIndex:
    """Answers questions from a finished index. Every answer is text for the model."""

    def __init__(self, database: Path):
        self._uri = f"{database.resolve().as_uri()}?mode=ro"
        self.root = Path(self._query("SELECT root FROM about")[0][0])

    def _query(self, sql: str, values: tuple = ()) -> list[tuple]:
        # A connection per question, because the server answers on several threads.
        with closing(sqlite3.connect(self._uri, uri=True)) as db:
            return db.execute(sql, values).fetchall()

    def search(self, query: str, folder: str = "", limit: int = 10) -> str:
        terms = _terms(query)
        if not terms:
            return "Error: the query has no words to search for."
        limit = max(1, min(limit, MAX_RESULTS))
        found = self._matches(terms, " AND ", folder, limit)
        note = ""
        if not found and len(terms) > 1:
            found = self._matches(terms, " OR ", folder, limit)
            note = "No place has all of these words. These have some of them:\n\n"
        if not found:
            return "Nothing found. Try other or fewer words."
        return note + "\n\n".join(self._snippet(*place, terms) for place in found)

    def _matches(
        self, terms: list[str], joined_by: str, folder: str, limit: int
    ) -> list[tuple]:
        folder = folder.strip("/")
        folder = f"{folder}/" if folder else ""
        return self._query(
            """SELECT files.path, chunks.first, chunks.last FROM words
               JOIN chunks ON chunks.id = words.rowid JOIN files ON files.id = chunks.file
               WHERE words MATCH ? AND substr(files.path, 1, ?) = ?
               ORDER BY bm25(words, 2.0, 1.0) LIMIT ?""",
            (joined_by.join(f'"{term}"' for term in terms), len(folder), folder, limit),
        )

    def _snippet(self, name: str, first: int, last: int, terms: list[str]) -> str:
        path = self._resolve(name)
        if path is None:
            return f"## {name}\n(this file has changed since it was indexed)"
        lines = _lines(path)[first - 1 : last]
        words = [term.lower() for term in terms]
        hits = [sum(word in line.lower() for word in words) for line in lines]
        starts = range(max(1, len(lines) - SNIPPET_LINES + 1))
        best = max(starts, key=lambda n: sum(hits[n : n + SNIPPET_LINES]))
        # Start a little before the first hit, so that it is seen in its context.
        hit = next((n for n in range(best, len(lines)) if hits[n]), best)
        start = max(0, min(hit - 2, max(0, len(lines) - SNIPPET_LINES)))
        shown = lines[start : start + SNIPPET_LINES]
        return f"## {name}\n{_numbered(shown, first + start)}"

    def find_definition(self, name: str) -> str:
        name = name.strip()
        found = self._query(
            """SELECT kind, path, line FROM symbols JOIN files ON files.id = symbols.file
               WHERE name = ? AND name = ? COLLATE BINARY ORDER BY path, line LIMIT ?""",
            (name, name, MAX_RESULTS + 1),
        )
        if not found:
            return self._similar_names(name)
        places = [self._place(*place) for place in found[:MAX_RESULTS]]
        if len(found) > MAX_RESULTS:
            places.append(f"(only the first {MAX_RESULTS} are shown)")
        return "\n".join(places)

    def _place(self, kind: str, name: str, line: int) -> str:
        path = self._resolve(name)
        lines = _lines(path) if path else []
        text = lines[line - 1].strip()[:MAX_LINE_CHARS] if line <= len(lines) else ""
        return f"{kind} {name}:{line}\t{text}"

    def _similar_names(self, name: str) -> str:
        # A range instead of LIKE, in which _ and % would be wildcards.
        similar = self._query(
            "SELECT DISTINCT name FROM symbols WHERE name >= ? AND name < ? LIMIT 20",
            (name, name + "\U0010ffff"),
        )
        answer = f"There is no definition of {name!r}."
        if name and similar:
            answer += " Names that start with it: " + ", ".join(
                row[0] for row in similar
            )
        return answer

    def read(self, name: str, first: int = 1, last: int | None = None) -> str:
        path = self._resolve(name)
        if path is None:
            return f"Error: there is no file {name!r} in the index. Paths look like those in search results."
        lines = _lines(path)
        first = max(1, first)
        if first > len(lines):
            return f"Error: {name} has only {len(lines)} lines."
        end = min(len(lines), first + MAX_READ_LINES - 1)
        last = end if last is None else max(first, min(last, end))
        shown = _numbered(lines[first - 1 : last], first)
        return f"{name}, lines {first}-{last} of {len(lines)}\n{shown}"

    def _resolve(self, name: str) -> Path | None:
        """Finds an indexed file, unless it has since been replaced by a link out of the tree."""
        if not self._query("SELECT 1 FROM files WHERE path = ?", (name,)):
            return None
        path = (self.root / name).resolve()
        return path if path.is_relative_to(self.root) and path.is_file() else None


def _terms(query: str) -> list[str]:
    words = query.replace('"', " ").replace("\0", " ").split()
    words = [word for word in words if re.search(r"[^\W_]", word)]
    return [word for word in words if word.lower() not in STOP_WORDS] or words


def _numbered(lines: list[str], first: int) -> str:
    return "\n".join(
        f"{n}\t{line[:MAX_LINE_CHARS]}" for n, line in enumerate(lines, first)
    )
