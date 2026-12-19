import argparse
import ast
import json
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
MATRIX = HERE / "coverage_matrix.json"
REQUIRED = {
    "id",
    "area",
    "workflow",
    "actors",
    "surfaces",
    "documents",
    "validation_rules",
    "permission_boundaries",
    "business_checks",
    "runners",
    "browser_journey",
    "stateful",
    "concurrency",
    "support",
    "verification",
    "notes",
    "residual_risks",
}


def load(path=MATRIX):
    return json.loads(Path(path).read_text())


def endpoint_functions():
    base = ROOT / "apps/khitmee_ops/khitmee_ops"
    found = set()
    for path in base.rglob("*.py"):
        try:
            tree = ast.parse(path.read_text())
        except (SyntaxError, UnicodeDecodeError):
            continue
        module = "khitmee_ops." + ".".join(path.relative_to(base).with_suffix("").parts)
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                found.add(f"{module}.{node.name}")
    return found


def runner_paths(value):
    for token in value.split():
        if token.endswith(".py"):
            yield token


def validate(matrix):
    errors = []
    if matrix.get("schema_version") != 1:
        errors.append("schema_version must be 1")
    vocabulary = matrix.get("status_vocabulary", {})
    support_values = set(vocabulary.get("support", ()))
    verification_values = set(vocabulary.get("verification", ()))
    rows = matrix.get("workflows")
    if not isinstance(rows, list) or not rows:
        return ["workflows must be a non-empty list"]
    ids = Counter(row.get("id") for row in rows if isinstance(row, dict))
    for row_id, count in ids.items():
        if count != 1:
            errors.append(f"duplicate workflow id {row_id}")
    endpoints = endpoint_functions()
    for index, row in enumerate(rows):
        label = row.get("id", f"row {index}")
        missing = REQUIRED - row.keys()
        if missing:
            errors.append(f"{label}: missing fields {sorted(missing)}")
            continue
        if row["support"] not in support_values:
            errors.append(f"{label}: unknown support status {row['support']}")
        if row["verification"] not in verification_values:
            errors.append(f"{label}: unknown verification status {row['verification']}")
        if row["support"] == "unsupported" and row["verification"] != "not_applicable":
            errors.append(f"{label}: unsupported workflow must be not_applicable")
        if row["support"] == "supported" and row["verification"] == "not_applicable":
            errors.append(f"{label}: supported workflow cannot be not_applicable")
        if row["support"] == "supported" and not row["actors"]:
            errors.append(f"{label}: supported workflow needs at least one actor")
        if row["support"] == "supported" and not row["surfaces"].get("oracle"):
            errors.append(f"{label}: supported workflow needs an oracle surface")
        if row["verification"] in {"covered", "partial"} and not (
            row["runners"] or row["browser_journey"] or row["stateful"]
        ):
            errors.append(f"{label}: claimed coverage without an executable reference")
        for runner in row["runners"]:
            for token in runner_paths(runner):
                candidates = (HERE / token, ROOT / token)
                if not any(path.exists() for path in candidates):
                    errors.append(f"{label}: missing runner {token}")
        for surface in str(row["surfaces"].get("candidate") or "").split(" / "):
            if surface.startswith("khitmee_ops.") and surface not in endpoints:
                errors.append(f"{label}: unknown candidate endpoint {surface}")
    supported = [row for row in rows if row.get("support") == "supported"]
    if not any(row["verification"] == "missing" for row in supported):
        errors.append("matrix must retain explicit missing supported workflows")
    if not any(row["support"] == "unsupported" for row in rows):
        errors.append("matrix must explicitly identify unsupported workflows")
    return errors


def summarize(matrix):
    rows = matrix["workflows"]
    by_status = Counter((row["support"], row["verification"]) for row in rows)
    by_area = {
        area: dict(Counter(row["verification"] for row in rows if row["area"] == area))
        for area in sorted({row["area"] for row in rows})
    }
    gaps = [
        {
            "id": row["id"],
            "area": row["area"],
            "workflow": row["workflow"],
            "verification": row["verification"],
            "residual_risks": row["residual_risks"],
            "notes": row["notes"],
        }
        for row in rows
        if row["support"] == "supported" and row["verification"] in {"missing", "partial"}
    ]
    return {
        "workflow_count": len(rows),
        "supported_count": sum(row["support"] == "supported" for row in rows),
        "unsupported_count": sum(row["support"] == "unsupported" for row in rows),
        "status_counts": {f"{a}/{b}": n for (a, b), n in sorted(by_status.items())},
        "areas": by_area,
        "open_gap_count": len(gaps),
        "gaps": gaps,
    }


def markdown(matrix, summary):
    lines = [
        "# Embryo differential behavioral coverage matrix",
        "",
        f"Oracle: {matrix['scope']['oracle']}",
        f"Candidate: {matrix['scope']['candidate']}",
        "",
        "| Area | Workflow | Support | Verification | Executable coverage | Residual risk |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for row in matrix["workflows"]:
        coverage = ", ".join(row["runners"])
        if row["browser_journey"]:
            coverage += ("; " if coverage else "") + "browser"
        if row["stateful"]:
            coverage += ("; " if coverage else "") + "stateful"
        if row["concurrency"]:
            coverage += ("; " if coverage else "") + "concurrency"
        risk = "; ".join(row["residual_risks"]) or row["notes"]
        lines.append(
            "| {area} | {workflow} | {support} | {verification} | {coverage} | {risk} |".format(
                area=row["area"],
                workflow=(row["id"] + " — " + row["workflow"]).replace("|", "\\|"),
                support=row["support"],
                verification=row["verification"],
                coverage=(coverage or "none").replace("|", "\\|"),
                risk=(risk or "").replace("|", "\\|"),
            )
        )
    lines.extend(
        [
            "",
            "## Open supported gaps",
            "",
            "| Workflow | Status | Notes |",
            "| --- | --- | --- |",
        ]
    )
    for gap in summary["gaps"]:
        notes = gap["notes"].replace("|", "\\|")
        lines.append(f"| {gap['id']} | {gap['verification']} | {notes} |")
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--matrix", default=str(MATRIX))
    parser.add_argument("--json-out")
    parser.add_argument("--markdown-out")
    args = parser.parse_args(argv)
    matrix = load(args.matrix)
    errors = validate(matrix)
    if errors:
        for error in errors:
            print(error)
        return 1
    summary = summarize(matrix)
    result = {"matrix": matrix, "summary": summary}
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(result, indent=2) + "\n")
    if args.markdown_out:
        Path(args.markdown_out).write_text(markdown(matrix, summary))
    print(
        "coverage: {supported}/{total} supported workflows, {gaps} open gaps".format(
            supported=summary["supported_count"],
            total=summary["workflow_count"],
            gaps=summary["open_gap_count"],
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
