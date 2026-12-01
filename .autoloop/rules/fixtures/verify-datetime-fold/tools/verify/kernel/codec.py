from datetime import datetime


def encode(value):
    if isinstance(value, datetime):
        return {"__t": "datetime", "value": value.isoformat()}
