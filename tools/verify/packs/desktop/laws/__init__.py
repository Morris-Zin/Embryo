"""Desktop laws, discovered in sorted order from modules with a register hook."""

from __future__ import annotations

import importlib
import pkgutil

from verify.kernel.model import KernelError
from verify.kernel.registry import Registry


def register(registry: Registry) -> None:
	names = sorted(info.name for info in pkgutil.iter_modules(__path__) if not info.name.startswith("_"))
	for name in names:
		module = importlib.import_module(f"{__name__}.{name}")
		register_law = getattr(module, "register", None)
		if not callable(register_law):
			raise KernelError(f"law module {module.__name__} has no register(registry)")
		register_law(registry)
