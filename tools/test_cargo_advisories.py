"""Check independent Cargo workspaces with the dependency policies used in CI."""

from pathlib import Path
import os
import shutil
import subprocess
import tempfile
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


@unittest.skipUnless(shutil.which("cargo-deny"), "requires cargo-deny")
class CargoBansTest(unittest.TestCase):
    def test_search_benchmark_bans(self):
        benchmark = ROOT / "benchmarks/search"
        # Cargo can refresh local Pylon versions after a release. Keep the
        # tracked lock intact for OSV and preserve the relative crate paths.
        with tempfile.TemporaryDirectory(dir=benchmark.parent) as tmp:
            for name in ("Cargo.toml", "Cargo.lock", "search.rs"):
                shutil.copyfile(benchmark / name, Path(tmp) / name)
            subprocess.run(
                ["cargo", "deny", "--manifest-path", str(Path(tmp) / "Cargo.toml"),
                 "--config", "deny.toml", "check", "bans"],
                cwd=ROOT,
                check=True,
            )
