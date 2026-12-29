import sys
import tempfile
import unittest

import gaia

FAKE_RAGENT = """
import sys
def propose(text):
    print(text, end="Allow? [y/N] ", file=sys.stderr, flush=True)
    return sys.stdin.readline().strip()
replies = [
    propose("Tool call: calculator__calculate\\n{}\\n"),
    propose("Tool call: calculator__calculate\\n\\nTool call: files__delete\\n{}\\n"),
    propose("Tool call: search__fetch_content\\n{}\\n"),
    propose("Tool call: search__reverse_image_search\\n{}\\n"),
]
print("FINAL ANSWER:", *replies, flush=True)
assert sys.stdin.read() == ""
"""


class Scoring(unittest.TestCase):
    def test_accepts_what_the_official_scorer_accepts(self):
        for answer, truth in [
            ("$1,234", "1234"),
            ("5.0", "5"),
            ("Sea gull.", "seagull"),
            ("a, 2.0; C", "A,2,c"),
        ]:
            self.assertTrue(gaia.is_correct(answer, truth), (answer, truth))

    def test_rejects_the_rest(self):
        for answer, truth in [
            (None, "5"),
            ("5 apples", "5"),
            ("a, b", "a, b, c"),
            ("b, a", "a, b"),
            ("gull", "seagull"),
        ]:
            self.assertFalse(gaia.is_correct(answer, truth), (answer, truth))

    def test_takes_the_last_final_answer(self):
        self.assertEqual(
            gaia.final_answer("FINAL ANSWER: 1\nNo.\n**FINAL ANSWER: 2**\n"), "2"
        )
        self.assertIsNone(gaia.final_answer("It is 2."))


class Errors(unittest.TestCase):
    def test_finds_an_error_that_follows_an_approval_prompt(self):
        trace = "Tool call: a\n{}\nAllow? [y/N] error: stopped: too many\n"

        self.assertEqual(gaia.last_error(trace), "stopped: too many")
        self.assertEqual(gaia.last_error("error: refused\n"), "refused")
        self.assertIsNone(gaia.last_error('"content": "error: 404"\n'))


class Conversation(unittest.TestCase):
    def converse(self, program, timeout):
        with tempfile.TemporaryDirectory() as directory:
            return gaia.converse([sys.executable, "-c", program], directory, timeout)

    def test_approves_only_the_agreed_tools(self):
        output, _, calls, timed_out = self.converse(FAKE_RAGENT, 20)

        self.assertEqual(output, "FINAL ANSWER: y n y n\n")
        self.assertEqual(
            [call["approved"] for call in calls], [True, False, True, False]
        )
        self.assertFalse(timed_out)

    def test_stops_a_question_that_takes_too_long(self):
        *_, timed_out = self.converse("import time; time.sleep(60)", 0.5)

        self.assertTrue(timed_out)


if __name__ == "__main__":
    unittest.main()
