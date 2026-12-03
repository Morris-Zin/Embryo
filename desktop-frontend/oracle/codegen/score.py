"""Render and tune generated Slint components against live Edge element crops."""

from __future__ import annotations

import argparse
import contextlib
import io
import json
import math
import subprocess
import sys
from pathlib import Path
from statistics import mean

from generate import ADJUSTMENTS, ADJUSTMENT_STEPS, BUTTONS, CHROME, FIELDS, MULTILINE, palette
from spec import FRONTEND, HERE, STATES, THEMES, normalize_sample, read_json, write_json
from structure_codegen import structural_kinds

THRESHOLD = 0.98
BLUR = 1.5


def composite_surface(colors: list[str], fallback: str) -> list[int]:
    base = [int(fallback[index:index + 2], 16) for index in (1, 3, 5)]
    for paint in reversed(colors):
        alpha = int(paint[7:9], 16) / 255 if len(paint) == 9 else 1
        base = [round(int(paint[index:index + 2], 16) * alpha + previous * (1 - alpha))
                for index, previous in zip((1, 3, 5), base, strict=True)]
    return base


def score_key(result: dict) -> tuple:
    return (result["meanSsim"], -result["meanAbsoluteChannelDelta"])


def coordinate_search(render_and_score, initial: dict, max_passes: int, keys=None) -> tuple[dict, dict]:
    """Search bounded coordinate deltas, retaining the best render at every coordinate."""
    best = initial.copy()
    best_result = render_and_score(best)
    coordinates = tuple(keys or ADJUSTMENTS)
    for _ in range(max_passes):
        start = best.copy()
        for name in coordinates:
            bound = ADJUSTMENTS[name]
            step = ADJUSTMENT_STEPS.get(name, 1)
            for direction in (-1, 1):
                value = round(best[name] + direction * step, 4)
                if abs(value) > bound + 1e-9:
                    continue
                candidate = {**best, name: value}
                result = render_and_score(candidate)
                if score_key(result) > score_key(best_result):
                    best, best_result = candidate, result
        if start == best:
            break
    return best, best_result


def multi_start_coordinate_search(render_and_score, initial: dict, max_passes: int,
                                  starts=(), keys=None) -> tuple[dict, dict]:
    seeds = [initial]
    for offsets in starts:
        seed = initial.copy()
        for name, value in offsets.items():
            seed[name] = max(-ADJUSTMENTS[name], min(ADJUSTMENTS[name], seed[name] + value))
        if seed not in seeds:
            seeds.append(seed)
    best_seed = max(seeds, key=lambda seed: score_key(render_and_score(seed)))
    return coordinate_search(render_and_score, best_seed, max_passes, keys)


def compare(reference: Path, native: Path, report: Path) -> dict:
    # The repository's fast comparator owns SSIM, diff bounds and regional
    # error. Reuse its CLI in-process to avoid importing SciPy per candidate.
    sys.path.insert(0, str(FRONTEND / "tools" / "oracle"))
    try:
        import ssim_compare
    finally:
        sys.path.pop(0)
    old = sys.argv
    try:
        sys.argv = ["ssim_compare", str(reference), str(native), "--report", str(report), "--blur-sigma", str(BLUR)]
        with contextlib.redirect_stdout(io.StringIO()):
            if ssim_compare.main():
                raise RuntimeError("repository comparator failed for " + reference.name)
    finally:
        sys.argv = old
    result = read_json(report)
    if not result.get("dimensionsMatch") or not math.isfinite(result["meanSsim"]):
        raise RuntimeError("invalid comparison result for " + reference.name)
    return result


