"""Keeps DIVERGENCE.md honest about which upstream files drover modifies.

A fork that does not know what it changed cannot rebase. The seam plan's first
revision reported a divergence surface three times smaller than the real one
because the number was retyped rather than measured; this test makes the ledger
the source of truth and fails when the two drift apart.

Mirrors what scripts/test_vendor_libghostty_vt.py does for vendored patches.

Skipped when the upstream remote is unavailable -- the check needs a merge base,
and a checkout without `origin` is a normal state for a clone that only wants to
build.
"""

import re
import subprocess
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
LEDGER_PATH = REPO_ROOT / "DIVERGENCE.md"
UPSTREAM_REF = "origin/master"

# Matches a leading `| `path` |` cell in the ledger's tables.
LEDGER_ROW = re.compile(r"^\|\s*`([^`]+)`\s*\|")


def _git(*args):
    return subprocess.run(
        ["git", *args],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=True,
    ).stdout


def _upstream_available():
    try:
        _git("rev-parse", "--verify", UPSTREAM_REF)
        return True
    except (subprocess.CalledProcessError, FileNotFoundError):
        return False


def _modified_upstream_files():
    """Files under src/ that drover changed and that existed upstream."""
    base = _git("merge-base", "HEAD", UPSTREAM_REF).strip()
    changed = _git("diff", "--name-only", f"{base}..HEAD", "--", "src/*").split()
    owned = []
    for path in changed:
        try:
            _git("cat-file", "-e", f"{base}:{path}")
        except subprocess.CalledProcessError:
            continue  # created by drover; it cannot conflict, so it is not listed
        owned.append(path)
    return set(owned)


FULL_TABLE_HEADING = "## The full table"


def _ledger_files():
    """Rows of the full table only.

    The shadow-files table lists files drover *created*, which are upstream-owned
    by no definition; reading both tables with one regex made this test demand
    that fork-created files be upstream-modified.
    """
    text = LEDGER_PATH.read_text(encoding="utf-8")
    _, _, table = text.partition(FULL_TABLE_HEADING)
    listed = set()
    for line in table.splitlines():
        match = LEDGER_ROW.match(line)
        if match and match.group(1).startswith("src/"):
            listed.add(match.group(1))
    return listed


class DivergenceLedgerTests(unittest.TestCase):
    def test_the_full_table_heading_exists(self):
        """The parser partitions on it, so a rename would silently make the
        ledger look empty and every check below vacuous."""
        self.assertIn(
            FULL_TABLE_HEADING,
            LEDGER_PATH.read_text(encoding="utf-8"),
            f"DIVERGENCE.md must keep the {FULL_TABLE_HEADING!r} heading",
        )

    def test_ledger_exists(self):
        self.assertTrue(
            LEDGER_PATH.is_file(),
            "DIVERGENCE.md is missing; run scripts/divergence_census.sh",
        )

    def test_ledger_lists_every_modified_upstream_file(self):
        if not _upstream_available():
            self.skipTest(f"{UPSTREAM_REF} is not available in this checkout")

        actual = _modified_upstream_files()
        listed = _ledger_files()

        unlisted = sorted(actual - listed)
        self.assertFalse(
            unlisted,
            "these upstream files are modified but absent from DIVERGENCE.md, so "
            "nobody will know to check them on the next rebase:\n  "
            + "\n  ".join(unlisted)
            + "\nRun scripts/divergence_census.sh and add them.",
        )

        stale = sorted(listed - actual)
        self.assertFalse(
            stale,
            "these files are listed in DIVERGENCE.md but drover no longer "
            "modifies them; the divergence shrank and the ledger should say so:\n  "
            + "\n  ".join(stale),
        )

    def test_ledger_pins_the_context_width(self):
        """Hunk counts are meaningless without it -- the same diff is 49 hunks at
        -U0 and 1 at -U200, which is how the plan's first acceptance criteria came
        to pass against unmodified HEAD."""
        text = LEDGER_PATH.read_text(encoding="utf-8")
        self.assertIn(
            "-U3",
            text,
            "DIVERGENCE.md must state the diff context its hunk counts use",
        )


if __name__ == "__main__":
    unittest.main()
