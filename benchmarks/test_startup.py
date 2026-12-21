"""Portable fixtures for the packaged launch and process counters."""

import contextlib
import io
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import sample_process
import summarize


class StartupTests(unittest.TestCase):
    def trace(self, text):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        path = Path(temp.name) / "one.startup"
        path.write_text(text, encoding="utf-8-sig")
        return path

    def test_launches_remain_separate_with_optional_stages_and_process_samples(self):
        first = self.trace(
            "mercury-startup first_redraw 1000\n"
            "mercury-startup first_redraw 500000\n"
            "mercury-startup composer_focused 2100\n"
            "mercury-process 10485760 40000 5000000\n"
        )
        second = self.trace("mercury-startup first_redraw 3000\n")
        with contextlib.redirect_stdout(io.StringIO()) as output:
            summarize.startup([first, second])
        self.assertIn("first_redraw runs=2/2 median_ms=2.00 p95_ms=3.00", output.getvalue())
        self.assertIn("composer_focused runs=1/2", output.getvalue())
        self.assertIn("rss_mib runs=1/2 median=10.00", output.getvalue())
        self.assertIn("idle_cpu_percent runs=1/2 median=0.80", output.getvalue())

    def test_a_window_handle_alone_does_not_qualify_for_a_redraw_comparison(self):
        trace = self.trace(
            "mercury-startup main_window_handle 500000\r\n"
            "mercury-process 1048576 0 5000000\r\n"
        )
        with self.assertRaisesRegex(SystemExit, "no first redraw"):
            summarize.startup([trace])
        with contextlib.redirect_stdout(io.StringIO()) as output:
            summarize.smoke(trace)
        self.assertIn("First redraw timing is missing", output.getvalue())
        self.assertNotIn("p95", output.getvalue())

    def test_duplicate_or_invalid_process_samples_are_rejected(self):
        for data in ["mercury-process 4096 0 0\n", "mercury-process 4096 10 20\n" * 2]:
            with self.assertRaisesRegex(SystemExit, "invalid process"):
                summarize.sample(self.trace("mercury-startup first_redraw 10\n" + data))

    def test_linux_counter_units_and_names_with_parentheses(self):
        # /proc fields 3 to 24 inclusive. The CPU ticks are fields 14 and 15.
        row = "145 (name ) with spaces) S 4 5 6 7 8 9 10 11 12 13 12 3 16 17 18 19 20 21 250 23 15"
        self.assertEqual(sample_process.linux_sample(row, 4096, 100), ("250", 61440, 150000))

    def test_macos_time_and_rss_units(self):
        sample = sample_process.mac_sample("  2048  0:01.25  Mon Jun 12 10:23:45 2023\n")
        self.assertEqual(sample, ("Mon Jun 12 10:23:45 2023", 2097152, 1250000))
        self.assertEqual(sample_process.mac_sample("1 01:00:02.50 started")[2], 3602500000)

    def test_rejects_a_reused_process_id(self):
        read = mock.Mock(side_effect=[("A", 100, 10), ("B", 100, 11)])
        with mock.patch.object(sample_process.time, "sleep"):
            with self.assertRaises(RuntimeError):
                sample_process.sample(read, 145, 5)
