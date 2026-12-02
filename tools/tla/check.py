"""Run the repository's TLA+ models with a pinned TLC distribution."""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
SPEC_DIR = Path(__file__).resolve().parent / "specs"
# Pin a stable release only: TLA+ pre-releases (e.g. v1.8.0, "rolling") are
# republished under the same tag, so their hash changes and the pin breaks.
TLA2TOOLS_VERSION = "1.7.4"
TLA2TOOLS_SHA256 = "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"
TLA2TOOLS_URL = (
    "https://github.com/tlaplus/tlaplus/releases/download/"
    f"v{TLA2TOOLS_VERSION}/tla2tools.jar"
)
JAVA_MIN_MAJOR = 17
TLC_TIMEOUT_SECONDS = 120

VIOLATION_RE = re.compile(
    r"(Invariant\s+\S+\s+(?:is|was)\s+violated|Temporal propert(?:y|ies)\s+.*?(?:was|were)\s+violated|"
    r"Property\s+\S+\s+(?:is|was)\s+violated|Deadlock reached)",
    re.IGNORECASE,
)
JAVA_VERSION_RE = re.compile(r'version "([^"]+)"')


class CheckError(RuntimeError):
    pass


def cache_dir() -> Path:
    override = os.environ.get("KHITMEE_TLA_CACHE")
    return Path(override) if override else ROOT / ".autoloop" / "tmp" / "tla"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def ensure_tla2tools() -> Path:
    directory = cache_dir()
    jar = directory / f"tla2tools-{TLA2TOOLS_VERSION}.jar"
    if jar.exists():
        actual = sha256_file(jar)
        if actual != TLA2TOOLS_SHA256:
            raise CheckError(
                f"pinned tla2tools.jar hash mismatch at {jar}: expected "
                f"{TLA2TOOLS_SHA256}, got {actual}; refusing to run it"
            )
        return jar

    directory.mkdir(parents=True, exist_ok=True)
    fd, temporary_name = tempfile.mkstemp(prefix="tla2tools-", suffix=".download", dir=directory)
    temporary = Path(temporary_name)
    try:
        with os.fdopen(fd, "wb") as output, urllib.request.urlopen(TLA2TOOLS_URL, timeout=30) as response:
            shutil.copyfileobj(response, output)
        actual = sha256_file(temporary)
        if actual != TLA2TOOLS_SHA256:
            raise CheckError(
                f"downloaded tla2tools.jar hash mismatch: expected {TLA2TOOLS_SHA256}, "
                f"got {actual}; refusing to run it"
            )
        temporary.replace(jar)
    finally:
        temporary.unlink(missing_ok=True)
    return jar


def java_major_version() -> tuple[str, int]:
    java = shutil.which("java")
    if java is None:
        raise CheckError("Java 17+ is required to run TLC, but no java executable was found on PATH")
    result = subprocess.run(
        [java, "-version"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=15
    )
    output = result.stdout + result.stderr
    match = JAVA_VERSION_RE.search(output)
    if result.returncode != 0 or match is None:
        raise CheckError("Java 17+ is required to run TLC, but java -version did not report a version")
    parts = match.group(1).split(".")
    try:
        major = int(parts[1]) if parts[0] == "1" and len(parts) > 1 else int(parts[0])
    except (ValueError, IndexError):
        raise CheckError(f"could not parse the Java version reported as {match.group(1)!r}") from None
    if major < JAVA_MIN_MAJOR:
        raise CheckError(f"Java {JAVA_MIN_MAJOR}+ is required to run TLC, but java is version {match.group(1)}")
    return java, major


def config_expectation(spec_name: str, config: Path) -> str | None:
    name = config.name
    if name == f"{spec_name}.cfg":
        return "pass"
    if name.startswith(f"{spec_name}.bug") and name.endswith(".cfg"):
        return "violation"
    return None


def configs_for(spec: Path) -> list[tuple[Path, str]]:
    configs = []
    for config in sorted(SPEC_DIR.glob(f"{spec.stem}*.cfg")):
        expectation = config_expectation(spec.stem, config)
        if expectation is not None:
            configs.append((config, expectation))
    return configs


def run_tlc(java: str, jar: Path, spec: Path, config: Path) -> subprocess.CompletedProcess[str]:
    with tempfile.TemporaryDirectory(prefix="tlc-run-", dir=cache_dir()) as directory:
        work = Path(directory)
        local_spec = work / spec.name
        local_config = work / config.name
        shutil.copyfile(spec, local_spec)
        shutil.copyfile(config, local_config)
        command = [
            java,
            "-XX:+UseParallelGC",
            "-cp",
            str(jar),
            "tlc2.TLC",
            "-config",
            local_config.name,
            "-workers",
            "auto",
            local_spec.name,
        ]
        try:
            return subprocess.run(
                command,
                cwd=work,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                timeout=TLC_TIMEOUT_SECONDS,
            )
        except subprocess.TimeoutExpired as error:
            output = error.stdout or ""
            if isinstance(output, bytes):
                output = output.decode(errors="replace")
            return subprocess.CompletedProcess(command, 124, output + "\nTLC timed out\n", "")


def diagnostic_excerpt(output: str) -> str:
    lines = [line for line in output.splitlines() if line.strip()]
    interesting = [line for line in lines if "Error:" in line or "error" in line.lower()]
    chosen = interesting[:4] if interesting else lines[-4:]
    return " | ".join(line.strip() for line in chosen)


def check_specs(spec_filter: str | None) -> int:
    try:
        java, _major = java_major_version()
    except CheckError as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2

    try:
        jar = ensure_tla2tools()
    except (CheckError, OSError, urllib.error.URLError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 1

    specs = sorted(SPEC_DIR.glob("*.tla"))
    if spec_filter:
        specs = [spec for spec in specs if spec.stem == spec_filter]
        if not specs:
            print(f"ERROR: no TLA+ spec named {spec_filter!r} in {SPEC_DIR}", file=sys.stderr)
            return 1
    if not specs:
        print(f"ERROR: no TLA+ specs found in {SPEC_DIR}", file=sys.stderr)
        return 1

    failed = False
    for spec in specs:
        configs = configs_for(spec)
        if not any(expectation == "pass" for _config, expectation in configs):
            print(f"FAIL {spec.stem}: missing required passing config {spec.stem}.cfg")
            failed = True
            continue
        if not any(expectation == "violation" for _config, expectation in configs):
            print(f"FAIL {spec.stem}: missing at least one vacuity-guard bug config")
            failed = True
            continue
        for config, expectation in configs:
            result = run_tlc(java, jar, spec, config)
            output = result.stdout or ""
            violation = VIOLATION_RE.search(output) is not None
            if expectation == "pass":
                ok = result.returncode == 0 and not violation
                status = "PASS" if ok else "FAIL"
                detail = "TLC passed as expected" if ok else "expected TLC to pass"
            else:
                ok = violation
                status = "PASS" if ok else "FAIL"
                detail = (
                    "TLC found the expected violation"
                    if ok
                    else "expected an invariant/property violation (vacuity guard)"
                )
            print(f"{status} {config.name}: {detail}")
            if not ok:
                failed = True
                excerpt = diagnostic_excerpt(output)
                if excerpt:
                    print(f"  {config.name}: {excerpt}", file=sys.stderr)
    return 1 if failed else 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--spec", help="run only the named spec, without the .tla extension")
    args = parser.parse_args(argv)
    return check_specs(args.spec)



if __name__ == "__main__":
    raise SystemExit(main())
