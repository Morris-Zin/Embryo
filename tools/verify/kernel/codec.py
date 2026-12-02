"""Deterministic typed JSON codec for recorded law draws.

The codec keeps ordinary JSON values in their natural representation and uses
objects tagged with ``__t`` for values JSON cannot represent faithfully. A
dictionary with a ``__t`` key or a non-canonical key order uses tagged
entries to preserve its contents and iteration order through canonical JSON.
"""

from __future__ import annotations

import dataclasses
import json
import math
from datetime import date, datetime, timezone
from decimal import Decimal, InvalidOperation
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError
from typing import Any, TypeVar

from verify.kernel.model import KernelError

_TAG = "__t"
_DATACLASSES: dict[str, type[Any]] = {}
T = TypeVar("T")


def _qualified_name(cls: type[Any]) -> str:
	return f"{cls.__module__}.{cls.__qualname__}"


def register_dataclass(cls: type[T]) -> type[T]:
	"""Register a frozen dataclass for fixture encoding and return it.

	The return value makes the function usable as a class decorator. Rebinding an
	already registered qualified name to a different class is rejected because it
	would make old fixtures ambiguous.
	"""

	if not isinstance(cls, type) or not dataclasses.is_dataclass(cls):
		raise KernelError("register_dataclass expects a dataclass type")
	params = getattr(cls, "__dataclass_params__", None)
	if params is None or not params.frozen:
		raise KernelError(f"dataclass {_qualified_name(cls)} must be frozen")
	name = _qualified_name(cls)
	existing = _DATACLASSES.get(name)
	if existing is not None and existing is not cls:
		raise KernelError(f"dataclass name already registered: {name}")
	_DATACLASSES[name] = cls
	return cls


def _canonical_json(value: Any) -> str:
	try:
		return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)
	except (TypeError, ValueError) as exc:
		raise KernelError(f"encoded fixture value is not canonical JSON: {exc}") from exc


def _encode_dict(value: dict[Any, Any]) -> Any:
	keys = list(value)
	for key in keys:
		if not isinstance(key, str):
			raise KernelError(f"fixture dictionary keys must be strings, got {type(key).__name__}")
	if _TAG in value or keys != sorted(keys):
		return {_TAG: "dict", "entries": [[key, encode(value[key])] for key in keys]}
	return {key: encode(value[key]) for key in keys}


def _encode_datetime(value: datetime) -> dict[str, Any]:
	# isoformat() drops `fold`, so fold=1 (the repeated wall-clock hour) would
	# alias fold=0: encode it explicitly; fold=0 keeps the original shape.
	# isoformat() also reduces a named zone to its current offset, which replays
	# differently across DST: keep the IANA key for ZoneInfo and reject any other
	# tzinfo that a fixed offset cannot reproduce.
	tzinfo = value.tzinfo
	if isinstance(tzinfo, ZoneInfo):
		encoded = {_TAG: "datetime", "value": value.replace(tzinfo=None).isoformat(), "tz": tzinfo.key}
	elif tzinfo is None or isinstance(tzinfo, timezone):
		encoded = {_TAG: "datetime", "value": value.isoformat()}
	else:
		raise KernelError(f"unsupported datetime tzinfo for fixtures: {_qualified_name(type(tzinfo))}")
	if value.fold:
		encoded["fold"] = 1
	return encoded


def _encode_dataclass(value: Any) -> dict[str, Any]:
	cls = type(value)
	name = _qualified_name(cls)
	registered = _DATACLASSES.get(name)
	if registered is not cls:
		raise KernelError(f"unregistered frozen dataclass: {name}")
	fields = sorted(dataclasses.fields(cls), key=lambda field: field.name)
	return {
		_TAG: "dataclass",
		"type": name,
		"fields": {field.name: encode(getattr(value, field.name)) for field in fields},
	}