def quick_comparator(reference: Path):
    # Use the same luma, blur and SSIM window as ssim_compare.py. Cache the
    # reference moments during the search and emit full region diffs once.
    import numpy as np
    from PIL import Image
    from scipy.ndimage import gaussian_filter, uniform_filter

    def images(file):
        with Image.open(file) as image:
            return (
                gaussian_filter(np.asarray(image.convert("L"), dtype=np.float64), BLUR),
                gaussian_filter(np.asarray(image.convert("RGB"), dtype=np.float32), (BLUR, BLUR, 0)),
            )

    def moments(gray):
        mean = uniform_filter(gray, 7)
        return mean, uniform_filter(gray * gray, 7) - mean * mean

    left, left_rgb = images(reference)
    mean_left, var_left = moments(left)
    c1, c2 = (0.01 * 255) ** 2, (0.03 * 255) ** 2

    def compare_candidate(file):
        right, right_rgb = images(file)
        mean_right, var_right = moments(right)
        covariance = uniform_filter(left * right, 7) - mean_left * mean_right
        ssim = ((2 * mean_left * mean_right + c1) * (2 * covariance + c2)) / (
            (mean_left * mean_left + mean_right * mean_right + c1) * (var_left + var_right + c2)
        )
        return {"meanSsim": float(ssim.mean()), "meanAbsoluteChannelDelta": float(np.abs(left_rgb - right_rgb).mean())}

    return compare_candidate


def render(process: subprocess.Popen, request: dict) -> None:
    process.stdin.write(json.dumps(request) + "\n")
    process.stdin.flush()
    if process.stdout.readline() != "rendered\n":
        raise RuntimeError("Slint preview failed while rendering " + request["kind"])


def application_notes(name: str) -> str:
    if name == "check":
        return "Boolean checked state."
    if name in ("section-break", "column-break", "html", "read-only", "table-grid"):
        return "Structural or display-only sample."
    if name in FIELDS:
        return "Checked state is inapplicable."
    return "Required and checked states are inapplicable."


def applicable(name: str) -> set[str]:
    if name == "check":
        return set(STATES)
    if name in ("section-break", "column-break", "html", "table-grid"):
        return {"default"}
    if name == "read-only":
        return {"default", "disabled"}
    if name == "tab-break":
        return {"default", "hover", "focus"}
    if name.endswith("-button"):
        return {"default", "hover", "focus", "disabled"}
    if name in FIELDS:
        return set(STATES) - {"checked"}
    if name in ("sidebar-item", "breadcrumb"):
        return {"default", "hover", "focus"}
    return {"default", "hover"}


def report_markdown(results: dict, executable: Path, passes: int) -> str:
    lines = [
        "# Desk component SSIM", "",
        "Microsoft Edge at 1366 × 768 and scale 1 compared with Slint 1.19.1 headless snapshots.",
        (f"The fixed diagnostic threshold is **{THRESHOLD:.2f}** in both themes. "
         f"The repository comparator uses a 7 × 7 luminance window and blur sigma {BLUR:g}."),
        (f"Multi-start coordinate search used up to {passes} passes with bounded changes to text padding and "
         "position, font size, line height, letter spacing, label spacing, borders, corner radii and icon "
         "geometry. Crops already above 0.985 or below 0.88 are not searched. SSIM ranks "
         "candidates first, followed by mean channel delta. Each local side-by-side "
         "image shows Edge on the left and Slint on the right."),
        "",
        (f"Compiled all registered components using the Slint 1.19.1 compiler through `slint-build` "
         f"in the scratch `{executable.stem}` crate."),
        "",
        ("Cells show tuned SSIM and outcome. **Missing** means capture produced no matching reference crop. "
         "**n/a** means the state is outside the component's interaction surface. "
         "**†** marks a state where the structural preview outscored the flat component. "
         "Composite chrome is scored with its preview content and may require the adopting screen's native children."),
    ]
    for theme in THEMES:
        rows = results[theme]
        measured = [item for entries in rows.values() for item in entries.values()]
        passed = sum(item["ssim"] >= THRESHOLD for item in measured)
        improved = sum(item["ssim"] > item["baseline"] + 0.000001 for item in measured)
        available = sum(bool(entries) for entries in rows.values())
        flat_passed = sum(item["flatSsim"] >= THRESHOLD for item in measured)
        flat_mean = mean(item["flatSsim"] for item in measured) if measured else 0
        structural_wins = sum(item["renderer"] == "structural" for item in measured)
        averages = (f" Mean SSIM rose from {mean(item['baseline'] for item in measured):.4f} "
                    f"to {mean(item['ssim'] for item in measured):.4f}." if measured else "")
        lines += [
            "", f"## {theme.capitalize()}", "",
            (f"{available}/{len(FIELDS) + len(CHROME)} components captured. "
             f"{passed}/{len(measured)} scored states passed. {improved} improved after tuning." + averages), "",
            (f"The flat renderer passed {flat_passed}/{len(measured)} states with mean SSIM {flat_mean:.4f}. "
             f"The structural renderer improved {structural_wins} states."), "",
            "| Component | " + " | ".join(STATES) + " | State notes |",
            "|---|" + "---:|" * len(STATES) + "---|",
        ]
        for name in (*FIELDS, *CHROME):
            cells = []
            for state in STATES:
                item = rows[name].get(state)
                if item:
                    status = "pass" if item["ssim"] >= THRESHOLD else "fail"
                    marker = " †" if item["renderer"] == "structural" else ""
                    cells.append(f'{item["ssim"]:.4f} {status}{marker}')
                else:
                    cells.append("missing" if state in applicable(name) else "n/a")
            lines.append("| " + " | ".join([name, *cells, application_notes(name)]) + " |")
    return "\n".join([*lines, ""])


