Khitmee Desktop (Portable Windows x64)
======================================

Contents
--------
  - khitmee-desktop.exe          Native Rust + Slint desktop application
  - Launch Khitmee Desktop.cmd   Portable launcher
  - Install Start Menu Shortcut.ps1
                                  Optional per-user Start Menu shortcut installer
{{RUNTIME_DLLS}}
  - khitmee.ico                  Application icon

Quick Start
-----------
1. Extract this entire folder to any writable location (for example,
   C:\Khitmee-Desktop\). Keep the executable and DLL files together.
2. Run the Start Menu shortcut setup below once for this extracted copy. It
   runs a hidden warm-up before creating the shortcut.
3. Open "Khitmee Desktop" from Start. You can also double-click
   "Launch Khitmee Desktop.cmd" or run khitmee-desktop.exe directly.
4. On first run, enter your ERPNext server URL, username, and password in the
   sign-in screen. This package does not contain credentials.
5. After a successful sign-in, the session is stored in Windows Credential
   Manager. Later launches validate that session, restore the last route, and
   go straight into the workspace when the session is still valid.

khitmee.env is not required. It is optional input for test automation only and
is never shipped in this archive. Do not place real production passwords in a
portable copy of khitmee.env.

Optional Start Menu shortcut
----------------------------
Run this per-user script from the extracted folder (no administrator rights):

  powershell -NoProfile -ExecutionPolicy Bypass -File ".\Install Start Menu Shortcut.ps1"

To remove the entry later, run the same command with -Remove.
You can skip this setup and launch from the folder. In that case Windows does
its first-execution work during your first interactive launch.

Runtime notes
-------------
Khitmee Desktop uses the Slint software renderer; no GPU or renderer DLL is
required. Runtime DLLs are included only when the built executable imports
them. The Windows version resource in khitmee-desktop.exe contains the product
name, application version, and git commit used for the build.

Troubleshooting
---------------
- If Windows SmartScreen prompts on first run, click "More info" ->
  "Run anyway".
- If sign-in fails, check the server URL and confirm that the ERPNext site is
  reachable from this machine.
- To reset local window/route state, sign out from Settings or remove
  %APPDATA%\Khitmee\desktop-state.json while the app is closed.