def encode(value: Any) -> Any:
	"""Encode a supported value as deterministic typed JSON.

	Supported values are None, bool, int, str, finite float, Decimal, tuple,
	list, dict with string keys, frozenset, datetime, date and instances of
	frozen dataclasses registered with :func:`register_dataclass`. Unsupported
	values raise ``KernelError``; there is deliberately no ``repr`` fallback.
	"""

	if value is None:
		return None
	if isinstance(value, bool):
		return value
	if isinstance(value, int):
		return value
	if isinstance(value, str):
		return value
	if isinstance(value, float):
		if not math.isfinite(value):
			raise KernelError("fixture floats must be finite")
		return value
	if isinstance(value, Decimal):
		return {_TAG: "decimal", "value": str(value)}
	if isinstance(value, datetime):
		return _encode_datetime(value)
	if isinstance(value, date):
		return {_TAG: "date", "value": value.isoformat()}
	if dataclasses.is_dataclass(value) and not isinstance(value, type):
		return _encode_dataclass(value)
	if isinstance(value, tuple):
		return {_TAG: "tuple", "items": [encode(item) for item in value]}
	if isinstance(value, list):
		return [encode(item) for item in value]
	if isinstance(value, frozenset):
		items = [encode(item) for item in value]
		items.sort(key=_canonical_json)
		return {_TAG: "frozenset", "items": items}
	if isinstance(value, dict):
		return _encode_dict(value)
	raise KernelError(f"unsupported fixture value type: {_qualified_name(type(value))}")


def _require_tag_shape(obj: dict[str, Any], kind: str, keys: frozenset[str]) -> None:
	if obj.get(_TAG) != kind or set(obj) != keys | {_TAG}:
		raise KernelError(f"malformed {kind} fixture value")


def _sequence_items(obj: dict[str, Any], kind: str) -> list[Any]:
	_require_tag_shape(obj, kind, frozenset({"items"}))
	items = obj["items"]
	if not isinstance(items, list):
		raise KernelError(f"{kind} fixture items must be a list")
	return items


def _decode_decimal(obj: dict[str, Any]) -> Decimal:
	_require_tag_shape(obj, "decimal", frozenset({"value"}))
	text = obj["value"]
	if not isinstance(text, str):
		raise KernelError("decimal fixture value must be a string")
	try:
		return Decimal(text)
	except InvalidOperation as exc:
		raise KernelError(f"invalid decimal fixture value: {text!r}") from exc


def _decode_datetime(obj: dict[str, Any]) -> datetime:
	keys = frozenset({"value"} | ({"fold"} & set(obj)) | ({"tz"} & set(obj)))
	_require_tag_shape(obj, "datetime", keys)
	text = obj["value"]
	if not isinstance(text, str):
		raise KernelError("datetime fixture value must be a string")
	fold = obj.get("fold", 0)
	if fold not in (0, 1) or isinstance(fold, bool) or ("fold" in obj and fold != 1):
		raise KernelError("datetime fixture fold must be 1 when present")
	try:
		value = datetime.fromisoformat(text)
	except ValueError as exc:
		raise KernelError(f"invalid datetime fixture value: {text!r}") from exc
	if "tz" in obj:
		key = obj["tz"]
		if not isinstance(key, str) or not key or value.tzinfo is not None:
			raise KernelError("datetime fixture tz must name a zone for a naive local time")
		try:
			zone = ZoneInfo(key)
		except (ZoneInfoNotFoundError, ValueError) as exc:
			raise KernelError(f"unknown datetime fixture zone: {key!r}") from exc
		value = value.replace(tzinfo=zone)
	return value.replace(fold=fold)


def _decode_date(obj: dict[str, Any]) -> date:
	_require_tag_shape(obj, "date", frozenset({"value"}))
	text = obj["value"]
	if not isinstance(text, str):
		raise KernelError("date fixture value must be a string")
	try:
		return date.fromisoformat(text)
	except ValueError as exc:
		raise KernelError(f"invalid date fixture value: {text!r}") from exc