def pair_preview(reference: Path, native: Path, output: Path) -> None:
    from PIL import Image

    with Image.open(reference) as left, Image.open(native) as right:
        gap = 8
        result = Image.new("RGBA", (left.width + gap + right.width, left.height), "#808080")
        result.paste(left, (0, 0))
        result.paste(right, (left.width + gap, 0))
        result.save(output / "side-by-side.png")


SEARCH_STARTS = (
    {"top": -1, "font-size": -0.5},
    {"font-size": 0.5, "line-height": 0.05, "label-size": 0.5},
)


def search_keys(name: str, sample: dict) -> tuple[str, ...]:
    keys = ["left", "top", "font-size", "letter-spacing", "line-height", "radius", "stroke-width"]
    box = sample.get("input") or sample.get("box") or {"rect": [0, 0, 0, 0]}
    if name in MULTILINE or name in BUTTONS or box["rect"][3] <= 32:
        keys += ["right", "bottom"]
    if name in FIELDS:
        keys += ["input-x", "input-y", "label-x", "label-y", "label-size", "label-gap"]
    if sample.get("icons"):
        keys += ["icon-size", "icon-x", "icon-y"]
    return tuple(dict.fromkeys(keys))


def score_case(process, request, reference, output, passes, sample, prior=None):
    compare_candidate = quick_comparator(reference)
    cache = {}

    def measure(values):
        adjustment = tuple(values[key] for key in ADJUSTMENTS)
        if adjustment not in cache:
            native = output / "candidate.png"
            render(process, {**request, "adjustment": adjustment, "out": str(native)})
            cache[adjustment] = compare_candidate(native)
        return cache[adjustment]

    zero = dict.fromkeys(ADJUSTMENTS, 0)
    initial = {**zero, **(prior or {})}
    zero_result = measure(zero)
    baseline = zero_result["meanSsim"]
    if not passes or baseline >= 0.985 or baseline < 0.88:
        best, optimum = initial, measure(initial)
    else:
        best, optimum = multi_start_coordinate_search(
            measure, initial, passes, SEARCH_STARTS, search_keys(request["kind"], sample))
    if score_key(zero_result) > score_key(optimum):
        best, optimum = zero, zero_result
    native = output / "best.png"
    render(process, {**request, "adjustment": [best[key] for key in ADJUSTMENTS], "out": str(native)})
    result = compare(reference, native, output / "best.json")
    if not math.isclose(result["meanSsim"], optimum["meanSsim"], abs_tol=1e-9):
        raise RuntimeError("search and repository comparator disagree for " + reference.name)
    pair_preview(reference, native, output)
    return {
        "baseline": baseline, "ssim": result["meanSsim"],
        "referenceSha256": result["referenceSha256"], "nativeSha256": result["nativeSha256"],
    }, best if best != zero else None


def structured_input_text(node: dict | None) -> str | None:
    if node is None:
        return None
    if node.get("tag") in ("input", "textarea", "select"):
        return node.get("text") or ""
    for child in node.get("children", []):
        value = structured_input_text(child)
        if value is not None:
            return value
    return None


