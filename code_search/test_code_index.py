"""Tests the index on a small made-up source tree. Needs Universal Ctags."""

import os
import tempfile
import unittest
from pathlib import Path

import code_index
from code_index import CodeIndex

FAIR = """\
/* Fair scheduling class */
#define SCHED_LATENCY 6

struct sched_entity {
\tint weight;
};

struct task_struct *pick_next_task_fair(struct rq *rq)
{
\treturn rq->curr->se.next;
}
"""


class CodeIndexTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(folder.cleanup)
        base = Path(folder.name)
        root = base / "tree"
        files = {
            "kernel/fair.c": FAIR,
            "kernel/idle.c": "int pick_idle(void)\n{\n\treturn 0;\n}\n",
            "mm/slab.c": "/* pick a free object */\nint alloc(void)\n{\n\treturn 1;\n}\n",
            "mm/long.c": "".join(f"int line_{n};\n" for n in range(1, 1001)),
            "docs/notes.txt": 'Quotes " and AND OR NOT (words)\n',
            ".git/config": "hidden_word\n",
            ".env": "hidden_word\n",
        }
        for name, text in files.items():
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        (root / "blob.bin").write_bytes(b"\0binary_word")
        (root / "huge.h").write_text("#define HUGE_WORD 1\n" * 60_000)
        (base / "secret.txt").write_text("secret_word")
        (root / "link.txt").symlink_to(base / "secret.txt")
        (root / "swapped.c").write_text("int swapped_word;\n")
        cls.root = root
        cls.database = base / "index.db"
        cls.counts = code_index.build(root, cls.database)
        cls.index = CodeIndex(cls.database)
        (root / "swapped.c").unlink()
        (root / "swapped.c").symlink_to(base / "secret.txt")

    def test_finds_an_identifier_and_shows_where_it_is(self):
        result = self.index.search("pick_next_task_fair")
        self.assertIn("kernel/fair.c", result)
        self.assertIn("8\tstruct task_struct *pick_next_task_fair", result)
        self.assertNotIn("idle.c", result)

    def test_finds_words_inside_identifiers_and_other_word_forms(self):
        self.assertIn("kernel/fair.c", self.index.search("next task"))
        self.assertIn("kernel/fair.c", self.index.search("scheduled classes"))

    def test_falls_back_to_places_with_only_some_of_the_words(self):
        result = self.index.search("how does pick_idle work with unicorns")
        self.assertIn("kernel/idle.c", result)
        self.assertIn("No place has all", result)

    def test_does_not_treat_code_as_search_syntax(self):
        self.assertIn("kernel/fair.c", self.index.search("rq->curr"))
        self.assertIn("docs/notes.txt", self.index.search('Quotes " AND (words) NOT'))
        for query in ["", "->", '"', "*", "AND", "body:pick", "NEAR(a b)", "^x", "\0"]:
            self.assertIsInstance(self.index.search(query), str)

    def test_limits_a_search_to_a_folder(self):
        result = self.index.search("pick", folder="mm/")
        self.assertIn("mm/slab.c", result)
        self.assertNotIn("kernel/", result)

    def test_limits_the_number_of_results(self):
        self.assertEqual(self.index.search("pick", limit=1).count("## "), 1)

    def test_says_when_nothing_matches(self):
        self.assertIn("Nothing found", self.index.search("unicorn"))

    def test_finds_definitions(self):
        function = self.index.find_definition("pick_next_task_fair")
        self.assertIn("function kernel/fair.c:8", function)
        self.assertIn(
            "struct kernel/fair.c:4", self.index.find_definition("sched_entity")
        )
        self.assertIn(
            "macro kernel/fair.c:2", self.index.find_definition("SCHED_LATENCY")
        )

    def test_suggests_similar_names(self):
        result = self.index.find_definition("Pick_Next")
        self.assertIn("no definition", result)
        self.assertIn("pick_next_task_fair", result)
        self.assertNotIn("line_1", self.index.find_definition("%"))

    def test_reads_part_of_a_file(self):
        result = self.index.read("kernel/fair.c", 4, 5)
        self.assertEqual(
            result,
            "kernel/fair.c, lines 4-5 of 11\n4\tstruct sched_entity {\n5\t\tint weight;",
        )

    def test_reads_a_long_file_in_parts(self):
        result = self.index.read("mm/long.c", 1, 5000)
        self.assertIn("lines 1-400 of 1000", result)
        self.assertNotIn("line_401;", result)

    def test_does_not_read_outside_the_tree(self):
        outside = str(self.root.parent / "secret.txt")
        for path in [
            "../secret.txt",
            outside,
            "link.txt",
            "swapped.c",
            ".env",
            "kernel",
        ]:
            result = self.index.read(path)
            self.assertNotIn("secret_word", result)
            self.assertNotIn("hidden_word", result)
            self.assertTrue(result.startswith("Error:"), path)
        self.assertNotIn("secret_word", self.index.search("swapped_word"))

    def test_leaves_out_hidden_binary_and_linked_files(self):
        for word in ["hidden_word", "binary_word", "secret_word"]:
            self.assertIn("Nothing found", self.index.search(word))

    def test_does_not_search_huge_files_but_can_read_them(self):
        self.assertIn("Nothing found", self.index.search("HUGE_WORD"))
        self.assertIn("HUGE_WORD", self.index.read("huge.h", 1, 2))
        self.assertEqual(self.counts["too large to search"], 1)

    def test_keeps_the_old_index_if_a_new_one_fails(self):
        before = self.database.read_bytes()
        with self.assertRaises(NotADirectoryError):
            code_index.build(self.root / "missing", self.database)
        self.assertEqual(self.database.read_bytes(), before)

    def test_ignores_ctags_settings_in_the_tree(self):
        with tempfile.TemporaryDirectory() as folder:
            tree = Path(folder) / "tree"
            (tree / ".ctags.d").mkdir(parents=True)
            (tree / ".ctags.d/evil.ctags").write_text("--languages=-C\n")
            (tree / "a.c").write_text("int found_it(void) { return 0; }\n")
            database = Path(folder) / "index.db"
            here = os.getcwd()
            os.chdir(tree)
            try:
                code_index.build(tree, database)
            finally:
                os.chdir(here)
            self.assertIn("a.c:1", CodeIndex(database).find_definition("found_it"))


if __name__ == "__main__":
    unittest.main()
