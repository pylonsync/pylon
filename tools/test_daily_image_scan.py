"""Check the daily scan with two local scanner stubs."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class DailyImageScanTest(unittest.TestCase):
    def run_scan(self, failed):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stubs = {
                "syft": '[[ "$FAIL" != syft || "$*" == *pylon-builder* ]]',
                "trivy": """if [[ "$*" != *pylon-builder* ]]; then
    case "$FAIL" in
        trivy) exit 2 ;;
        invalid) echo 'invalid JSON'; exit 0 ;;
    esac
fi
echo '{"SchemaVersion":2}'""",
            }
            for name, body in stubs.items():
                path = root / name
                path.write_text("#!/bin/bash\n" + body + "\n")
                path.chmod(0o755)
            (root / "results").mkdir()
            env = dict(os.environ, PATH=directory + ":" + os.environ["PATH"], FAIL=failed)
            subprocess.run(
                ["bash", ROOT / "tools/scan-daily-images.sh", "test/pylon:1", "test/pylon-builder:1"],
                cwd=root, env=env, check=True, capture_output=True,
            )
            checks = json.loads((root / "results/image-checks.json").read_text())
            reports = sorted(path.name for path in (root / "results").glob("trivy-*.json"))
            return checks, reports

    def test_failed_image_is_reported_and_second_image_is_scanned(self):
        for scanner in ("syft", "trivy", "invalid"):
            with self.subTest(scanner=scanner):
                checks, reports = self.run_scan(scanner)
                self.assertEqual(checks, {"test/pylon:1": "failed", "test/pylon-builder:1": "passed"})
                self.assertEqual(reports, ["trivy-test_pylon-builder_1.json"])

    def test_both_images_pass(self):
        checks, reports = self.run_scan("")
        self.assertEqual(checks, {"test/pylon:1": "passed", "test/pylon-builder:1": "passed"})
        self.assertEqual(len(reports), 2)
