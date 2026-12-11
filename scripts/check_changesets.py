#!/usr/bin/env python3
"""Keep changesets to what users receive, short enough for What's new.

A changeset body is a title line, optionally followed by a blank line and one
description paragraph. With --since, a change gets a changeset exactly when it
touches something that ships. See .changeset/README.md.
"""

import argparse
from pathlib import Path
import re
import subprocess
import sys
from typing import Optional

ROOT = Path(__file__).resolve().parents[1]
TITLE_MAX = 60
DESCRIPTION_MAX = 280


def visible(markdown: str) -> str:
    """The text as the app shows it, without code and bold markers."""
    return re.sub(r"\*\*|`", "", markdown)


def check(text: str) -> list[str]:
    parts = text.split("---", 2)
    if len(parts) < 3 or parts[0].strip():
        return ["missing frontmatter"]
    lines = parts[2].strip().splitlines()
    if not lines:
        return ["missing a title"]
    errors = []
    title, rest = lines[0].strip(), lines[1:]
    if re.match(r"[#>*-] |\d+\. ", title):
        errors.append("the first line must be a plain title, not Markdown structure")
    if len(visible(title)) > TITLE_MAX:
        errors.append(f"title is {len(visible(title))} characters; keep it to {TITLE_MAX}")
    if title.endswith("."):
        errors.append("title ends with a period")
    if rest:
        if rest[0].strip():
            errors.append("put a blank line between the title and the description")
        description = [line.strip() for line in rest[1:]]
        if "" in description:
            errors.append("the description must be one paragraph")
        if any(re.match(r"[#>*-] |\d+\. |!\[", line) for line in description):
            errors.append("the description must be plain prose, without lists, headings, or images")
        length = len(visible(" ".join(description)))
        if length > DESCRIPTION_MAX:
            errors.append(f"description is {length} characters; keep it to {DESCRIPTION_MAX}")
    return errors


# What users receive: the app bundle's sources and the public installer.
SHIPPED = ("crates/", "native/", "assets/brand/", "skill/", "Cargo.toml", "Cargo.lock",
           "rust-toolchain.toml", "scripts/bundle.sh", "scripts/install.sh")


def ships(path: str) -> bool:
    if not path.startswith(SHIPPED):
        return False
    name = path.rsplit("/", 1)[-1]
    return "/tests/" not in path and name != "tests.rs" and not name.endswith("_tests.rs")


def check_scope(changed: list[str], changesets: list[str], unchanged_behavior: bool) -> list[str]:
    """`changesets` are the ones `changed` adds; `unchanged_behavior` is the
    skip changeset label."""
    shipped = [path for path in changed if ships(path)]
    if changesets and not shipped:
        return [f"{', '.join(changesets)}: this change ships nothing to users; remove the "
                "changeset (only app sources and the installer ship)"]
    if changesets and unchanged_behavior:
        return [f"{', '.join(changesets)}: the skip changeset label says behavior is unchanged; "
                "remove the label or the changeset"]
    if shipped and not changesets and not unchanged_behavior:
        return [f"{shipped[0]} ships to users: add a changeset with pnpm changeset, or apply the "
                "skip changeset label if app behavior is unchanged"]
    return []


def git(*args: str) -> list[str]:
    return subprocess.run(["git", *args], cwd=ROOT, check=True, capture_output=True,
                          text=True).stdout.split()


def git_paths(*args: str) -> list[str]:
    return git("diff", "--name-only", *args)


def check_pending(changesets: list[str]) -> list[str]:
    """Each pending changeset must arrive in a commit that changes what ships.
    This guards releases from direct pushes to main, which no PR check sees."""
    errors = []
    for changeset in changesets:
        commit = git("log", "-1", "--format=%H", "--diff-filter=A", "--", changeset)
        if not commit:
            errors.append(f"{changeset}: not committed")
        elif not any(ships(path) for path in git_paths(f"{commit[0]}^", commit[0])):
            errors.append(f"{changeset}: added by {commit[0][:7]}, which ships nothing to users; "
                          "remove the changeset")
    return errors


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--since", metavar="REF",
                        help="also check that commits since REF add a changeset exactly when "
                             "they change what ships")
    parser.add_argument("--unchanged-behavior", action="store_true",
                        help="the change ships code without changing app behavior")
    parser.add_argument("--release", action="store_true",
                        help="also check that each pending changeset was committed with a "
                             "change that ships")
    args = parser.parse_args(argv)
    errors = []
    pending = []
    for path in sorted((ROOT / ".changeset").glob("*.md")):
        if path.name == "README.md":
            continue
        pending.append(str(path.relative_to(ROOT)))
        errors += [f"{path.relative_to(ROOT)}: {e}" for e in check(path.read_text())]
    if args.release:
        errors += check_pending(pending)
    if args.since:
        span = f"{args.since}...HEAD"
        added = git_paths("--diff-filter=A", span, "--", ".changeset/*.md",
                          ":!.changeset/README.md")
        errors += check_scope(git_paths(span), added, args.unchanged_behavior)
    for error in errors:
        print(error, file=sys.stderr)
    if not errors:
        print("Changesets checked.")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
