"""Verification suite for Khitmee Desktop Windows portable packaging assets and scripts."""

from __future__ import annotations

import shutil
import struct
import subprocess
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
LAUNCHER_PATH = PACKAGING_DIR / "Launch Khitmee Desktop.cmd"
README_TEMPLATE_PATH = PACKAGING_DIR / "README.txt"
SHORTCUT_SCRIPT = PACKAGING_DIR / "Install Start Menu Shortcut.ps1"
ICO_PATH = ASSETS_DIR / "khitmee.ico"
MANIFEST_PATH = ASSETS_DIR / "khitmee-desktop.manifest"
RC_PATH = ASSETS_DIR / "khitmee-desktop.rc"


def assert_powershell_syntax(testcase: unittest.TestCase, script_path: Path) -> None:
    """Fail unless PowerShell's own parser accepts the script without syntax errors."""
    pwsh = shutil.which("powershell") or shutil.which("pwsh")
    testcase.assertIsNotNone(pwsh, "PowerShell must be available on Windows to validate script syntax")
    escaped_path = str(script_path).replace("'", "''")
    ps_check = (
        "$errors = $null; "
        f"[void][System.Management.Automation.Language.Parser]::ParseFile('{escaped_path}', [ref]$null, [ref]$errors); "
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
    testcase.assertEqual(
        proc.returncode,
        0,
        f"PowerShell syntax check failed:\nstdout: {proc.stdout}\nstderr: {proc.stderr}",
    )
    testcase.assertIn("PS_SYNTAX_OK", proc.stdout)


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
        self.assertNotIn("VERSIONINFO", rc_text, "VERSIONINFO must be generated dynamically by build.rs")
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

    def test_build_rs_generates_windows_version_resource_from_cargo_and_git(self) -> None:
        text = BUILD_RS.read_text(encoding="utf-8")
        for token in (
            "render_version_resource",
            "khitmee-version.rc",
            "CARGO_PKG_VERSION",
            "KHITMEE_GIT_SHA",
            "rev-parse",
            "symbolic-full-name",
            "version_parts",
            'VALUE "ProductName", "Khitmee Desktop"',
            'VALUE "GitCommit", "{git_sha}"',
            'VALUE "BuildMetadata", "git-commit={git_sha}"',
        ):
            self.assertIn(token, text)
        self.assertNotIn("FILEVERSION 0,1,0,0", text, "version must not be hard-coded")

    def test_launcher_is_credential_free_and_env_is_optional_automation_only(self) -> None:
        self.assertTrue(LAUNCHER_PATH.is_file(), f"Missing launcher template: {LAUNCHER_PATH}")
        raw = LAUNCHER_PATH.read_bytes()
        self.assertIn(b"\r\n", raw, "Batch launcher must use CRLF line endings")
        self.assertNotIn(b"\r\r\n", raw, "Batch launcher must not have doubled CR bytes")
        text = raw.decode("ascii")
        self.assertIn("khitmee-desktop.exe", text)
        self.assertIn('if exist "%~dp0khitmee.env"', text)
        self.assertIn("optional automation input only", text)
        self.assertIn('start "" /D "%~dp0"', text)
        # No credential variable is hard-coded or written by the launcher. A user-created
        # khitmee.env remains arbitrary automation input and is never part of the archive.
        for forbidden in ("KHITMEE_ERP_PASS=", "KHITMEE_ERP_PASSWORD=", "echo password", "echo %"):
            self.assertNotIn(forbidden, text)

    def test_readme_template_documents_credential_free_first_run(self) -> None:
        self.assertTrue(README_TEMPLATE_PATH.is_file(), f"Missing README template: {README_TEMPLATE_PATH}")
        text = README_TEMPLATE_PATH.read_text(encoding="utf-8")
        normalized = " ".join(text.split())
        for token in (
            "{{RUNTIME_DLLS}}",
            "This package does not contain credentials",
            "Windows Credential Manager",
            "restore the last route",
            "khitmee.env is not required",
            "test automation only",
            "software renderer",
            "Optional Start Menu shortcut",
            "Install Start Menu Shortcut.ps1",
            "no administrator rights",
        ):
            self.assertIn(token, normalized)
        self.assertNotIn("Administrator", text, "README must not suggest or ship a default credential")

    def test_start_menu_shortcut_script_is_per_user_and_credential_free(self) -> None:
        self.assertTrue(SHORTCUT_SCRIPT.is_file(), f"Missing shortcut installer: {SHORTCUT_SCRIPT}")
        text = SHORTCUT_SCRIPT.read_text(encoding="utf-8")
        for token in (
            "[Environment+SpecialFolder]::Programs",
            "WScript.Shell",
            "khitmee-desktop.exe",
            "$shortcut.TargetPath = $ExePath",
            "$shortcut.WorkingDirectory = $PortableRoot",
            "-Remove",
            "No administrator rights",
        ):
            self.assertIn(token, text)
        for forbidden in (
            "CommonPrograms",
            "AllUsers",
            "RequireAdministrator",
            "runas",
            "KHITMEE_ERP_PASSWORD=",
            "KHITMEE_ERP_PASS=",
        ):
            self.assertNotIn(forbidden, text)
        assert_powershell_syntax(self, SHORTCUT_SCRIPT)

    def test_powershell_script_syntax_and_requirements(self) -> None:
        self.assertTrue(PS_SCRIPT.is_file(), f"Missing packaging script: {PS_SCRIPT}")
        script_text = PS_SCRIPT.read_text(encoding="utf-8")
        for token in (
            "cargo-msvc.cmd",
            "vcvars64.bat",
            "OPENSSL_DIR",
            "--locked",
            "khitmee-desktop",
            "Get-ImportedDlls",
            "dumpbin",
            "software renderer",
            "Launch Khitmee Desktop.cmd",
            "Install Start Menu Shortcut.ps1",
            "README.txt",
            "khitmee.ico",
            "Write-DeterministicZip",
            "System.IO.Compression.ZipArchive",
            "DateTimeOffset]::new(1980, 1, 1",
            "LastWriteTime.DateTime",
            "MaxZipBytes = 26437222",
            "uiautomationcore.dll",
            "dwrite.dll",
            "opengl32.dll",
            "return $runtime.ToArray()",
            "Khitmee-Desktop-win64",
        ):
            self.assertIn(token, script_text, f"Missing expected token in PS script: {token}")

        self.assertNotIn("CreateFromDirectory", script_text, "zip creation must use explicit deterministic entries")
        self.assertNotIn("Get-Date", script_text, "packaged content must not embed build timestamps")
        self.assertNotRegex(script_text, r"Copy-Item[^\n]+khitmee\.env", "khitmee.env must never be copied into the bundle")
        self.assertNotIn("KHITMEE_ERP_PASSWORD=", script_text)
        self.assertNotIn("KHITMEE_ERP_PASS=", script_text)

        assert_powershell_syntax(self, PS_SCRIPT)


if __name__ == "__main__":
    unittest.main(verbosity=2)
