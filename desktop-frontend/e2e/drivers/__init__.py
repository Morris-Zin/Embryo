"""Live desktop and browser adapters for the shared scenario vocabulary."""

import time


class ActionError(RuntimeError):
    """A requested interaction could not be completed through the UI."""


class SetupError(ActionError):
    """The target could not start the requested journey."""


def until(probe, predicate=bool, timeout=7):
    deadline = time.monotonic() + timeout
    while True:
        actual = probe()
        if predicate(actual) or time.monotonic() >= deadline:
            return actual
        time.sleep(0.12)
