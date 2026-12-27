"""AGENTS.md has to fit into what Codex reads of it (#602)."""

from __future__ import annotations

import unittest
from pathlib import Path

AGENTS_MD = Path(__file__).resolve().parents[2] / "AGENTS.md"
# Codex's `project_doc_max_bytes`, unless its user sets another. It leaves out the rest, and only its log says so.
CODEX_READS = 32 * 1024


class AgentsMdTests(unittest.TestCase):
    def test_codex_reads_all_of_agents_md(self):
        size = len(AGENTS_MD.read_bytes())
        self.assertLessEqual(
            size,
            CODEX_READS,
            f"Codex reads the first {CODEX_READS} bytes of AGENTS.md and never sees the last {size - CODEX_READS}. "
            "Move detail to a page under docs/ and link to it. What a check needs and does belongs in docs/checks.md.",
        )


if __name__ == "__main__":
    unittest.main()
