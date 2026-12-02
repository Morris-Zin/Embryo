"""Static safeguards for verification-kernel fail-closed behavior."""

import ast
import re

KERNEL_PREFIX = "tools/verify/kernel/"
PACKS_PREFIX = "tools/verify/packs/"
MONEY_TERM = re.compile(r"(?:money|amount|price|rate|balance|debit|credit|profit|valuation|cost)")
SCOPES = (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda)
# Deliberately defective canary worlds whose defect IS float money; each must be
# killed by a law (canary JSON), so the float use is the point, not a bug.
INTENTIONAL_CANARY_CLASSES = {
    ("tools/verify/packs/toyledger/world.py", "FloatRoundingLedger"),
    ("tools/verify/packs/erpnext/world_model.py", "FloatValuationWorld"),
    ("tools/verify/packs/erpnext/gap_defects.py", "FloatProfitRoundingWorld"),
}


def violation(path, line, message):
    return {"path": path, "line": line, "message": message}


def parse_python(path, raw):
    return ast.parse(raw.replace(b"\r\n", b"\n"), filename=path)


def kernel_python_files(file_map):
    for path, raw in sorted(file_map.items()):
        if path.startswith(KERNEL_PREFIX) and path.endswith(".py"):
            yield path, raw


def dotted_name(node):
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        prefix = dotted_name(node.value)
        return f"{prefix}.{node.attr}" if prefix else node.attr
    return ""


def walk_owned(body):
    """Yield statements in this scope without entering nested definitions."""
    for node in body:
        if isinstance(node, SCOPES):
            continue
        yield node
        yield from walk_owned(list(ast.iter_child_nodes(node)))


def is_pass_name(node):
    return dotted_name(node) in {"Outcome.PASS", "Verdict.PASS"}


def rule_verify_packs_no_float_money(file_map):
    issues = []
    for path, raw in sorted(file_map.items()):
        if not path.startswith(PACKS_PREFIX) or not path.endswith(".py"):
            continue
        tree = parse_python(path, raw)
        exempt_lines = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.ClassDef) and (path, node.name) in INTENTIONAL_CANARY_CLASSES:
                exempt_lines.update(range(node.lineno, node.end_lineno + 1))
        for node in ast.walk(tree):
            if getattr(node, "lineno", 0) in exempt_lines:
                continue
            if not isinstance(node, ast.Call) or dotted_name(node.func) != "float" or not node.args:
                continue
            argument = ast.dump(node.args[0], include_attributes=False).lower()
            if MONEY_TERM.search(argument):
                issues.append(violation(
                    path,
                    node.lineno,
                    "do not convert money-like values with float(); keep money exact (Decimal)",
                ))
    return issues


def rule_verify_kernel_no_pass_from_except(file_map):
    issues = []
    for path, raw in kernel_python_files(file_map):
        tree = parse_python(path, raw)
        for node in ast.walk(tree):
            if not isinstance(node, ast.ExceptHandler):
                continue
            for child in walk_owned(node.body):
                if isinstance(child, ast.Return) and is_pass_name(child.value):
                    issues.append(violation(
                        path,
                        child.lineno,
                        "kernel code must not return a PASS verdict/outcome from an except block",
                    ))
    return issues


def rule_verify_kernel_no_swallowed_exceptions(file_map):
    issues = []
    for path, raw in kernel_python_files(file_map):
        tree = parse_python(path, raw)
        for node in ast.walk(tree):
            if not isinstance(node, ast.ExceptHandler):
                continue
            if node.type is None:
                issues.append(violation(path, node.lineno, "bare except is forbidden in kernel code"))
                continue
            if dotted_name(node.type) in {"Exception", "builtins.Exception"} and all(
                isinstance(statement, ast.Pass) for statement in node.body
            ):
                issues.append(violation(
                    path,
                    node.lineno,
                    "except Exception: pass swallows kernel defects; fail closed instead",
                ))
    return issues


def result_serializer_keys(function):
    keys = set()
    for node in ast.walk(function):
        if not isinstance(node, ast.Dict):
            continue
        for key in node.keys:
            if isinstance(key, ast.Constant) and isinstance(key.value, str):
                keys.add(key.value)
    return keys


