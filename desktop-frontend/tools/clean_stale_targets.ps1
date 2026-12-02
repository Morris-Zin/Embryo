# List disposable native build targets. Pass -Delete to remove eligible targets.
[CmdletBinding(SupportsShouldProcess)]
param(
    [switch]$Delete,
    [string]$WorktreesRoot = (Join-Path $env:USERPROFILE '.t3\worktrees')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') { throw 'Run this script in x64 PowerShell on Windows.' }

# CIM exposes executable paths and command lines. Read the CWD from the process
# parameters as well: cargo may be launched with no checkout path in its arguments.
if (!('KhitmeeProcessDirectory' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class KhitmeeProcessDirectory {
    [DllImport("kernel32", SetLastError = true)]
    private static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32")]
    private static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32", SetLastError = true)]
    private static extern bool ReadProcessMemory(IntPtr handle, IntPtr address, byte[] buffer,
        UIntPtr length, out UIntPtr bytesRead);
    [DllImport("ntdll")]
    private static extern int NtQueryInformationProcess(IntPtr handle, int infoClass,
        byte[] buffer, int length, out int returned);

    private static byte[] Read(IntPtr process, long address, int length) {
        byte[] data = new byte[length];
        UIntPtr read;
        if (!ReadProcessMemory(process, new IntPtr(address), data, (UIntPtr)length, out read))
            throw new Win32Exception();
        return data;
    }

    private static byte[] Query(IntPtr process, int infoClass, int length) {
        byte[] data = new byte[length];
        int returned;
        if (NtQueryInformationProcess(process, infoClass, data, length, out returned) != 0)
            throw new InvalidOperationException("Cannot query process parameters.");
        return data;
    }

    public static string Get(int pid) {
        // PROCESS_QUERY_INFORMATION | PROCESS_VM_READ
        IntPtr process = OpenProcess(0x410, false, pid);
        if (process == IntPtr.Zero) throw new Win32Exception();
        try {
            // ProcessWow64Information returns the 32-bit PEB, or zero for a native process.
            long peb = BitConverter.ToInt64(Query(process, 26, 8), 0);
            bool wow64 = peb != 0;
            if (!wow64) peb = BitConverter.ToInt64(Query(process, 0, 48), 8);
            byte[] pointer = Read(process, peb + (wow64 ? 0x10 : 0x20), wow64 ? 4 : 8);
            long parameters = wow64 ? BitConverter.ToUInt32(pointer, 0) : BitConverter.ToInt64(pointer, 0);
            // RTL_USER_PROCESS_PARAMETERS.CurrentDirectory.DosPath is a UNICODE_STRING.
            byte[] directory = Read(process, parameters + (wow64 ? 0x24 : 0x38), wow64 ? 8 : 16);
            int length = BitConverter.ToUInt16(directory, 0);
            long buffer = wow64 ? BitConverter.ToUInt32(directory, 4) : BitConverter.ToInt64(directory, 8);
            if (length == 0 || length % 2 != 0) throw new InvalidOperationException("Invalid process CWD.");
            return Encoding.Unicode.GetString(Read(process, buffer, length));
        } finally {
            CloseHandle(process);
        }
    }
}
'@
}

function Test-Within([string]$Path, [string]$Directory) {
    if (!$Path) { return $false }
    $absolute = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    return $absolute -eq $Directory -or $absolute.StartsWith("$Directory\", [StringComparison]::OrdinalIgnoreCase)
}

function Get-DesktopProcesses {
    $names = @('cargo.exe', 'rustc.exe', 'khitmee-desktop.exe', 'rust-lld.exe', 'link.exe', 'cl.exe', 'rc.exe')
    $filter = ($names | ForEach-Object { "Name = '$_'" }) -join ' OR '
    foreach ($process in Get-CimInstance Win32_Process -Filter $filter) {
        try {
            $directory = [KhitmeeProcessDirectory]::Get($process.ProcessId)
        } catch {
            # A process that exited since enumeration cannot keep using a target.
            if (!(Get-Process -Id $process.ProcessId -ErrorAction SilentlyContinue)) { continue }
            $directory = $null
        }
        [pscustomobject]@{
            Id = $process.ProcessId
            Name = $process.Name
            Directory = $directory
            Image = $process.ExecutablePath
            CommandLine = $process.CommandLine
        }
    }
}

function Get-ActiveReason($Processes, [string]$Worktree) {
    $argumentPath = [regex]::Escape($Worktree) + '(?:[\\"\s]|$)'
    foreach ($process in $Processes) {
        if (!$process.Directory -or !$process.Image -or !$process.CommandLine) {
            return "could not inspect $($process.Name) PID $($process.Id)"
        }
        if ((Test-Within $process.Directory $Worktree) -or (Test-Within $process.Image $Worktree) -or
            $process.CommandLine.Replace('/', '\') -match $argumentPath) {
            return "$($process.Name) PID $($process.Id) is using the worktree"
        }
    }
}

function Assert-RegularDirectoryPath([string]$Path) {
    $directory = Get-Item -LiteralPath $Path -Force
    while ($directory) {
        if ($directory -isnot [IO.DirectoryInfo] -or ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw "Unsafe directory path: $($directory.FullName)"
        }
        $directory = $directory.Parent
    }
}

function Measure-Target([string]$Target) {
    Assert-RegularDirectoryPath $Target
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($Target)
    $bytes = [long]0
    while ($pending.Count) {
        foreach ($entry in Get-ChildItem -LiteralPath $pending.Pop() -Force) {
            if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Target contains a reparse point: $($entry.FullName)"
            }
            if ($entry.PSIsContainer) { $pending.Push($entry.FullName) }
            else { $bytes += $entry.Length }
        }
    }
    return $bytes
}

$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
$root = (Resolve-Path -LiteralPath $WorktreesRoot).Path.TrimEnd('\')
Assert-RegularDirectoryPath $root
$integrationRefs = @('refs/heads/main', 'refs/heads/feat/desktop-polish')
$remoteRefs = @{}
$heads = git -C $repo ls-remote --heads origin
if ($LASTEXITCODE -ne 0) { throw 'Could not verify origin branches.' }
foreach ($line in $heads) {
    $sha, $ref = $line -split '\s+', 2
    $remoteRefs[$ref] = $sha
}
if (!$remoteRefs.Count) { throw 'Origin returned no branch refs.' }

$inventory = git -C $repo worktree list --porcelain -z
if ($LASTEXITCODE -ne 0) { throw 'Could not list Git worktrees.' }
$processes = @(Get-DesktopProcesses)
foreach ($record in (($inventory -join "`n") -split '\x00\x00')) {
    $fields = @{}
    foreach ($field in ($record -split '\x00')) {
        $key, $value = $field -split ' ', 2
        if ($key) { $fields[$key] = $value }
    }
    $ref = $fields['branch']
    if (!$ref -or $ref -in $integrationRefs -or $fields.ContainsKey('prunable')) { continue }
    $worktree = [IO.Path]::GetFullPath($fields['worktree']).TrimEnd('\')
    if ($worktree -eq $repo -or $worktree -eq $root -or !(Test-Within $worktree $root)) { continue }

    $reason = $null
    foreach ($integrationRef in $integrationRefs) {
        if (!$remoteRefs.ContainsKey($integrationRef)) { continue }
        $tip = $remoteRefs[$integrationRef]
        git -C $repo cat-file -e "$tip^{commit}" 2>$null
        if ($LASTEXITCODE -ne 0) { continue }
        git -C $repo merge-base --is-ancestor $fields['HEAD'] $tip
        if ($LASTEXITCODE -eq 0) { $reason = "merged into $integrationRef"; break }
        if ($LASTEXITCODE -ne 1) { throw "Could not verify ancestry of $ref." }
    }
    if (!$reason) {
        $branch = $ref.Substring('refs/heads/'.Length)
        $remote = git -C $repo config --get "branch.$branch.remote"
        $upstream = git -C $repo config --get "branch.$branch.merge"
        if ($remote -ne 'origin' -or !$upstream -or $remoteRefs.ContainsKey($upstream)) { continue }
        $reason = "deleted upstream $upstream"
    }

    $target = Join-Path $worktree 'desktop-frontend\target'
    if (!(Test-Path -LiteralPath $target -PathType Container)) { continue }
    $blocked = if ($fields.ContainsKey('locked')) { 'Git worktree is locked' } else { Get-ActiveReason $processes $worktree }
    $bytes = $null
    try { $bytes = Measure-Target $target } catch { $blocked = $_.Exception.Message }
    $status = if ($blocked) { "skipped: $blocked" } else { 'eligible (dry run)' }
    if (!$blocked -and $Delete -and $PSCmdlet.ShouldProcess($target, 'Remove stale desktop target')) {
        $currentRef = git -C $worktree symbolic-ref --quiet HEAD
        $currentHead = git -C $worktree rev-parse HEAD
        $active = Get-ActiveReason @(Get-DesktopProcesses) $worktree
        if ($active) {
            $status = "skipped: $active"
        } elseif ($currentRef -ne $ref -or $currentHead -ne $fields['HEAD']) {
            $status = 'skipped: worktree branch or commit changed during scan'
        } else {
            Assert-RegularDirectoryPath $target
            Remove-Item -LiteralPath $target -Force -Recurse
            $status = 'removed'
        }
    }
    [pscustomobject]@{ Branch = $ref; Reason = $reason; Bytes = $bytes; Status = $status; Target = $target }
}
