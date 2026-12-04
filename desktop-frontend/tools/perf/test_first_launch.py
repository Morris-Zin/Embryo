"""Portable shortcut and first-launch gate regressions."""

from contextlib import redirect_stdout
from importlib.util import module_from_spec, spec_from_file_location
from io import StringIO
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from types import ModuleType
import unittest
from unittest.mock import patch


# The CLI reduction only needs fake timings. Leave the Win32 probe out of this
# import so the same gate test can also run on non-Windows tool test runners.
spec = spec_from_file_location("first_launch_under_test", Path(__file__).with_name("first_launch.py"))
first_launch = module_from_spec(spec)
measure = ModuleType("measure")
measure.FILETIME = measure.PROCESS_QUERY_INFORMATION = measure.kernel32 = None
with patch.dict(sys.modules, {"measure": measure}):
    spec.loader.exec_module(first_launch)

DESKTOP = Path(__file__).resolve().parents[2]


class FirstLaunchTests(unittest.TestCase):
    @unittest.skipUnless(sys.platform == "win32", "the Start Menu installer requires Windows")
    def test_installed_shortcut_first_shell_paint_is_within_400_ms(self):
        override = os.getenv("KHITMEE_DESKTOP_EXE")
        target = Path(os.environ.get("CARGO_TARGET_DIR", DESKTOP / "target"))
        candidates = [Path(override)] if override else [
            root / profile / first_launch.PORTABLE_EXE
            for root in (target, target / "x86_64-pc-windows-msvc")
            for profile in ("release", "verify", "debug")
        ]
        exe = next((path.resolve() for path in candidates if path.is_file()), None)
        if exe is None:
            self.skipTest("built khitmee-desktop.exe not found; set KHITMEE_DESKTOP_EXE or CARGO_TARGET_DIR")

        # Import the real Win32 clock and trace probe for this test.
        with patch.object(sys, "path", [str(Path(__file__).resolve().parent), *sys.path]):
            import first_launch as runtime

        with TemporaryDirectory(prefix="khitmee-shortcut-test-") as directory:
            root = Path(directory)
            package = root / "portable"
            package.mkdir()
            staged = package / runtime.PORTABLE_EXE
            shutil.copy2(exe, staged)
            for dll in exe.parent.glob("*.dll"):
                shutil.copy2(dll, package / dll.name)
            shutil.copy2(DESKTOP / "packaging" / runtime.SHORTCUT_INSTALLER, package)
            runtime.install_shortcut(package, root / "setup-profile", "software")

            # Resolve the .lnk just as Explorer would, then use the measurement
            # helper to launch its target and own the lifetime of that process.
            result = subprocess.run(
                ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
                 "$s = (New-Object -ComObject WScript.Shell).CreateShortcut($env:TEST_SHORTCUT); "
                 "@{ target = $s.TargetPath; cwd = $s.WorkingDirectory; args = $s.Arguments } "
                 "| ConvertTo-Json -Compress"],
                env={**os.environ, "TEST_SHORTCUT": str(root / "Programs/Khitmee Desktop.lnk")},
                capture_output=True, text=True, check=True, timeout=15,
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
            link = json.loads(result.stdout)
            self.assertEqual(Path(link["target"]).resolve(), staged)
            self.assertEqual(Path(link["cwd"]).resolve(), package)
            self.assertEqual(link["args"], "")
            paint = runtime.launch(Path(link["target"]), Path(link["cwd"]), root / "launch-profile",
                                   "software", launch_args=())
            self.assertLessEqual(paint["shell_ms"], 400, f"first shell paint from {exe}: {paint}")

    def test_installer_waits_for_hidden_warmup_before_publishing_shortcut(self):
        installer = (DESKTOP / "packaging" / first_launch.SHORTCUT_INSTALLER).read_text(encoding="utf-8")
        warmup = re.search(r'^\s*Start-Process\s+([^\n]+)', installer, re.MULTILINE)
        self.assertIsNotNone(warmup)
        for argument in ('-FilePath $ExePath', '-ArgumentList "--warmup"',
                         '-WorkingDirectory $PortableRoot', '-WindowStyle Hidden', '-Wait'):
            self.assertIn(argument, warmup[1])
        self.assertLess(warmup.end(), installer.index("$shell.CreateShortcut($ShortcutPath)"))
        self.assertLess(warmup.end(), installer.index("$shortcut.Save()"))

    def test_warmup_returns_before_state_credentials_or_single_instance(self):
        source = (DESKTOP / "crates/khitmee-desktop/src/main.rs").read_text(encoding="utf-8")
        main = source.split("fn main() ->", 1)[1]
        warmup = re.search(r'if [^\n]*"--warmup"[^\n]*\{\s*return Ok\(\(\)\);\s*\}', main)
        self.assertIsNotNone(warmup)
        for operation in ('env::var_os("KHITMEE_STATE_DIR")', "default_state_path(",
                          "acquire_single_instance(", "app_state::session_store(", "app_state::load_state("):
            self.assertLess(warmup.end(), main.index(operation), operation)

    def test_cli_gates_on_slowest_post_setup_paint(self):
        with TemporaryDirectory() as directory:
            package = Path(directory)
            for name in (first_launch.PORTABLE_EXE, first_launch.SHORTCUT_INSTALLER):
                (package / name).touch()
            for worst, expected_exit in ((399.9, 0), (400.0, 0), (400.1, 1)):
                with self.subTest(worst=worst):
                    paints = iter((392.0, worst))

                    def paint(exe, cwd, profile, backend, *, launch_args):
                        self.assertEqual(exe.parent, cwd)
                        self.assertEqual(launch_args, ())
                        return {"shell_ms": next(paints) if cwd.name == "after_setup" else 850.0}

                    argv = ["first_launch", "--portable-dir", str(package), "--trials", "2"]
                    with (patch.object(sys, "argv", argv),
                          patch.object(first_launch, "install_shortcut", return_value=1234.0) as setup,
                          patch.object(first_launch, "launch", side_effect=paint),
                          redirect_stdout(StringIO()) as output):
                        self.assertEqual(first_launch.main(), expected_exit)
                    self.assertEqual(setup.call_count, 2)
                    evidence = json.loads(output.getvalue())
                    self.assertEqual(evidence["post_setup_first_launch_shell_ms"], worst)
                    self.assertEqual(evidence["shell_budget_ms"], 400)
                    self.assertEqual(evidence["within_budget"], expected_exit == 0)


if __name__ == "__main__":
    unittest.main()
