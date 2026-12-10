"""Check independent Cargo workspaces with the RustSec policy used in CI."""

from pathlib import Path
import os
import shutil
import subprocess
import unittest


ROOT = Path(__file__).resolve().parent.parent


@unittest.skipUnless(shutil.which("cargo-audit"), "requires cargo-audit")
class CargoAdvisoriesTest(unittest.TestCase):
    def test_nested_lockfiles(self):
        paths = subprocess.check_output(
            ["git", "ls-files", "-z", "--", "*/Cargo.lock"], cwd=ROOT
        )
        for path in os.fsdecode(paths).split("\0"):
            if path:
                with self.subTest(lockfile=path):
                    # CI refreshes the database in the root audit before this test.
                    subprocess.run(
                        ["cargo", "audit", "--no-fetch", "--file", path],
                        cwd=ROOT,
                        check=True,
                    )