def rule_verify_verdict_json_preserves_result_fields(file_map):
    issues = []
    required = {"duration_s", "detail"}
    for path, raw in kernel_python_files(file_map):
        tree = parse_python(path, raw)
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name in {
                "_result_to_json",
                "result_to_json",
            }:
                missing = required - result_serializer_keys(node)
                if missing:
                    issues.append(violation(
                        path,
                        node.lineno,
                        "verdict result JSON must round-trip semantic LawResult fields: " + ", ".join(sorted(missing)),
                    ))
    return issues


def compares_cached_law_to_spec(tree):
    def is_attr(node, attr, base):
        return (
            isinstance(node, ast.Attribute)
            and node.attr == attr
            and isinstance(node.value, ast.Name)
            and node.value.id == base
        )

    for node in ast.walk(tree):
        if not isinstance(node, ast.Compare) or len(node.ops) != 1:
            continue
        right = node.comparators[0]
        if isinstance(node.ops[0], ast.In) and isinstance(right, (ast.Tuple, ast.List)):
            sides = [node.left, *right.elts]
        elif isinstance(node.ops[0], ast.Eq):
            sides = [node.left, right]
        else:
            continue
        if any(is_attr(side, "law_id", "cached") or is_attr(side, "law_id", "stored") for side in sides) and any(
            is_attr(side, "id", "spec") or is_attr(side, "qualified_id", "spec") for side in sides
        ):
            return True
    return False


def rule_verify_reuse_cached_law_matches(file_map):
    issues = []
    for path, raw in kernel_python_files(file_map):
        tree = parse_python(path, raw)
        for node in ast.walk(tree):
            if (
                isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
                and node.name == "reuse_or_run"
                and not compares_cached_law_to_spec(node)
            ):
                issues.append(violation(
                    path,
                    node.lineno,
                    "reuse_or_run must compare a cached result's law_id with spec.id before reusing it",
                ))
    return issues


def rule_verify_datetime_fold(file_map):
    path = "tools/verify/kernel/codec.py"
    tree = parse_python(path, file_map.get(path, b""))
    issues = []
    for branch in ast.walk(tree):
        if not isinstance(branch, ast.If) or not isinstance(branch.test, ast.Call):
            continue
        test = branch.test
        if dotted_name(test.func) != "isinstance" or len(test.args) != 2 or dotted_name(test.args[1]) != "datetime":
            continue
        body = list(walk_owned(branch.body))
        if any(dotted_name(node).endswith(".isoformat") for node in body) and not any(
            isinstance(node, ast.Attribute) and node.attr == "fold" for node in body
        ):
            issues.append(violation(path, branch.lineno, "datetime fixture encoding must preserve fold"))
    return issues


def rule_verify_worker_death(file_map):
    path = "tools/verify/launcher.py"
    tree = parse_python(path, file_map.get(path, b""))
    for fn in ast.walk(tree):
        if not isinstance(fn, ast.FunctionDef) or fn.name != "_fill_worker_death":
            continue
        body = list(walk_owned(fn.body))
        copied = any(
            isinstance(node, ast.Call) and dotted_name(node.func) == "list"
            and len(node.args) == 1 and dotted_name(node.args[0]) == "results" for node in body
        )
        if copied and not any(isinstance(node, ast.Attribute) and node.attr == "outcome" for node in body):
            return [violation(path, fn.lineno, "classify existing rows before accepting results from an abnormal worker")]
    return []


RULES = [
    ("verify-datetime-fold", rule_verify_datetime_fold),
    ("verify-worker-death-results", rule_verify_worker_death),
    ("verify-packs-no-float-money", rule_verify_packs_no_float_money),
    ("verify-kernel-no-pass-from-except", rule_verify_kernel_no_pass_from_except),
    ("verify-kernel-no-swallowed-exceptions", rule_verify_kernel_no_swallowed_exceptions),
    ("verify-verdict-json-preserves-result-fields", rule_verify_verdict_json_preserves_result_fields),
    ("verify-reuse-cached-law-matches", rule_verify_reuse_cached_law_matches),
]
