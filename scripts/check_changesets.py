#!/usr/bin/env python3
"""Keep pending changesets short enough for the app's What's new screen.

A changeset body is a title line, optionally followed by a blank line and one
description paragraph. See .changeset/README.md.
"""

from pathlib import Path
import re
import sys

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


def main() -> int:
    failed = False
    for path in sorted((ROOT / ".changeset").glob("*.md")):
        if path.name == "README.md":
            continue
        for error in check(path.read_text()):
            print(f"{path.relative_to(ROOT)}: {error}", file=sys.stderr)
            failed = True
    if not failed:
        print("Changesets checked.")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
