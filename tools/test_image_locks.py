"""Check that invalid image manifests fail the consistency check."""

from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class ImageLockTest(unittest.TestCase):
    def test_unreadable_dependencies_fail(self):
        cases = (
            ("docker/framework-deps/package.json",),
            ("examples/_shared/package.json", "docker/example-ui-deps/package.json"),
        )
        for paths in cases:
            with self.subTest(paths=paths), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                for path in (
                    "tools/check-image-locks.sh", "bun.lock", "examples/_shared/package.json",
                    "docker/framework-deps/package.json", "docker/example-ui-deps/package.json",
                    "docker/opencode/bun.lock", "docker/example-ui-deps/bun.lock",
                    "docker/framework-deps/bun.lock",
                ):
                    target = root / path
                    target.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copyfile(ROOT / path, target)
                for path in paths:
                    (root / path).write_text("{")
                result = subprocess.run(
                    ["bash", "tools/check-image-locks.sh"], cwd=root, capture_output=True,
                )
                self.assertNotEqual(result.returncode, 0)
