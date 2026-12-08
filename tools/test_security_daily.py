"""Check the input contract for image vulnerability reports."""

from pathlib import Path
import tempfile
import unittest

from security_daily import from_trivy


class ImageReportTest(unittest.TestCase):
    def test_incomplete_image_report_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory) / "trivy-runtime.json"
            report.write_text('{"Results":')
            with self.assertRaises(ValueError):
                from_trivy(report, {})

    def test_image_report_without_findings(self):
        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory) / "trivy-runtime.json"
            report.write_text('{"SchemaVersion": 2, "ArtifactName": "runtime"}')
            self.assertEqual(from_trivy(report, {}), [])
