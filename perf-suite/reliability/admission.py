import email.utils
import math
from datetime import datetime, timezone

REOPEN_BUDGET_SECONDS = 12.0
INITIAL_BACKOFF_SECONDS = 0.1
MAX_BACKOFF_SECONDS = 1.0


def parse_retry_after(value, now=None):
    if value is None:
        return None
    text = str(value).strip()
    if not text:
        return None
    try:
        seconds = float(text)
    except ValueError:
        seconds = None
    if seconds is not None:
        return max(0.0, seconds) if math.isfinite(seconds) else None
    try:
        parsed = email.utils.parsedate_to_datetime(text)
    except (TypeError, ValueError):
        return None
    if parsed is None:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    if now is None:
        now = datetime.now(timezone.utc)
    return max(0.0, (parsed - now).total_seconds())


def retry_delay_seconds(attempt, retry_after=None, random_value=0.5):
    bounded = min(MAX_BACKOFF_SECONDS, INITIAL_BACKOFF_SECONDS * 2**attempt)
    if retry_after is not None:
        return max(0.0, retry_after) + bounded * 0.25 * random_value
    return bounded * (0.75 + 0.5 * random_value)