def _decode_dict_tag(obj: dict[str, Any]) -> dict[str, Any]:
	_require_tag_shape(obj, "dict", frozenset({"entries"}))
	entries = obj["entries"]
	if not isinstance(entries, list):
		raise KernelError("dict fixture entries must be a list")
	decoded: dict[str, Any] = {}
	for entry in entries:
		if not isinstance(entry, list) or len(entry) != 2:
			raise KernelError("dict fixture entries must be [key, value] pairs")
		key, encoded = entry
		if not isinstance(key, str):
			raise KernelError("dict fixture entry keys must be strings")
		if key in decoded:
			raise KernelError(f"duplicate dict fixture key: {key!r}")
		decoded[key] = decode(encoded)
	return decoded


def _decode_dataclass(obj: dict[str, Any]) -> Any:
	_require_tag_shape(obj, "dataclass", frozenset({"type", "fields"}))
	name = obj["type"]
	fields_obj = obj["fields"]
	if not isinstance(name, str) or not isinstance(fields_obj, dict):
		raise KernelError("malformed dataclass fixture value")
	cls = _DATACLASSES.get(name)
	if cls is None:
		raise KernelError(f"unregistered frozen dataclass: {name}")
	fields = dataclasses.fields(cls)
	expected_names = {field.name for field in fields}
	if set(fields_obj) != expected_names:
		raise KernelError(f"dataclass fixture fields mismatch for {name}")
	decoded = {field.name: decode(fields_obj[field.name]) for field in fields}
	init_values = {field.name: decoded[field.name] for field in fields if field.init}
	try:
		instance = cls(**init_values)
	except Exception as exc:
		raise KernelError(f"cannot construct dataclass {name}: {exc}") from exc
	for field in fields:
		if not field.init:
			try:
				object.__setattr__(instance, field.name, decoded[field.name])
			except Exception as exc:
				raise KernelError(f"cannot set dataclass field {name}.{field.name}: {exc}") from exc
	return instance


def _decode_tagged(obj: dict[str, Any]) -> Any:
	kind = obj.get(_TAG)
	if not isinstance(kind, str):
		raise KernelError("fixture type tag must be a string")
	if kind == "decimal":
		return _decode_decimal(obj)
	if kind == "datetime":
		return _decode_datetime(obj)
	if kind == "date":
		return _decode_date(obj)
	if kind == "dataclass":
		return _decode_dataclass(obj)
	if kind == "dict":
		return _decode_dict_tag(obj)
	if kind == "tuple":
		return tuple(decode(item) for item in _sequence_items(obj, "tuple"))
	if kind == "frozenset":
		items = [decode(item) for item in _sequence_items(obj, "frozenset")]
		try:
			return frozenset(items)
		except TypeError as exc:
			raise KernelError("frozenset fixture items must be hashable") from exc
	raise KernelError(f"unknown fixture type tag: {kind}")


def decode(obj: Any) -> Any:
	"""Decode a typed JSON value produced by :func:`encode`.

	Plain JSON values decode to themselves, which keeps older simple fixtures
	readable. Tagged values are strictly validated; malformed or unknown tags
	raise ``KernelError``.
	"""

	if obj is None:
		return None
	if isinstance(obj, bool):
		return obj
	if isinstance(obj, int):
		return obj
	if isinstance(obj, str):
		return obj
	if isinstance(obj, float):
		if not math.isfinite(obj):
			raise KernelError("fixture floats must be finite")
		return obj
	if isinstance(obj, list):
		return [decode(item) for item in obj]
	if isinstance(obj, dict):
		if _TAG in obj:
			return _decode_tagged(obj)
		if not all(isinstance(key, str) for key in obj):
			raise KernelError("fixture dictionary keys must be strings")
		# A plain object has no order in the canonical fixture identifier.
		return {key: decode(obj[key]) for key in sorted(obj)}
	raise KernelError(f"encoded fixture value has unsupported JSON type: {type(obj).__name__}")
