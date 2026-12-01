"""Toy ledger laws, one module per law.

Each module in this package defines ``register(registry)``. Modules are discovered
in sorted order, so adding a law is a new file under ``laws/``, which the judge
inventory treats as additive (no ``allow-rule-edit`` label needed).
"""

from __future__ import annotations

import importlib
import pkgutil
from typing import Any

from verify.kernel.model import KernelError


def register(registry: Any) -> None:
	names = sorted(info.name for info in pkgutil.iter_modules(__path__) if not info.name.startswith("_"))
	if not names:
		raise KernelError(f"no law modules found in {__name__}")
	for name in names:
		module = importlib.import_module(f"{__name__}.{name}")
		register_law = getattr(module, "register", None)
		if not callable(register_law):
			raise KernelError(f"law module {module.__name__} has no register(registry)")
		register_law(registry)
