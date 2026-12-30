# /// script
# requires-python = ">=3.11"
# dependencies = ["mcp==2.4.1"]
# ///
"""An MCP server that lets a model search one source tree. It listens on this machine only."""

import argparse
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

from mcp.server.mcpserver import MCPServer

import code_index
from code_index import CodeIndex

DATABASE = Path(__file__).parent / "data" / "index.db"


def make_server(index: CodeIndex) -> MCPServer:
    server = MCPServer("code_search")
    tree = index.root.name

    @server.tool(
        description=f"Search the source code and documentation of {tree} for words or names. "
        "Shows the best matching places, as file paths and numbered lines. "
        "It matches words, not meaning, so use words that the code itself would contain. "
        "Set folder, such as 'src/net', to search only there."
    )
    def search_code(query: str, folder: str = "", limit: int = 10) -> str:
        return index.search(query, folder, limit)

    @server.tool(
        description=f"Find where a function, struct, macro, type or variable of {tree} "
        "is defined, by its exact name."
    )
    def find_definition(name: str) -> str:
        return index.find_definition(name)

    @server.tool(
        description=f"Read lines of one file of {tree}, "
        f"at most {code_index.MAX_READ_LINES} at a time. "
        "Give the path as search_code and find_definition show it."
    )
    def read_file(path: str, first_line: int = 1, last_line: int | None = None) -> str:
        return index.read(path, first_line, last_line)

    return server


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--database", type=Path, default=DATABASE)
    commands = parser.add_subparsers(dest="command", required=True)
    build = commands.add_parser(
        "index", help="index a source tree, replacing the index"
    )
    build.add_argument("folder", type=Path)
    serve = commands.add_parser("serve", help="answer questions from the index")
    serve.add_argument("--port", type=int, default=8765)
    options = parser.parse_args()

    if options.command == "index":
        start = time.monotonic()
        try:
            counts = code_index.build(options.folder, options.database)
        except FileNotFoundError as error:
            sys.exit(f"error: {error}. Is Universal Ctags installed?")
        except (OSError, sqlite3.Error, subprocess.CalledProcessError) as error:
            sys.exit(f"error: {error}")
        for name, count in counts.items():
            print(f"{name}: {count:,}")
        print(f"done in {time.monotonic() - start:.0f} seconds")
        return

    try:
        index = CodeIndex(options.database)
    except sqlite3.Error:
        sys.exit(
            f"error: there is no index at {options.database}, make one with: index"
        )
    make_server(index).run(
        "streamable-http",
        host="127.0.0.1",
        port=options.port,
        json_response=True,
        stateless_http=True,
    )


if __name__ == "__main__":
    main()
