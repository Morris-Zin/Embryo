"""Run the repository's TLA+ models with a pinned TLC distribution."""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.request
from collections.abc import Iterator
from pathlib import Path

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
TLC_COMPLETED = "Model checking completed. No error has been found."
TLC_VIOLATION_EXITS = {"deadlock": 11, "invariant": 12, "property": 13}

VIOLATION_RE = re.compile(
    r"(Invariant\s+\S+\s+(?:is|was)\s+violated|Temporal propert(?:y|ies)\s+.*?(?:was|were)\s+violated|"
    r"Property\s+\S+\s+(?:is|was)\s+violated|Deadlock reached)",
    re.IGNORECASE,
)
JAVA_VERSION_RE = re.compile(r'version "([^"]+)"')
BUG_EXPECTATION_RE = re.compile(
    r"\\\*[ \t]+EXPECT_VIOLATION[ \t]+(invariant|property|deadlock)(?:[ \t]+([A-Za-z_][A-Za-z0-9_]*))?[ \t]*"
)
CONFIG_TOKEN_RE = re.compile(r'\\\*[^\r\n]*|"(?:\\.|[^"\\])*"|\(\*|[A-Za-z0-9_]+|\S')
BLOCK_COMMENT_RE = re.compile(r"\(\*|\*\)")
# TLC 1.7.4 ModelConfig.ALL_KEYWORDS. The next keyword terminates a property list.
CONFIG_KEYWORDS = frozenset({
    "CONSTANT", "CONSTANTS", "CONSTRAINT", "CONSTRAINTS", "ACTION_CONSTRAINT", "ACTION_CONSTRAINTS",
    "INVARIANT", "INVARIANTS", "INIT", "NEXT", "VIEW", "SYMMETRY", "SPECIFICATION", "PROPERTY",
    "PROPERTIES", "TYPE", "TYPE_CONSTRAINT", "CHECK_DEADLOCK",
})
CHECK_SECTIONS = {
    "INVARIANT": "invariant", "INVARIANTS": "invariant", "PROPERTY": "property", "PROPERTIES": "property",
    "CHECK_DEADLOCK": "deadlock",
}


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
        [java, "-version"], capture_output=True, text=True, timeout=15, check=False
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


def _config_tokens(text: str) -> Iterator[str]:
    """Keep top-level line comments and tokens, ignoring nested block comments."""
    offset = depth = 0
    while match := (BLOCK_COMMENT_RE if depth else CONFIG_TOKEN_RE).search(text, offset):
        token = match.group()
        offset = match.end()
        if token == "(*":
            depth += 1
        elif depth:
            depth -= 1
        else:
            yield token


def _config_checks(tokens: tuple[str, ...]) -> dict[str, list[str]]:
    checks = {kind: [] for kind in TLC_VIOLATION_EXITS}
    section = None
    for token in tokens:
        if token in CONFIG_KEYWORDS:
            section = CHECK_SECTIONS.get(token)
        elif section and not token.startswith(r"\*"):
            checks[section].append(token)
    return checks


def _expected_violation(config: bytes, control_checks: dict[str, list[str]]) -> tuple[str, str]:
    tokens = tuple(_config_tokens(config.decode("utf-8")))
    expectations = [match.groups() for token in tokens if (match := BUG_EXPECTATION_RE.fullmatch(token))]
    if len(expectations) != 1:
        raise CheckError("declare one expected violation with a \\* EXPECT_VIOLATION comment")
    kind, name = expectations[0]
    if kind == "deadlock":
        if name or "FALSE" in control_checks[kind]:
            raise CheckError("a deadlock expectation has no name and needs deadlock checking in the passing config")
        return kind, ""
    if not name or name not in control_checks[kind]:
        raise CheckError(f"expected {kind} {name or '(unnamed)'} must be checked by the passing config")
    if kind == "property" and _config_checks(tokens)[kind] != [name]:
        # TLC's general liveness violation message omits the name of the property.
        raise CheckError(f"the bug config must check only property {name}")
    return kind, name


def _reported_violation(lines: list[str], kind: str, name: str) -> bool:
    if kind == "invariant":
        return any(line in lines for line in (
            f"Error: Invariant {name} is violated.",
            f"Error: Invariant {name} is violated by the initial state:",
        ))
    if kind == "property":
        return any(line in lines for line in (
            "Error: Temporal properties were violated.",
            f"Error: Property {name} is violated by the initial state:",
            f"Error: Action property {name} is violated.",
        ))
    return "Error: Deadlock reached." in lines


def run_tlc(
    java: str, jar: Path, spec: Path, config: Path, *, config_bytes: bytes | None = None,
) -> subprocess.CompletedProcess[str]:
    with tempfile.TemporaryDirectory(prefix="tlc-run-", dir=cache_dir()) as directory:
        work = Path(directory)
        local_spec = work / spec.name
        local_config = work / config.name
        shutil.copyfile(spec, local_spec)
        local_config.write_bytes(config.read_bytes() if config_bytes is None else config_bytes)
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
                check=False,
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
        try:
            config_bytes = {config: config.read_bytes() for config, _ in configs}
            control = config_bytes[spec.with_suffix(".cfg")].decode("utf-8")
            control_checks = _config_checks(tuple(_config_tokens(control)))
        except (OSError, UnicodeError) as error:
            print(f"FAIL {spec.stem}: cannot read TLC configuration: {error}", file=sys.stderr)
            failed = True
            continue
        for config, expectation in configs:
            if expectation == "violation":
                try:
                    kind, name = _expected_violation(config_bytes[config], control_checks)
                except (CheckError, UnicodeError) as error:
                    print(f"FAIL {config.name}: {error}", file=sys.stderr)
                    failed = True
                    continue
            result = run_tlc(java, jar, spec, config, config_bytes=config_bytes[config])
            output = result.stdout or ""
            lines = output.splitlines()
            if expectation == "pass":
                ok = result.returncode == 0 and TLC_COMPLETED in lines and not VIOLATION_RE.search(output)
                detail = (
                    "TLC passed as expected"
                    if ok
                    else f"expected TLC to complete successfully (exit {result.returncode})"
                )
            else:
                ok = result.returncode == TLC_VIOLATION_EXITS[kind] and _reported_violation(lines, kind, name)
                target = f"{kind} {name}" if name else kind
                detail = (
                    f"TLC found the expected {target} violation"
                    if ok
                    else f"expected {target} violation (vacuity guard), TLC exit {result.returncode}"
                )
            status = "PASS" if ok else "FAIL"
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
