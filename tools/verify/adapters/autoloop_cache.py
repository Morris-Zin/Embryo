"""Adapter boundary between kernel result reuse and autoloop's CheckCache.

TODO(S10): CheckCache cannot currently implement the kernel ResultStore API.
ResultStore lookup receives only a key digest, while CheckCache.lookup requires
the full CheckCacheKey plus a ReceiptValidator; ResultStore.put receives only a
LawResult, while CheckCache.store requires a receipt id and validator and stores
CheckOutcome metadata rather than the serialized LawResult JSON payload. Close
this gap by adding a receipt-bearing JSON-result API (or a facade with access to
the full key and receipt ledger) before enabling this adapter.
"""

from __future__ import annotations

from autoloop.verification.cache import CheckCache

from verify.kernel.model import LawResult

_ADAPTER_GAP = (
	"CheckCache requires a full CheckCacheKey, receipt id and receipt validator "
	"and stores CheckOutcome metadata, not a serialized LawResult JSON payload "
	"addressable only by key digest"
)


class AutoloopCacheStore:
	"""Documented stub for the not-yet-implementable CheckCache ResultStore."""

	def __init__(self, cache: CheckCache) -> None:
		self.cache = cache

	def get(self, key_digest: str) -> LawResult | None:
		raise NotImplementedError(_ADAPTER_GAP)

	def put(self, key_digest: str, result: LawResult) -> None:
		raise NotImplementedError(_ADAPTER_GAP)


AutoloopCacheResultStore = AutoloopCacheStore
