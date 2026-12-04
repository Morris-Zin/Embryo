"""Provision the fast-check test environment inside the selected WSL distro."""

import fcntl
import hashlib
import json
import os
import subprocess
import sys
import tomllib
import venv
from pathlib import Path


def prepare_environment(manifest, *, provision=True):
	dev = tomllib.loads(manifest.read_text(encoding="utf-8"))["dependency-groups"]["dev"]
	uv_pin, = (requirement for requirement in dev if requirement.startswith("uv=="))
	key = hashlib.sha256(json.dumps([sys.version, dev]).encode()).hexdigest()[:20]
	cache = Path.home() / ".cache" / "khitmee-fast-check"
	environment = cache / key
	python = environment / "bin" / "python"
	if not provision:
		# The offline gate only reuses a completed environment; it never reaches a package index.
		return python if (environment / ".ready").is_file() and python.is_file() else None
	cache.mkdir(parents=True, exist_ok=True)

	# Publish readiness only after installation succeeds. A second invocation can
	# reuse the completed environment or retry an interrupted installation.
	with (cache / f"{key}.lock").open("a") as lock:
		fcntl.flock(lock, fcntl.LOCK_EX)
		ready = environment / ".ready"
		if not (ready.is_file() and python.is_file()):
			ready.unlink(missing_ok=True)
			venv.EnvBuilder(with_pip=True).create(environment)
			commands = (
				[python, "-m", "pip", "--isolated", "--disable-pip-version-check", "--no-cache-dir",
				 "install", uv_pin],
				[python, "-m", "uv", "--no-config", "--no-cache", "pip", "install", "--python", python,
				 "--group", f"{manifest}:dev"],
			)
			for command in commands:
				subprocess.run(command, stdout=sys.stderr, check=True)
			ready.touch()
	return python


if __name__ == "__main__":
	check_only = "--check-only" in sys.argv[2:]
	python = prepare_environment(Path(sys.argv[1]).resolve(), provision=not check_only)
	print(json.dumps(None if python is None else [str(python), len(os.sched_getaffinity(0))]))
