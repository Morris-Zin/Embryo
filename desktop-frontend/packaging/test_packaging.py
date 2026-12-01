"""Verification suite for Khitmee Desktop Windows portable packaging assets and scripts."""

from __future__ import annotations

import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

PACKAGING_DIR = Path(__file__).resolve().parent
DESKTOP_ROOT = PACKAGING_DIR.parent
CRATE_DIR = DESKTOP_ROOT / "crates" / "khitmee-desktop"
ASSETS_DIR = CRATE_DIR / "assets"
BUILD_RS = CRATE_DIR / "build.rs"
PS_SCRIPT = PACKAGING_DIR / "build-portable-zip.ps1"
ICO_PATH = ASSETS_DIR / "khitmee.ico"
MANIFEST_PATH = ASSETS_DIR / "khitmee-desktop.manifest"
RC_PATH = ASSETS_DIR / "khitmee-desktop.rc"


class PackagingTests(unittest.TestCase):
    def test_ico_is_valid_multi_resolution_windows_icon(self) -> None:
        self.assertTrue(ICO_PATH.is_file(), f"Missing icon file: {ICO_PATH}")
        raw = ICO_PATH.read_bytes()
        self.assertGreater(len(raw), 64, "ICO file is unexpectedly small")

        reserved, img_type, count = struct.unpack("<HHH", raw[:6])
        self.assertEqual(reserved, 0, "ICO reserved header bytes must be 0")
        self.assertEqual(img_type, 1, "ICO type must be 1 (icon)")
        self.assertGreaterEqual(count, 4, f"Expected multi-size ICO (>=4 sizes), got {count}")

        from PIL import Image

        with Image.open(ICO_PATH) as img:
            self.assertEqual(img.format, "ICO")
            sizes = img.info.get("sizes", set())
            self.assertIn((16, 16), sizes)
            self.assertIn((32, 32), sizes)
            self.assertIn((256, 256), sizes)

    def test_manifest_is_valid_windows_xml(self) -> None:
        self.assertTrue(MANIFEST_PATH.is_file(), f"Missing manifest: {MANIFEST_PATH}")
        tree = ET.parse(MANIFEST_PATH)
        root = tree.getroot()
        self.assertTrue(root.tag.endswith("assembly"), f"Unexpected root tag: {root.tag}")

        text = MANIFEST_PATH.read_text(encoding="utf-8")
        self.assertIn("asInvoker", text)
        self.assertIn("PerMonitorV2", text)
        self.assertIn("8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a", text)

    def test_rc_references_existing_assets_and_compiles_if_rc_available(self) -> None:
        self.assertTrue(RC_PATH.is_file(), f"Missing RC script: {RC_PATH}")
        rc_text = RC_PATH.read_text(encoding="utf-8")
        self.assertIn('1 ICON "khitmee.ico"', rc_text)
        self.assertIn('1 24 "khitmee-desktop.manifest"', rc_text)
        self.assertIn("VERSIONINFO", rc_text)
        self.assertNotIn("#include", rc_text, "RC script must be self-contained without SDK headers")

        rc_exe = shutil.which("rc.exe")
        if rc_exe is None:
            kits_root = Path(r"C:\Program Files (x86)\Windows Kits\10\bin")
            if kits_root.is_dir():
                candidates = sorted(kits_root.glob("*/x64/rc.exe"), reverse=True)
                if candidates:
                    rc_exe = str(candidates[0])

        if rc_exe is not None:
            with tempfile.TemporaryDirectory() as tmpdir:
                res_out = Path(tmpdir) / "khitmee-desktop.res"
                proc = subprocess.run(
                    [rc_exe, "/nologo", "/fo", str(res_out), str(RC_PATH)],
                    cwd=str(ASSETS_DIR),
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(
                    proc.returncode,
                    0,
                    f"rc.exe failed:\nstdout: {proc.stdout}\nstderr: {proc.stderr}",
                )
                self.assertTrue(res_out.is_file() and res_out.stat().st_size > 0)

    def test_build_rs_preserves_slint_and_adds_no_external_deps(self) -> None:
        self.assertTrue(BUILD_RS.is_file(), f"Missing build.rs: {BUILD_RS}")
        text = BUILD_RS.read_text(encoding="utf-8")
        self.assertIn('slint_build::compile_with_config("ui/app.slint"', text)
        self.assertIn("cargo:rerun-if-changed=assets/khitmee.ico", text)
        self.assertIn("cargo:rerun-if-changed=assets/khitmee-desktop.manifest", text)
        self.assertIn("cargo:rerun-if-changed=assets/khitmee-desktop.rc", text)
        self.assertIn("cargo:rustc-link-arg-bin=khitmee-desktop=", text)
        # Ensure no third-party build-dependencies are referenced
        for forbidden in ("winres::", "embed_resource::", "winresource::"):
            self.assertNotIn(forbidden, text)

    def test_powershell_script_syntax_and_requirements(self) -> None:
        self.assertTrue(PS_SCRIPT.is_file(), f"Missing packaging script: {PS_SCRIPT}")
        script_text = PS_SCRIPT.read_text(encoding="utf-8")
        for token in (
            "cargo-msvc.cmd",
            "vcvars64.bat",
            "OPENSSL_DIR",
            "--locked",
            "khitmee-desktop",
            "libcrypto*.dll",
            "libssl*.dll",
            "Launch Khitmee Desktop.cmd",
            "README.txt",
            "Khitmee-Desktop-win64",
        ):
            self.assertIn(token, script_text, f"Missing expected token in PS script: {token}")

        # Parse script with PowerShell AST parser to verify zero syntax errors
        pwsh = shutil.which("powershell") or shutil.which("pwsh")
        self.assertIsNotNone(pwsh, "PowerShell must be available on Windows to validate script syntax")
        ps_check = (
            "$errors = $null; "
            f"[void][System.Management.Automation.Language.Parser]::ParseFile('{PS_SCRIPT}', [ref]$null, [ref]$errors); "
            "if ($errors -and $errors.Count -gt 0) { "
            "  $errors | ForEach-Object { Write-Error $_.Message }; exit 1 "
            "} "
            "Write-Output 'PS_SYNTAX_OK'"
        )
        proc = subprocess.run(
            [pwsh, "-NoProfile", "-Command", ps_check],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            proc.returncode,
            0,
            f"PowerShell syntax check failed:\nstdout: {proc.stdout}\nstderr: {proc.stderr}",
        )
        self.assertIn("PS_SYNTAX_OK", proc.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
