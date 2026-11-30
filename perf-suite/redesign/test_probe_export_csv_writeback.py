"""Exercise page-cache eviction during buffered CSV writes."""

import csv
import io
import os
from tempfile import TemporaryFile
from unittest import TestCase, skipUnless
from unittest.mock import Mock, call, patch

from hypothesis import given
from hypothesis import strategies as st
from probe_export_ledger_snapshot import WritebackCsv


@skipUnless(hasattr(os, "posix_fadvise"), "needs POSIX page cache advice")
class TestWritebackCsv(TestCase):
    @given(st.lists(st.text(max_size=96), max_size=35))
    def test_eviction_preserves_exact_csv_bytes(self, cells):
        baseline = io.StringIO(newline="")
        csv.writer(baseline).writerows((cell * 9, str(index)) for index, cell in enumerate(cells))
        with TemporaryFile(mode="w+t", newline="", encoding="utf-8") as output:
            with patch("probe_export_ledger_snapshot.os.posix_fadvise") as advise:
                staged = WritebackCsv(output, flush_bytes=1)
                writer = csv.writer(staged)
                for index, cell in enumerate(cells):
                    writer.writerow((cell * 9, str(index)))
                    staged.flush()
            output.seek(0)
            self.assertEqual(output.buffer.read(), baseline.getvalue().encode())
            offset = 0
            for call in advise.call_args_list:
                _, start, length, _ = call.args
                self.assertEqual(start, offset)
                self.assertEqual(length % staged.page_size, 0)
                self.assertGreater(length, 0)
                offset += length
            self.assertEqual(offset, staged.evicted)

    def test_flush_syncs_before_advising_only_complete_pages(self):
        with TemporaryFile(mode="w+t", newline="", encoding="utf-8") as output:
            staged = WritebackCsv(output, flush_bytes=1)
            page = staged.page_size
            calls = Mock()
            with (
                patch("probe_export_ledger_snapshot.os.fdatasync", calls.sync),
                patch("probe_export_ledger_snapshot.os.posix_fadvise", calls.advise),
            ):
                staged.write("a" * (page - 1))
                staged.flush()
                self.assertEqual(calls.mock_calls, [])
                staged.write("b" * 3)
                staged.flush()
            self.assertEqual(
                calls.mock_calls,
                [
                    call.sync(staged.fd),
                    call.advise(staged.fd, 0, page, os.POSIX_FADV_DONTNEED),
                ],
            )

    def test_failed_sync_does_not_advise_or_advance(self):
        with TemporaryFile(mode="w+t", newline="", encoding="utf-8") as output:
            staged = WritebackCsv(output, flush_bytes=1)
            staged.write("a" * staged.page_size)
            with (
                patch("probe_export_ledger_snapshot.os.fdatasync", side_effect=OSError),
                patch("probe_export_ledger_snapshot.os.posix_fadvise") as advise,
                self.assertRaises(OSError),
            ):
                staged.flush()
            advise.assert_not_called()
            self.assertEqual(staged.evicted, 0)
