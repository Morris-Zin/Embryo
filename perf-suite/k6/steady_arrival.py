"""Replay the two steady k6 arrival clocks against every observed voucher start."""

from collections import Counter
from datetime import datetime
from math import floor

from guest_resources import event_time

HOUR_MS = 3_600_000


def logged_ms(event, label):
    timestamp = datetime.fromisoformat(event["at"])
    if timestamp.tzinfo is None:
        raise ValueError(f"{label} lacks a timezone")
    return round(timestamp.timestamp() * 1000)


def completed_vouchers(events):
    completed = {}
    for event in events:
        if event.get("event") != "voucher_complete":
            continue
        client_id = event.get("client_voucher_id")
        if not isinstance(client_id, str) or not client_id or client_id in completed:
            raise ValueError("steady voucher completion lacks a unique client identity")
        completed[client_id] = logged_ms(event, "steady voucher completion")
    return completed


def planned_starts(events, phase, scale, regular_shapes):
    scale_num, scale_den = scale
    template = phase["voucher_template"]
    contention = phase["contention_template"]
    schedule = phase["steady_schedule"]
    regular_count = 60 * 88 * scale_num // scale_den
    contention_count = 60 * scale_num // scale_den
    if (
        len(template) != 88 * scale_num
        or len(contention) != scale_num
        or schedule["regularIterations"] != regular_count
        or schedule["contentionIterations"] != contention_count
    ):
        raise ValueError("steady template or iteration counts disagree with the target rate")

    mix_counts = Counter()
    for minute, mix in template:
        if type(minute) is not int or not 0 <= minute < scale_den or mix not in regular_shapes:
            raise ValueError("invalid steady regular template entry")
        mix_counts[(minute, mix)] += 1

    expected = {}
    regular_slots = set()
    iterations = set()
    for event in events:
        if event.get("event") != "voucher_iteration_entry":
            continue
        index = event.get("iteration")
        if (
            event.get("phase") != "baseline" or event.get("segment") != "baseline"
            or type(index) is not int or not 0 <= index < regular_count or index in iterations
        ):
            raise ValueError("invalid or duplicate steady regular iteration entry")
        iterations.add(index)
        block, position = divmod(index, len(template))
        minute, mix = template[position]
        sequence = event.get("sequence")
        shapes = regular_shapes[mix]
        entry_type = "purchase_cycle" if mix == "purchase_cycle" else shapes[0][0]
        if (
            type(event.get("minute")) is not int or event["minute"] != block * scale_den + minute
            or event.get("mix_key") != mix or event.get("type") != entry_type
            or type(event.get("line_count")) is not int or event["line_count"] != shapes[0][1]
            or type(sequence) is not int or not 0 <= sequence < mix_counts[(minute, mix)]
        ):
            raise ValueError(f"steady regular iteration {index} disagrees with its template slot")
        slot = (event["minute"], mix, sequence)
        if slot in regular_slots:
            raise ValueError("duplicate steady regular template slot")
        regular_slots.add(slot)
        for kind, lines in shapes:
            child_mix = kind if mix == "purchase_cycle" else mix
            expected[(False, event["minute"], sequence, child_mix, kind, lines)] = index
    if len(iterations) != regular_count:
        raise ValueError(f"steady regular iterations observed {len(iterations)}, expected {regular_count}")

    contention_slots = []
    for minute in range(scale_den):
        count = ((minute + 1) * scale_num) // scale_den - (minute * scale_num) // scale_den
        contention_slots.extend({"minute": minute, "sequence": sequence} for sequence in range(count))
    if contention != contention_slots:
        raise ValueError("steady contention template disagrees with the native burst sequence")
    for index in range(contention_count):
        block, position = divmod(index, len(contention_slots))
        slot = contention_slots[position]
        minute = block * scale_den + slot["minute"]
        sequence = slot["sequence"]
        for shop in range(6):
            expected[(True, minute, 6 * sequence + shop, "contention_sale", "sale", 10)] = index
        expected[(True, minute, sequence, "contention_transfer", "transfer", 50)] = index
    return expected