def preview_value(name: str, preview: dict, sample: dict) -> str:
    if name == "check":
        return preview["label"] or preview["text"]
    if sample.get("structure") and sample.get("input") is not None:
        value = structured_input_text(sample["structure"])
        if value is not None:
            return value
    text = preview["text"]
    label = preview["label"]
    if sample.get("input") is None and label:
        lines = [line.strip() for line in text.splitlines() if line.strip()]
        if len(lines) > 1 and lines[0] == label.strip():
            return lines[1]
    return text


def run(executable: Path, evidence: Path, specs: Path, report: Path, passes: int, only: set[str] | None = None) -> None:
    from PIL import Image

    results = {}
    tuning = {renderer: {theme: {} for theme in THEMES} for renderer in ("flat", "structural")}
    structural = set(structural_kinds(FIELDS, CHROME))
    tuning_path = specs.parent / "tuning.json"
    prior_tuning = read_json(tuning_path) if tuning_path.exists() else {}
    with subprocess.Popen([str(executable)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True, encoding="utf-8") as process:
        try:
            for theme in THEMES:
                spec = read_json(specs / f"{theme}.json")
                tokens = palette(spec)
                observed = read_json(evidence / f"{theme}-samples.json")
                scores = results[theme] = {}
                for name, states in spec["components"].items():
                    if only and name not in only:
                        scores[name] = {}
                        continue
                    scores[name] = {}
                    for state, sample in states.items():
                        raw = observed[name][state]
                        if normalize_sample(raw) != sample:
                            raise ValueError(f"evidence does not match spec for {theme}/{name}/{state}")
                        reference = evidence / raw["screenshot"]
                        output = evidence / "native" / reference.stem
                        output.mkdir(parents=True, exist_ok=True)
                        with Image.open(reference) as image:
                            width, height = image.size
                        preview = raw["preview"]
                        request = {
                            "kind": name, "state": state, "dark": theme == "dark",
                            "width": width, "height": height,
                            "surface": composite_surface(sample["surfaces"], tokens["background"]),
                            "text": preview_value(name, preview, {**sample, "structure": None}),
                            "label": preview["label"], "placeholder": preview["placeholder"],
                            "checked": preview["checked"],
                            "read_only": state == "disabled" or preview.get("readOnly", sample["input"] is None),
                        }
                        key = name + "/" + state
                        flat, best = score_case(process, request, reference, output, passes, sample,
                                                prior_tuning.get(theme, {}).get(key))
                        if best:
                            tuning["flat"][theme][key] = best
                        result = {**flat, "flatSsim": flat["ssim"], "renderer": "flat"}
                        if name in structural and sample.get("structure"):
                            structure_output = output / "structural"
                            structure_output.mkdir(exist_ok=True)
                            structured, best = score_case(process, {
                                **request, "structural": True, "text": preview_value(name, preview, sample),
                            }, reference, structure_output, passes, sample)
                            if best:
                                tuning["structural"][theme][key] = best
                            if structured["ssim"] > flat["ssim"]:
                                result.update(structured, baseline=flat["baseline"], renderer="structural")
                            result["structuralSsim"] = structured["ssim"]
                        scores[name][state] = result
                print(f"Scored {theme}: {sum(map(len, scores.values()))} crops", flush=True)
        finally:
            process.stdin.close()
            if process.wait() != 0:
                raise RuntimeError("headless Slint preview exited unsuccessfully")
    for renderer, adjustments in tuning.items():
        write_json(evidence / f"tuning-{renderer}.json", adjustments)
    report.write_text(report_markdown(results, executable, passes), encoding="utf-8", newline="\n")
    write_json(evidence / "scores.json", results)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--preview", type=Path, required=True)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--specs", type=Path, default=HERE / "specs")
    parser.add_argument("--report", type=Path, default=HERE / "report.md")
    parser.add_argument("--passes", type=int, choices=range(4), default=2)
    parser.add_argument("--only")
    args = parser.parse_args()
    run(args.preview.resolve(), args.evidence.resolve(), args.specs, args.report, args.passes,
        set(args.only.split(",")) if args.only else None)
