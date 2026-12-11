"""Changesets stay a short title and description."""

import importlib.util
from pathlib import Path
import unittest

SPEC = importlib.util.spec_from_file_location(
    "changesets", Path(__file__).resolve().parents[1] / "check_changesets.py")
changesets = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(changesets)

FRONTMATTER = '---\n"pinch": minor\n---\n\n'


class ChangesetTests(unittest.TestCase):
    def test_accepts_a_title_alone_or_with_one_paragraph(self):
        self.assertEqual(changesets.check(FRONTMATTER + "Stop servers from `pinch ps`\n"), [])
        self.assertEqual(changesets.check(
            FRONTMATTER + "Stop servers from `pinch ps`\n\nIt asks first,\nthen stops them.\n"), [])

    def test_rejects_long_or_structured_entries(self):
        self.assertEqual(len(changesets.check(FRONTMATTER + "x" * 61 + "\n")), 1)
        self.assertEqual(len(changesets.check(FRONTMATTER + "Title\n\n" + "y" * 281 + "\n")), 1)
        self.assertIn("title ends with a period", changesets.check(FRONTMATTER + "Title.\n"))
        self.assertEqual(len(changesets.check(FRONTMATTER + "Title\nNo gap\n")), 1)
        self.assertEqual(len(changesets.check(FRONTMATTER + "Title\n\nOne.\n\nTwo.\n")), 1)
        self.assertEqual(len(changesets.check(FRONTMATTER + "Title\n\n- a list\n")), 1)
        self.assertEqual(len(changesets.check(FRONTMATTER + "- Title\n")), 1)

    def test_markers_do_not_count_toward_length(self):
        self.assertEqual(changesets.check(FRONTMATTER + "`" + "x" * 58 + "`\n"), [])

    def test_pending_changesets_pass(self):
        self.assertEqual(changesets.main(), 0)


if __name__ == "__main__":
    unittest.main()
