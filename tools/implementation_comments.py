import ast
import io
import re
import subprocess
import tokenize
from pathlib import Path


ADOPTION_PARENT = "8975a4ce5e46fcdc2ce0ae5205864d3c12269497"
SCOPES = ("apps/khitmee_ops/khitmee_ops", "backend-rust/crates")
HUNK = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")
DIRECTIVE = re.compile(
	r"^(?:!|(?:-\*- )?coding[=:]|SPDX-|Copyright\b|noqa\b|nosec\b|type:|ruff:|fmt:|"
	r"pragma: no cover\b|no-oracle-reason:|SAFETY:|rustfmt::)"
)
CLAIM = re.compile(r"\b100\s*%\s*(?:exact|parity|equivalent)|\d+(?:\.\d+)?\s*[x×]\s*(?:faster|speedup)|"
	r"(?:~|≈)\s*\d+(?:\.\d+)?\s*(?:ms|ns|µs|us)\b", re.I)
RUST_TOKEN = re.compile(r'''//|/\*|(?:br|cr|r)(?P<hash>\#{0,255})"|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\\n])' ''', re.S | re.X)


def rust_notes(source):
	pos = 0
	line = 1
	while match := RUST_TOKEN.search(source, pos):
		i, end = match.span()
		line += source.count("\n", pos, i)
		token = match.group()
		if match["hash"] is not None:
			stop = '"' + match["hash"]
			close = source.find(stop, end)
			end = len(source) if close < 0 else close + len(stop)
		elif token in ("//", "/*"):
			if token == "//":
				end = source.find("\n", end)
				if end < 0:
					end = len(source)
			else:
				depth = 1
				for boundary in re.finditer(r"/\*|\*/", source[end:]):
					depth += 1 if boundary.group() == "/*" else -1
					if not depth:
						end += boundary.end()
						break
				else:
					end = len(source)
			text = source[i:end]
			public_doc = text.startswith(("///", "//!", "/**", "/*!"))
			safety = text[2:].lstrip().startswith("SAFETY:")
			for offset, row in enumerate(text.splitlines()):
				yield line + offset, row.lstrip("/* !").strip(), public_doc or safety
		line += source.count("\n", i, end)
		pos = end


def python_notes(source):
	lines = source.splitlines()
	for token in tokenize.generate_tokens(io.StringIO(source).readline):
		if token.type == tokenize.COMMENT:
			yield token.start[0], token.string[1:].strip(), False
	for node in ast.walk(ast.parse(source)):
		if isinstance(node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)) and ast.get_docstring(node):
			doc = node.body[0]
			public = not getattr(node, "name", "").startswith("_")
			for i in range(doc.lineno, doc.end_lineno + 1):
				yield i, lines[i - 1], public


def violations(path, source, added):
	scan = python_notes if path.suffix == ".py" else rust_notes
	for line, note, permitted in scan(source):
		if line in added and note and not DIRECTIVE.match(note) and (not permitted or CLAIM.search(note)):
			yield line


def git(root, *args):
	return subprocess.check_output(["git", "-c", "safe.directory=" + root.as_posix(), *args], cwd=root)


def scan_changes(root, base):
	base = base or "HEAD"
	revisions = [base]
	if base != "HEAD" and subprocess.run(
		["git", "-c", "safe.directory=" + root.as_posix(), "merge-base", "--is-ancestor", ADOPTION_PARENT, "HEAD"],
		cwd=root, capture_output=True,
	).returncode == 0 and ADOPTION_PARENT != base:
		revisions.append(ADOPTION_PARENT)
	changed = git(root, "diff", "--name-only", "-z", "--diff-filter=ACMRT", base, "--", *SCOPES)
	new = git(root, "ls-files", "--others", "--exclude-standard", "-z", "--", *SCOPES)
	untracked = set(new.decode().split("\0"))
	for name in sorted(set(changed.decode().split("\0")) | untracked):
		path = root / name
		if path.suffix not in {".py", ".rs"} or "tests" in Path(name).parts or not path.is_file():
			continue
		source = path.read_text(encoding="utf-8-sig")
		if name in untracked:
			added = range(1, len(source.splitlines()) + 1)
		else:
			line_sets = []
			for revision in revisions:
				diff = git(root, "diff", "--no-ext-diff", "--no-textconv", "-U0", revision, "--", name)
				added_for_rev = set()
				for row in diff.decode().splitlines():
					if m := HUNK.match(row):
						first = int(m[1])
						added_for_rev.update(range(first, first + int(m[2] or 1)))
				line_sets.append(added_for_rev)
			added = set.intersection(*line_sets)
		for line in violations(path, source, added):
			yield name, line
