"""Check the input contract for vulnerability reports."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from security_daily import from_osv, from_trivy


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


class DependencyReportTest(unittest.TestCase):
    def test_incomplete_dependency_report_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory) / "osv.json"
            with self.assertRaises(FileNotFoundError):
                from_osv(report)
            for content in ('{"results":', '{}', '{"results": null}'):
                with self.subTest(content=content):
                    report.write_text(content)
                    with self.assertRaises(ValueError):
                        from_osv(report)

    def test_dependency_report_without_findings(self):
        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory) / "osv.json"
            report.write_text('{"results": []}')
            self.assertEqual(from_osv(report), [])

    def test_gate_requires_results_array(self):
        gate = Path(__file__).with_name("osv-gate.py")
        for report, success in [('{}', False), ('{"results": []}', True)]:
            with self.subTest(report=report):
                result = subprocess.run(
                    [sys.executable, gate], input=report, text=True, capture_output=True
                )
                self.assertEqual(result.returncode == 0, success)

    def test_partial_report_preserves_independent_results(self):
        script = Path(__file__).with_name("security_daily.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            out = root / "out"
            (root / "runtime-watch.json").write_text('{"behind":["update runtime"]}')
            (root / "trivy-test.json").write_text(
                '{"Results":[{"Vulnerabilities":[{"VulnerabilityID":"example",'
                '"Severity":"HIGH","PkgName":"sample"}]}]}'
            )
            result = subprocess.run([sys.executable, script, root, "", out])
            self.assertEqual(result.returncode, 2)
            for name in ("report.md", "slack.txt"):
                message = (out / name).read_text()
                self.assertIn("OSV lockfile scan", message)
                self.assertIn("update runtime", message)
                self.assertIn("sample", message)
            self.assertIn("example", (out / "findings.json").read_text())
