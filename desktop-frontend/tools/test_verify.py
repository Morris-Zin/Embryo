#!/usr/bin/env python3
"""Self-tests for the migration verification harness using synthetic evidence."""
from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parents[1]


def write_json(path: Path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value), encoding="utf-8")


class VerifyHarnessTest(unittest.TestCase):
    def make_case(self, tmp: Path, mutate_pixel=False, include_keyboard=True, mutate_style=False):
        web = tmp / "web" / "sales-voucher"
        native = tmp / "native" / "sales-voucher"
        web.mkdir(parents=True)
        native.mkdir(parents=True)
        left = Image.new("RGBA", (8, 8), (255, 255, 255, 255))
        right = Image.new("RGBA", (8, 8), (255, 255, 255, 255))
        if mutate_pixel:
            right.putpixel((0, 0), (0, 0, 0, 255))
        left.save(web / "reference.png")
        right.save(native / "native.png")
        control = {
            "tag": "button",
            "id": "save",
            "role": "button",
            "text": "Save",
            "keyboard": ["F9"],
            "geometry": {"x": 1, "y": 2, "width": 5, "height": 4},
            "visible": True,
            "disabled": False,
            "computedStyle": {
                "color": "rgb(23, 32, 42)",
                "backgroundColor": "rgb(255, 255, 255)",
                "fontFamily": "Inter, sans-serif",
                "fontSize": "14px",
                "fontWeight": "700",
                "borderColor": "rgb(216, 222, 230)",
                "borderWidth": "1px",
                "borderRadius": "12px",
            },
        }
        write_json(web / "dom.json", {"title": "Sales", "controls": [control]})
        write_json(web / "trace.json", {"events": [], "requests": []})
        element = {
            "accessibleRole": "Button",
            "accessibleLabel": "Save",
            "accessibleEnabled": True,
            "absolutePosition": {"x": 1, "y": 2},
            "size": {"width": 5, "height": 4},
            "computedOpacity": 1,
            "testableProperties": [
                {"name": "test-background", "typeName": "color", "value": "#ff0000ff" if mutate_style else "#ffffffff"},
                {"name": "test-foreground", "typeName": "color", "value": "#17202aff"},
                {"name": "test-border-color", "typeName": "color", "value": "#d8dee6ff"},
                {"name": "test-font-size", "typeName": "length", "value": 14},
                {"name": "test-font-weight", "typeName": "int", "value": 700},
                {"name": "test-font-family", "typeName": "string", "value": "Inter"},
                {"name": "test-border-width", "typeName": "length", "value": 1},
                {"name": "test-border-radius", "typeName": "length", "value": 12},
            ],
        }
        write_json(native / "element-tree.json", {"elements": [element]})
        if include_keyboard:
            write_json(native / "keyboard-results.json", {"shortcuts": {"F9": {"passed": True}}})
        registry = {
            "screens": [{
                "id": "sales-voucher",
                "source_route": "/sales-voucher",
                "acceptance": {"visual_max_failed_pixel_ratio": 0.0, "geometry_tolerance_px": 0.0},
            }]
        }
        write_json(tmp / "registry.json", registry)
        write_json(web / "design-tokens.json", {
            "schemaVersion": 1,
            "tokens": {
                "body": {"fontFamily": "Inter, sans-serif", "fontSize": "14px"},
                "typography": {"fontFamilies": [{"value": "Inter, sans-serif", "count": 1}], "fontSizes": [{"value": "14px", "count": 1}]},
                "colors": {"text": [{"value": "rgb(23, 32, 42)", "count": 1}]},
            },
        })
        write_json(tmp / "business.json", {"passed": True})
        write_json(tmp / "performance.json", {"passed": True, "startupRuns": [{"rows": 10000, "coldStartupMs": 100.0, "idleWorkingSetBytes": 1024}], "interactions": {"scanP95Ms": 10.0, "searchP95Ms": 20.0}, "failures": []})
        return tmp, web, native

    def run_verify(self, tmp: Path):
        return subprocess.run(
            [
                sys.executable,
                str(ROOT / "tools" / "verify.py"),
                "--registry", str(tmp / "registry.json"),
                "--web-reference", str(tmp / "web"),
                "--native-evidence", str(tmp / "native"),
                "--evidence-out", str(tmp / "out"),
                "--business-report", str(tmp / "business.json"),
                "--performance-report", str(tmp / "performance.json"),
                "--screen", "sales-voucher",
            ],
            text=True,
            capture_output=True,
        )

    def test_identical_synthetic_evidence_passes(self):
        with tempfile.TemporaryDirectory() as raw:
            tmp, _, _ = self.make_case(Path(raw))
            result = self.run_verify(tmp)
            self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
            report = json.loads((tmp / "out" / "verification-report.json").read_text())
            self.assertTrue(report["passed"])

    def test_single_pixel_difference_fails_strict_visual_gate(self):
        with tempfile.TemporaryDirectory() as raw:
            tmp, _, _ = self.make_case(Path(raw), mutate_pixel=True)
            result = self.run_verify(tmp)
            self.assertNotEqual(result.returncode, 0)
            report = json.loads((tmp / "out" / "verification-report.json").read_text())
            visual = report["results"][0]["states"][0]["checks"]["visual-comparison"]
            self.assertFalse(visual["passed"])
            self.assertEqual(visual["failedPixels"], 1)


    def test_perceptual_visual_mode_detects_structural_regression(self):
        with tempfile.TemporaryDirectory() as raw:
            tmp = Path(raw)
            reference = Image.new("RGB", (96, 64), (255, 255, 255))
            native = reference.copy()
            for x in range(12, 84):
                for y in range(12, 52):
                    native.putpixel((x, y), (0, 0, 0))
            reference_path = tmp / "reference.png"
            native_path = tmp / "native.png"
            report_path = tmp / "visual.json"
            reference.save(reference_path)
            native.save(native_path)
            result = subprocess.run(
                [
                    sys.executable,
                    str(ROOT / "tools" / "compare_screenshots.py"),
                    str(reference_path),
                    str(native_path),
                    "--report", str(report_path),
                    "--max-failed-pixel-ratio", "1.0",
                    "--min-mean-ssim", "0.95",
                    "--max-mean-absolute-channel-delta", "5",
                ],
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(result.returncode, 0)
            report = json.loads(report_path.read_text())
            self.assertEqual(report["comparisonMode"], "cross-renderer-perceptual")
            self.assertIn("meanSsim", report)
            self.assertIn("regionalFailedPixelRatio", report)

    def test_missing_behavioral_keyboard_evidence_fails(self):
        with tempfile.TemporaryDirectory() as raw:
            tmp, _, _ = self.make_case(Path(raw), include_keyboard=False)
            result = self.run_verify(tmp)
            self.assertNotEqual(result.returncode, 0)
            report = json.loads((tmp / "out" / "verification-report.json").read_text())
            keyboard = report["results"][0]["states"][0]["checks"]["keyboard"]
            self.assertFalse(keyboard["passed"])


    def test_exposed_style_regression_fails(self):
        with tempfile.TemporaryDirectory() as raw:
            tmp, _, _ = self.make_case(Path(raw), mutate_style=True)
            result = self.run_verify(tmp)
            self.assertNotEqual(result.returncode, 0)
            report = json.loads((tmp / "out" / "verification-report.json").read_text())
            structure = report["results"][0]["states"][0]["checks"]["structure"]
            self.assertFalse(structure["passed"])
            self.assertEqual(structure["styleCheckedControls"], 1)
            self.assertTrue(any(item.get("property") == "backgroundColor" for item in structure["styleFailures"]))


    def test_performance_threshold_regression_fails_independent_verifier(self):
        with tempfile.TemporaryDirectory() as raw:
            tmp, _, _ = self.make_case(Path(raw))
            registry_path = tmp / "registry.json"
            registry = json.loads(registry_path.read_text())
            registry["screens"][0]["acceptance"].update({"max_p95_input_latency_ms": 15.0, "max_idle_memory_bytes": 2048, "max_cold_startup_ms": 150.0})
            registry_path.write_text(json.dumps(registry))
            performance = json.loads((tmp / "performance.json").read_text())
            performance["interactions"]["scanP95Ms"] = 16.0
            performance["startupRuns"][0]["idleWorkingSetBytes"] = 4096
            performance["startupRuns"][0]["coldStartupMs"] = 200.0
            (tmp / "performance.json").write_text(json.dumps(performance))
            result = self.run_verify(tmp)
            self.assertNotEqual(result.returncode, 0)
            report = json.loads((tmp / "out" / "verification-report.json").read_text())
            failures = report["results"][0]["checks"]["performance"]["failures"]
            self.assertTrue(any("scanP95Ms" in failure for failure in failures))
            self.assertTrue(any("idle memory" in failure for failure in failures))
            self.assertTrue(any("cold startup" in failure for failure in failures))

    def test_design_token_extractor_fails_closed_and_merges_oracle_evidence(self):
        with tempfile.TemporaryDirectory() as raw:
            tmp = Path(raw)
            reference = tmp / "web" / "sales-voucher"
            reference.mkdir(parents=True)
            write_json(reference / "design-tokens.json", {
                "schemaVersion": 1,
                "route": "/khitmee_sales",
                "state": "initial",
                "tokens": {
                    "body": {"fontFamily": "Inter, sans-serif", "fontSize": "14px"},
                    "cssVariables": {"--primary": "#171717"},
                    "typography": {
                        "fontFamilies": [{"value": "Inter, sans-serif", "count": 3}],
                        "fontSizes": [{"value": "14px", "count": 3}],
                        "fontWeights": [{"value": "400", "count": 2}],
                        "lineHeights": [{"value": "normal", "count": 2}],
                    },
                    "colors": {
                        "text": [{"value": "rgb(23, 32, 42)", "count": 3}],
                        "backgrounds": [{"value": "rgb(255, 255, 255)", "count": 2}],
                        "borders": [{"value": "rgb(228, 231, 236)", "count": 2}],
                    },
                    "spacing": {"controlHeights": [{"value": "40px", "count": 2}]},
                    "borders": {"radii": [{"value": "12px", "count": 2}]},
                },
            })
            output = tmp / "tokens.json"
            result = subprocess.run(
                [sys.executable, str(ROOT / "tools" / "extract_design_tokens.py"), "--web-reference", str(tmp / "web"), "--output", str(output)],
                text=True,
                capture_output=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
            report = json.loads(output.read_text())
            self.assertTrue(report["passed"])
            self.assertEqual(report["primary"]["fontFamily"], "Inter")
            self.assertEqual(report["primary"]["fontSize"], "14px")
            self.assertEqual(report["primary"]["textColorHex"], "#17202a")

            empty = subprocess.run(
                [sys.executable, str(ROOT / "tools" / "extract_design_tokens.py"), "--web-reference", str(tmp / "missing"), "--output", str(tmp / "empty.json")],
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(empty.returncode, 0)


if __name__ == "__main__":
    unittest.main()