def check_steady_arrivals(config, events, regular_shapes, *, shared_hour=False):
    """Return the number of matched starts on the native schedule with causal completion clocks."""
    target = config["steady_target_rate"]
    if type(target) is not int or target not in (100, 125):
        raise ValueError("unsupported steady arrival target")
    scale_num, scale_den = (1, 1) if target == 100 else (5, 4)
    phase, = config["phases"]
    if (
        phase["name"] != "baseline" or phase["phase"] != "baseline" or phase["start_seconds"] != 0
        or (phase["scale_num"], phase["scale_den"]) != (scale_num, scale_den)
        or phase["duration_seconds"] != HOUR_MS // 1000
    ):
        raise ValueError("steady arrival lattice requires the single configured baseline hour")

    rates = {False: 88 * scale_num, True: scale_num}
    for stream, key in ((False, "regular_rate"), (True, "contention_rate")):
        if phase[key] != {"rate": rates[stream], "timeUnit": f"{scale_den}m"}:
            raise ValueError(f"unexpected steady {key}")

    measured_begin, scheduled_begin, measured_end = (
        round(event_time(events, name) * 1000)
        for name in ("measured_window_start", "scheduled_load_start", "measured_window_end")
    )
    if not 0 < measured_begin <= scheduled_begin <= measured_end - HOUR_MS:
        raise ValueError("the measured window does not cover the steady scheduled hour")

    expected = planned_starts(events, phase, (scale_num, scale_den), regular_shapes)
    if len(expected) != target * 60:
        raise ValueError("steady planned voucher starts do not total one target-rate hour")
    completed = completed_vouchers(events)
    origins = {}
    seen = set()
    clients = set()
    for event in events:
        if event.get("event") != "voucher_start":
            continue
        stream = event.get("contention")
        minute, sequence, lines = (event.get(key) for key in ("minute", "sequence", "line_count"))
        mix, kind = event.get("mix_key"), event.get("type")
        if (
            event.get("phase") != "baseline" or event.get("segment") != "baseline"
            or type(stream) is not bool
            or any(type(value) is not int for value in (minute, sequence, lines))
            or not isinstance(mix, str) or not isinstance(kind, str)
        ):
            raise ValueError("steady voucher start lacks a typed baseline slot identity")
        identity = (stream, minute, sequence, mix, kind, lines)
        index = expected.get(identity)
        if index is None or identity in seen:
            raise ValueError(f"unexpected or duplicate steady voucher slot at minute {minute}")
        seen.add(identity)
        client_id = event.get("client_voucher_id")
        if not isinstance(client_id, str) or not client_id or client_id in clients:
            raise ValueError("steady voucher start lacks a unique client identity")
        clients.add(client_id)

        stamp = event.get("scheduled_at_ms")
        if type(stamp) not in (int, float) or not scheduled_begin <= stamp <= measured_end:
            raise ValueError("steady scheduled timestamp is missing or outside the measured window")
        # Match JS evaluation order. k6 starts each executor at an integer epoch
        # millisecond. Both languages round the floating division and sum to binary64.
        offset = index * 60_000 * scale_den / rates[stream]
        origin = origins.setdefault(stream, round(stamp - offset))
        if not scheduled_begin <= origin <= measured_end - HOUR_MS:
            raise ValueError("steady executor hour is outside the measured window")
        if stamp != origin + offset:
            name = "contention" if stream else "regular"
            raise ValueError(f"steady {name} scheduled timestamp disagrees with iteration {index}")
        observed_ms = logged_ms(event, "steady voucher start")
        # k6 wakes its constant-arrival timer before dispatch and represents
        # this interval in whole nanoseconds. Allow one millisecond of boundary
        # flooring when comparing the two serialized millisecond clocks.
        if not scheduled_begin <= observed_ms <= measured_end or observed_ms < floor(stamp) - 1:
            raise ValueError(f"steady voucher start is outside its dispatch interval at minute {minute}")
        confirmed_ms = completed.get(client_id)
        if confirmed_ms is None:
            raise ValueError(f"steady voucher start has no matching completion at minute {minute}")
        if not observed_ms <= confirmed_ms <= measured_end:
            raise ValueError(f"steady voucher completion is outside its start-to-close interval at minute {minute}")
    if len(seen) != len(expected):
        raise ValueError(f"steady voucher starts matched {len(seen)}, expected {len(expected)}")
    if clients != completed.keys():
        raise ValueError("steady voucher completion has no matching start")
    if shared_hour:
        # Both native executors start at zero, but their clocks can start a few
        # milliseconds after setup logs the shared start. Both must begin in
        # the first regular interval so all scheduled slots fit in that hour.
        first_interval = 60_000 * scale_den / rates[False]
        if max(origins.values()) >= scheduled_begin + first_interval:
            raise ValueError("steady voucher streams do not share the attested scheduled hour")
    return len(seen)
