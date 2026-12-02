"""A finite, independent interval reference for a non-Python program."""

import subprocess
from itertools import combinations, product

from hypothesis import strategies as st
from verify.kernel.model import LawKind

_INTERVALS = tuple(combinations(range(-2, 3), 2))


class ShellIntervals:
    def reset(self):
        pass

    def snapshot(self):
        return ()

    def overlaps(self, left, right):
        result = subprocess.run(
            ["sh", "src/overlap.sh", *map(str, (*left, *right))],
            check=True, capture_output=True, text=True, timeout=2,
        ).stdout.strip()
        if result not in {"overlap", "separate"}:
            raise ValueError(f"unexpected interval tool output: {result!r}")
        return result == "overlap"


class ClosedBoundary(ShellIntervals):
    def overlaps(self, left, right):
        return left[0] < right[1] and right[0] <= left[1]


def register(registry):
    registry.register_world("overlap.shell", ShellIntervals)
    registry.register_world("overlap.closed_boundary", ClosedBoundary)

    @registry.law(
        "overlap.half_open", LawKind.INVARIANT, world="overlap.shell",
        required_classes={"overlap", "separate", "touching"},
        description="Half-open intervals overlap exactly when they share an integer point.",
    )
    def check_agrees_with_points(ctx):
        ctx.draw(st.none())
        for left, right in product(_INTERVALS, repeat=2):
            expected = bool(set(range(*left)) & set(range(*right)))
            ctx.check_equal(ctx.world.overlaps(left, right), expected, f"intervals {left} and {right}")
            ctx.cover("overlap" if expected else "separate")
            if left[1] == right[0] or right[1] == left[0]:
                ctx.cover("touching")
