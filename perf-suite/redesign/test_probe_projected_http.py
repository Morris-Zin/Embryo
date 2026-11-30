"""Exercise the posting probe's request and process boundary."""

import sys
from contextlib import contextmanager
from subprocess import PIPE, TimeoutExpired
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import Mock, patch

from compare_seasonal_valuation import exact_integer
from hypothesis import given
from hypothesis import strategies as st
from probe_projected_http import (
    KERNEL,
    SALE,
    SITE,
    TRANSFER,
    calculate_projection,
    projected_sale_writer,
    request_kind,
    run,
)
from probe_sale_projection import (
    UnsupportedProjection,
    log_native_fallback,
    projection_data,
)
from replay_transfer_projection import projected_transfer_writer


class ProjectedHttpTest(TestCase):
    @given(
        st.sampled_from(["POST", "GET", "PATCH"]),
        st.sampled_from([SALE, TRANSFER, SALE + "/other", "/api/method/ping"]),
        st.sampled_from([SITE, "other.localhost", ""]),
        st.sampled_from([True, False, None]),
    )
    def test_scope(self, method, path, site, multithread):
        environ = {
            "REQUEST_METHOD": method, "PATH_INFO": path,
            "HTTP_X_FRAPPE_SITE_NAME": site, "HTTP_HOST": "18086",
            "wsgi.multithread": multithread,
        }
        expected = {SALE: "sale", TRANSFER: "transfer"}.get(path)
        if (method, site, multithread) != ("POST", SITE, False):
            expected = None
        self.assertEqual(request_kind(environ), expected)
        if expected is None:
            response = object()
            app = Mock(return_value=response)
            with patch("probe_projected_http.subprocess.run") as child:
                self.assertIs(run(app, environ, None), response)
            child.assert_not_called()

    def test_request_failure_restores_writer_without_starting_kernel(self):
        def handle_request(*_):
            self.assertTrue(active)
            raise ValueError("request failed")

        @contextmanager
        def change_writer():
            active.append(True)
            try:
                yield
            finally:
                active.pop()

        active = []
        env = {
            "REQUEST_METHOD": "POST", "PATH_INFO": SALE,
            "HTTP_HOST": SITE + ":18086", "wsgi.multithread": False,
        }
        modules = {"frappe": SimpleNamespace()}
        with patch.dict(sys.modules, modules), (
            patch("probe_projected_http.projected_sale_writer", return_value=(change_writer(), []))
        ), patch("probe_projected_http.subprocess.run") as child:
            with self.assertRaisesRegex(ValueError, "request failed"):
                run(handle_request, env, None)
            self.assertEqual(active, [])
            child.assert_not_called()

    def test_kernel_receives_one_request_with_a_timeout(self):
        with patch("probe_projected_http.subprocess.run") as child:
            child.return_value.stdout = '{"type":"transfer_projected","data":[]}\n'
            response, _ = calculate_projection("transfer", [])
        self.assertEqual(response, {"type": "transfer_projected", "data": []})
        child.assert_called_once_with(
            [KERNEL, "--project-transfer"], input="[]\n", stdout=PIPE,
            text=True, check=True, timeout=5,
        )

    def test_kernel_timeout_propagates(self):
        with patch(
            "probe_projected_http.subprocess.run", side_effect=TimeoutExpired(KERNEL, 5),
        ), self.assertRaises(TimeoutExpired):
            calculate_projection("sale", [])

    @given(st.sampled_from(["sale", "transfer"]), st.integers(2, 100))
    def test_rejected_projection_traces_inconsistent_fifo_openings(self, kind, quantity):
        opening = {"item_code": "A", "quantity": quantity, "layers": [{"qty": 1, "cost": 3}]}
        if kind == "sale":
            inputs = [{"opening_quantity": quantity, "opening": opening}]
        else:
            inputs = [{
                "item_code": "A", "source": opening,
                "target": {"quantity": 0, "layers": []},
            }]
        rejected = '{"type":"rejected","data":"invalid_inventory_state"}'
        with patch("probe_projected_http.subprocess.run") as child, patch("builtins.print") as logged:
            child.return_value.stdout = rejected
            response, _ = calculate_projection(kind, inputs)
        self.assertEqual(response["data"], "invalid_inventory_state")
        leg = "sale" if kind == "sale" else "source"
        logged.assert_called_once_with(
            f'APP_HTTP_FIFO_OPENING [{{"item": "A", "leg": "{leg}", "ledger_qty": {quantity}, "fifo_qty": 1}}]',
            flush=True,
        )

    @given(st.text())
    def test_kernel_rejection_logs_only_known_codes(self, code):
        with self.assertRaises(UnsupportedProjection) as caught:
            projection_data({"type": "rejected", "data": code}, "sale_projected")
        self.assertEqual(
            caught.exception.reason,
            f"kernel_{code}" if code in (
                "invalid_input", "insufficient_stock", "amount_overflow", "invalid_inventory_state"
            ) else "kernel_rejected",
        )

    def test_precision_fallback_does_not_log_values(self):
        with self.assertRaises(ValueError) as caught:
            exact_integer("0.0000000001", 1_000_000_000)
        with patch("builtins.print") as logged:
            log_native_fallback("sale", caught.exception)
        logged.assert_called_once_with("APP_HTTP_PROJECTION sale native reason=unsupported_precision", flush=True)

    def test_sale_falls_back_only_before_publication(self):
        native = Mock(return_value="native")
        controller = SimpleNamespace(make_sl_entries=native)
        modules = {
            "erpnext.controllers.stock_controller": SimpleNamespace(StockController=controller),
        }
        doc = SimpleNamespace(name="invoice", docstatus=1, flags={"khitmee_stock_prelocked": True})
        entries = [object()]
        with (
            patch.dict(sys.modules, modules),
            patch("probe_ledger_batch.LedgerBatch"),
            patch("probe_sale_projection.project_stock", return_value=({}, 0, 0)) as project,
            patch("probe_sale_projection.post_projected_stock") as publish,
            patch("builtins.print") as logged,
        ):
            writer, posted = projected_sale_writer(None, None)
            with writer:
                publish.side_effect = UnsupportedProjection(
                    "inventory dimensions", reason="inventory_dimensions"
                )
                self.assertEqual(controller.make_sl_entries(doc, entries), "native")
                publish.side_effect = ValueError("write failed")
                with self.assertRaisesRegex(ValueError, "write failed"):
                    controller.make_sl_entries(doc, entries)
                logged.assert_called_once_with(
                    "APP_HTTP_PROJECTION sale native reason=inventory_dimensions", flush=True
                )
                logged.reset_mock()
                project.side_effect = ValueError("could contain a voucher identifier")
                self.assertEqual(controller.make_sl_entries(doc, entries), "native")
                logged.assert_called_once_with(
                    "APP_HTTP_PROJECTION sale native reason=unclassified", flush=True
                )
        self.assertEqual([call.args for call in native.call_args_list], [(doc, entries)] * 2)
        self.assertEqual(posted, [])

    def test_transfer_never_falls_back_after_first_projected_leg(self):
        native = Mock()
        source = [SimpleNamespace(voucher_detail_no="item", warehouse="source")]
        target = [SimpleNamespace(voucher_detail_no="item", warehouse="target")]
        stock_entry = SimpleNamespace(make_sl_entries=native)

        class StockEntry:
            def __init__(self):
                self.items = [SimpleNamespace(name="item")]

            def update_stock_ledger(self):
                stock_entry.make_sl_entries(source)
                stock_entry.make_sl_entries(target)

        stock_entry.StockEntry = StockEntry
        modules = {
            "erpnext.stock": SimpleNamespace(stock_ledger=SimpleNamespace(make_sl_entries=native)),
            "erpnext.stock.doctype.stock_entry": SimpleNamespace(stock_entry=stock_entry),
        }
        with (
            patch.dict(sys.modules, modules),
            patch("replay_transfer_projection.project_transfer", return_value=[("source", {}), ("target", {})]),
            patch("replay_transfer_projection.post_projected_stock") as publish,
        ):
            for prior_leg_posted in (False, True):
                with self.subTest(prior_leg_posted=prior_leg_posted):
                    native.reset_mock()
                    failure = UnsupportedProjection("unsupported entry")
                    publish.side_effect = [None, failure] if prior_leg_posted else [failure]
                    writer, posted = projected_transfer_writer(None, None, ledger_mode="", allow_native=True)
                    with writer:
                        if prior_leg_posted:
                            with self.assertRaises(UnsupportedProjection):
                                StockEntry().update_stock_ledger()
                            native.assert_not_called()
                        else:
                            StockEntry().update_stock_ledger()
                            self.assertEqual([call.args for call in native.call_args_list], [(source,), (target,)])
                        self.assertEqual(posted, [])
