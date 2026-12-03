"""Replay the form-save races with a delayed response from a local tape server."""

import argparse
from pathlib import Path
from threading import Event
import time

from replay import HeadlessDriver, ReplayCredentials, until
from replay_server import LOGIN, Replay, serve
from tape import SAVEDOCS, Store, canonical_json, normalize_fixture_suffix


class DelayedSave(Replay):
    def __init__(self, store, tape):
        super().__init__(store, tape)
        self.received = Event()
        self.release = Event()
        self.replied = Event()
        self.saves = []

    def dispatch(self, key, wire=None):
        if key["path"] != SAVEDOCS:
            return super().dispatch(key, wire)

        doc = dict(key["args"]["doc"])
        doc.pop("__unsaved", None)
        if doc.pop("__islocal", None):
            doc["name"] = doc["item_code"] = doc["item_name"]
        body = canonical_json({"docs": [doc]})
        with self.lock:
            self.saves.append(doc["name"])
            self.apply_write(key, body)
            first = len(self.saves) == 1

        if first:
            self.received.set()
            if not self.release.wait(timeout=20):
                return 504, {"content-type": "application/json"}, b"{}"
        with self.lock:
            self.last_request = time.monotonic()
        if first:
            self.replied.set()
        return 200, {"content-type": "application/json"}, body


def open_fixture(driver, name):
    driver.open_list_row(name=name)
    assert until(lambda: driver.route() == f"/app/item/{name}", timeout=7)
    driver.find("Duplicate", "Button")


def new_draft(driver):
    driver.click_action("Duplicate")
    assert until(lambda: driver.title() == "New Item" and driver.feedback("Not Saved"), timeout=7)


def same_route_race(driver, replay, original):
    new_draft(driver)
    driver.input("Item Name", "REPLAY-DRAFT-A")
    driver.click_action("Save")
    assert replay.received.wait(7), "Draft A never reached savedocs"
    driver.click_action("Save")
    driver.back()
    assert until(lambda: driver.route() == f"/app/item/{original}", timeout=7)

    new_draft(driver)
    replay.release.set()
    assert replay.replied.wait(7) and replay.idle(), "Draft A's reply did not settle"
    assert driver.feedback("Not Saved"), "Draft A cleared draft B's dirty state"
    assert driver.title() == "New Item", "Draft A replaced draft B"
    driver.input("Item Name", "REPLAY-DRAFT-B")

    driver.click_action("Save")
    assert until(lambda: driver.route() == "/app/item/REPLAY-DRAFT-B"
                 and driver.feedback("Saved"), timeout=7)
    assert replay.saves == ["REPLAY-DRAFT-A", "REPLAY-DRAFT-B"], replay.saves


def save_while_away(driver, replay, original):
    driver.set_field("description", "Saved while the list was visible")
    driver.click_action("Save")
    assert replay.received.wait(7), "The edit never reached savedocs"
    driver.click_control("Back to list")
    assert until(lambda: driver.route() == "/app/item", timeout=7)
    replay.release.set()
    assert replay.replied.wait(7) and replay.idle(), "The save reply did not settle"
    assert driver.route() == "/app/item"

    open_fixture(driver, original)
    description = driver.form_control("Description", "TextInput")
    assert description.get("accessibleValue") == "Saved while the list was visible", (
        "Reopening the item displayed the pre-save description"
    )
    resource = normalize_fixture_suffix(f"/api/resource/Item/{original}", replay.fixture_id)
    reads = [row for row in replay.requests() if row["request"]["path"] == resource]
    assert len(reads) >= 2, "Reopening the edited document must fetch it from the server"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--native-exe", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    scenarios = {case.__name__: case for case in (same_route_race, save_while_away)}
    parser.add_argument("--scenario", choices=scenarios)
    args = parser.parse_args()
    store = Store(args.corpus)
    tape = store.tape(store.manifest()["scenarios"]["list_open_back"])
    login = next(row["request"] for row in tape["bootstrap"] if row["request"]["path"] == LOGIN)

    for name in [args.scenario] if args.scenario else scenarios:
        out = args.out.resolve() / name
        out.mkdir(parents=True, exist_ok=False)
        replay = DelayedSave(store, tape)
        with serve(replay) as url:
            driver = HeadlessDriver(
                ReplayCredentials(url, login["args"]["usr"]), args.native_exe.resolve(),
                tape["context"], tuple(tape["viewport"]), out / "native.log", "software",
            )
            try:
                replay.begin(0, bootstrap=True)
                driver.open_route("/app/item")
                replay.begin(2)
                original = tape["context"]["document"]
                open_fixture(driver, original)
                scenarios[name](driver, replay, original)
                print(f"{name}: PASS", flush=True)
            finally:
                replay.release.set()
                driver.close()


if __name__ == "__main__":
    main()
