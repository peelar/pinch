"""Changesets stay a short title and description."""

import importlib.util
from pathlib import Path
import subprocess
import tempfile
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

    def test_changesets_come_with_what_ships_and_nothing_else(self):
        note = [".changeset/new.md"]
        app = ["crates/ui/src/view.rs", ".changeset/new.md"]
        tooling = ["scripts/dev.py", ".github/workflows/ci.yml", "crates/ui/src/view_tests.rs"]
        self.assertEqual(changesets.check_scope(app, note, False), [])
        self.assertEqual(changesets.check_scope(tooling, [], False), [])
        self.assertEqual(changesets.check_scope(app[:1], [], True), [])
        self.assertIn("ships nothing", changesets.check_scope(tooling + note, note, False)[0])
        self.assertIn("add a changeset", changesets.check_scope(app[:1], [], False)[0])
        self.assertIn("label", changesets.check_scope(app, note, True)[0])
        self.assertTrue(changesets.ships("scripts/install.sh"))
        self.assertFalse(changesets.ships("crates/engine/tests/rpc.rs"))

    def test_release_takes_only_changesets_committed_with_what_ships(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)

            def commit(files: dict, message: str):
                for name, body in files.items():
                    (root / name).parent.mkdir(parents=True, exist_ok=True)
                    (root / name).write_text(body)
                subprocess.run(["git", "add", "-A"], cwd=root, check=True)
                subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "commit",
                                "-qm", message], cwd=root, check=True)

            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            commit({"README.md": "x"}, "start")
            commit({"crates/ui/src/view.rs": "x", ".changeset/app.md": FRONTMATTER + "App\n"}, "app")
            commit({"docs/x.md": "x", ".changeset/docs.md": FRONTMATTER + "Docs\n"}, "docs")
            original, changesets.ROOT = changesets.ROOT, root
            try:
                errors = changesets.check_pending([".changeset/app.md", ".changeset/docs.md"])
            finally:
                changesets.ROOT = original
            self.assertEqual(len(errors), 1)
            self.assertIn(".changeset/docs.md", errors[0])

    def test_pending_changesets_pass(self):
        self.assertEqual(changesets.main([]), 0)


if __name__ == "__main__":
    unittest.main()
