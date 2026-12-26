"""Headless controls for the guest runner's observations and failure reporting."""

import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from compare_runs import frame_metrics, require_paired, summarize
from interactions import fitted_windows
from measure import cursor_motion_rows
from packing import repeated_pair
from probe import (
    checked_refusal,
    covers_display,
    painted_cell,
    recipient,
    stream_frames,
    terminal_marker,
)
from suite import paced_rounds, run_case


class Observations(unittest.TestCase):
    def test_only_the_pty_refusal_can_prove_a_failed_write(self):
        checked_refusal(1, b"Input/output error (os error 5)", True)
        for msg in (b"Broken pipe", b"terminal writer stopped"):
            checked_refusal(1, msg, False)
            with self.assertRaises(RuntimeError):
                checked_refusal(1, msg, True)
        for code, message in (
            (0, b"success"),
            (-6, b"Input/output error (os error 5)"),
            (101, b"panic"),
            (2, b"usage"),
            (1, b"server unavailable"),
            (1, b"no such pane"),
            (1, b"Input/output error (os error 50)"),
        ):
            for first in (True, False):
                with self.subTest(code=code, message=message, first=first), self.assertRaises(RuntimeError):
                    checked_refusal(code, message, first)

    def test_only_motion_near_the_actual_echo_proves_a_cursor_effect(self):
        bounds = [28, 162, 55, 193]
        frames = [
            {"width": 938, "height": 658},
            {"display": 10, "initial": True, "spans": [[150, 32, 37]]},
            {"display": 12, "spans": [[150, 32, 37]]},
        ]
        for stamp in (21, 22):
            frames.append({"display": stamp, "spans": [
                [2, 32, 37], [162, 32, 37], [163, 32, 37], [193, 32, 37],
                [150, 820, 832],  # same row, far from the echo
                [151, 0, 938],  # full-width flash
            ]})
        frames.extend([
            {"display": 23, "spans": [[150, 32, 37]]},
            {"display": 23, "spans": [[150, 32, 37]]},
            {"display": 24, "spans": [[150, 37, 42]]},
        ])
        self.assertEqual(cursor_motion_rows(frames, 20, bounds), set())
        frames.append({"display": 25, "spans": [[150, 36, 37]]})
        self.assertEqual(cursor_motion_rows(frames, 20, bounds), {150})

    def test_a_flash_with_gaps_in_the_glyphs_is_not_local_motion(self):
        bounds = [28, 162, 55, 193]
        for spans in ([[150, 1, 937]], [[150, 14, 35], [150, 37, 55], [150, 208, 938]]):
            frames = [{"width": 938, "height": 658},
                      {"display": 21, "spans": spans}, {"display": 22, "spans": spans}]
            with self.subTest(spans=spans):
                self.assertEqual(cursor_motion_rows(frames, 20, bounds), set())

    def test_size_alone_is_not_fullscreen(self):
        state = {"active": 1, "screen": [1728, 1117]}
        frame = {
            "visible": True,
            "space": 1,
            "width": 1728,
            "height": 1117,
            "x": 0,
            "y": 0,
        }
        self.assertTrue(covers_display(state, frame))
        for change in (
            {"x": 29, "y": -715},
            {"space": 2},
            {"visible": False},
            {"height": 1116},
        ):
            self.assertFalse(covers_display(state, {**frame, **change}))

    def test_tab_fit_and_override_must_refer_to_the_same_window(self):
        def window(tabs, rows):
            return {"tabs": tabs, "rows": rows, "fit": {"rows": rows, "counts": [tabs]}}

        original = {"a": window(1, 2), "b": window(7, 2)}
        good = {"selected": "a", "windows": {"a": window(1, 3), "b": window(7, 2)}}
        self.assertEqual(fitted_windows(good, "tab-fit-one", original), good["windows"])
        self.assertIsNone(fitted_windows(good, "tab-fit-seven", original))
        for windows in [
            {"a": window(1, 2), "b": window(7, 3)},
            {"a": window(7, 3), "b": window(1, 2)},
            {"a": window(1, 3), "c": window(7, 2)},
            {"a": {**window(1, 3), "fit": window(7, 3)["fit"]}, "b": window(7, 2)},
            {"a": window(1, 3), "b": {**window(7, 2), "rows": 3}},
        ]:
            self.assertIsNone(fitted_windows({**good, "windows": windows}, "tab-fit", original))

    def test_fixture_color_bounds_must_overlap_vertically_in_order(self):
        boxes = [[0, 0, 0, 0, 0] for _ in range(6)]

        def observe(*_):
            return {"boxes": boxes}

        boxes[1] = [50, 80, 100, 115, 65]
        self.assertFalse(terminal_marker(observe, None))
        boxes[4] = [110, 80, 155, 115, 60]
        self.assertTrue(terminal_marker(observe, None))
        boxes[4] = [110, 120, 155, 154, 60]
        self.assertFalse(terminal_marker(observe, None))

    def test_cursor_offset_uses_the_captured_first_row_and_one_cell(self):
        boxes = [[0, 0, 0, 0, 0] for _ in range(6)]
        boxes[1] = [16, 71, 123, 89, 575]
        size = {"cols": 244, "rows": 67, "pixel_width": 3416, "pixel_height": 2144}
        for x, y in [(0, 1), (6, 3), (244, 0)]:
            left, top = 14 + 14 * x, 66 + 32 * y
            boxes[3] = [left, top, left + 13, top + 31, 448]
            self.assertEqual(painted_cell(boxes, size), (x, y))
        boxes[3][2] += 14
        with self.assertRaisesRegex(RuntimeError, "multiple cells"):
            painted_cell(boxes, size)

    def test_each_batch_repaints_the_same_pair_on_the_selected_engine(self):
        good = [(8, 3, 61), (8, 5, 62), (8, 5, 65), (8, 3, 66)]
        self.assertTrue(repeated_pair(good, 8))
        self.assertFalse(repeated_pair(good[:3], 8))
        for item in [(7, 3, 66), (8, 3, 61), (8, 5, 66), (8, 9, 66)]:
            self.assertFalse(repeated_pair(good[:3] + [item], 8))
        self.assertFalse(
            repeated_pair([(8, v, i) for i, v in enumerate([3, 3, 5, 5])], 8)
        )

    def test_both_visible_output_counters_advance_on_every_generation(self):
        def observe(_, value):
            boxes = [[0] * 5 for _ in range(6)]
            for row, index in enumerate((3, 4, 5)):
                width = 12 * (1 + ((value >> (5 * (row - 1))) & 31) if row else 1)
                x = 3 + (value >> 10) * 12 if row == 1 else 3
                boxes[index] = [x, 24 * row, x + width - 1, 24 * row + 23, width * 24]
            return {"boxes": boxes}

        first = {"a": 32, "b": 1023}
        second = {"a": 44, "b": 1032}
        self.assertEqual(stream_frames(second, observe, first), second)
        for stuck in (first, {**second, "a": 32}, {**second, "b": 900}, {"a": 44}):
            with self.assertRaisesRegex(RuntimeError, "output marker"):
                stream_frames(stuck, observe, first)

    def test_the_same_terminal_must_get_both_keys(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            a, b = root / "input.1", root / "input.2"
            a.write_bytes(b"x")
            b.touch()
            old = recipient(root, b"x")
            self.assertEqual(old, a)
            b.write_bytes(b"y")
            self.assertIsNone(recipient(root, b"xy"))
            a.write_bytes(b"")
            b.write_bytes(b"xy")
            self.assertNotEqual(recipient(root, b"xy"), old)
            b.write_bytes(b"")
            a.write_bytes(b"xy")
            self.assertEqual(recipient(root, b"xy"), old)


class Trials(unittest.TestCase):
    def sample(self):
        # A slow earlier worker and retained-only submissions must not affect
        # paint times for the last renderer's visible output.
        return {
            "generation": 2,
            "schedule": "paced",
            "events": [("down", 100), ("up", 102), ("down", 330), ("up", 337)],
            "frames": [{"ns_per_tick": 1e6}]
            + [
                {"status": status, "display": t}
                for status, t in [
                    (0, 91),
                    (0, 102),
                    (1, 105),
                    (0, 116),
                    (0, 136),
                    (0, 330),
                    (0, 350),
                ]
            ],
            "accepted": [
                [1, 1, 1, 1, 1, 88000000, 1, 1, 1, 5, 1],
                [2, 1, 1, 1, 1, 21000000, 1, 0, 1, 2, 0],
                [2, 2, 1, 1, 1, 3000000, 1, 1, 1, 3, 1],
                [2, 2, 2, 1, 1, 5000000, 1, 1, 1, 3, 1],
            ],
            "tables": ["Key(gui.paint.impl) 9ms 12ms 20ms 15 140ms"],
        }

    def test_last_worker_and_launch_have_separate_statistics(self):
        doc = self.sample()
        summary = frame_metrics(doc)
        self.assertEqual(summary["child_paint_ms"], 4)
        self.assertEqual(summary["p95_child_paint_ms"], 5)
        self.assertEqual(summary["blits_timed"], 2)
        self.assertEqual(summary["drawable_frames"], 2)
        self.assertEqual(summary["retained_high"], 5)
        self.assertEqual(summary["launch_paint_impl_p95_ms"], 20)
        self.assertNotIn("paint_impl_p95_ms", summary)
        del doc["accepted"][2:]
        with self.assertRaisesRegex(ValueError, "final renderer"):
            frame_metrics(doc)

    def test_timing_rows_with_counts_of_slow_values_are_read(self):
        doc = self.sample()
        doc["tables"] = ["Key(gui.paint.impl) 9ms 12ms 20ms 15 140ms 3 2 1"]
        summary = frame_metrics(doc)
        self.assertEqual(summary["launch_paint_impl_p95_ms"], 20)
        self.assertEqual(summary["launch_paint_impl_samples"], 15)
        self.assertEqual(summary["launch_paint_impl_invalid_rows"], 0)
        doc["tables"] = ["Key(gui.paint.impl) 9ms 12ms 20ms 15 140ms 3 2"]
        summary = frame_metrics(doc)
        self.assertNotIn("launch_paint_impl_p95_ms", summary)
        self.assertEqual(summary["launch_paint_impl_invalid_rows"], 1)

    def test_typing_cadence_uses_complete_frames_between_key_downs(self):
        doc = self.sample()
        self.assertEqual(frame_metrics(doc)["typing_frame_interval_ms"], 20)
        self.assertEqual(frame_metrics(doc)["p95_typing_frame_interval_ms"], 194)
        doc["frames"][5]["display"] = 116
        with self.assertRaisesRegex(ValueError, "frame timestamps"):
            frame_metrics(doc)

    def test_the_same_launch_cannot_be_counted_twice(self):
        with (
            tempfile.TemporaryDirectory() as folder,
            mock.patch("compare_runs.trial_metrics", return_value={"echo_ms": 1}),
        ):
            root = Path(folder)
            sample = {
                "schedule": "paced",
                "mode": "direct",
                "host": "h",
                "build": "b",
                "fingerprint": "f",
                "geometry": [],
                "stats": [{"processes": [{"start": 104, "pid": 3}]}],
            }
            (root / "measure-paced-direct-3.json").write_text(json.dumps(sample))
            self.assertEqual(summarize([root])["paced"]["order"], ["direct"])
            with self.assertRaisesRegex(ValueError, "duplicate launch"):
                summarize([root, root])

    def test_compare_all_paced_trials_in_balanced_order(self):
        order = [mode for group in paced_rounds() for mode in group]
        stats = {"split": {"echo_ms": {"max": 10}}, "delayed": {"echo_ms": {"min": 11}}}

        def require(sequence, failures=()):
            require_paired(
                {"paced": {"trials": stats, "order": sequence}, "rejected": failures}
            )

        require(order)
        for failure in ("incomplete", "rejected"):
            with self.assertRaisesRegex(SystemExit, "incomplete"):
                require(order, [{"schedule": "paced", "outcome": failure}])
        with self.assertRaisesRegex(SystemExit, "all four"):
            require(order[:-1])
        with self.assertRaisesRegex(SystemExit, "unbalanced"):
            require(order[:4] * 6)
        stats["delayed"]["echo_ms"]["min"] = 10
        with self.assertRaisesRegex(SystemExit, "did not separate"):
            require(order)

    @mock.patch("sys.stdout", new_callable=io.StringIO)
    def test_timeout_unwinds_the_driver_and_preserves_the_next_result(self, output):
        with tempfile.TemporaryDirectory() as directory:
            done = Path(directory) / "cleaned"
            program = """
import sys, time
from pathlib import Path
try:
    print("PASS only an early check", flush=True)
    time.sleep(60)
finally:
    Path(sys.argv[1]).touch()
"""
            timeout = run_case(
                "slow", [sys.executable, "-c", program, done], os.environ, timeout=2
            )
            self.assertTrue(done.exists())
            self.assertEqual(timeout["failure"], "timeout")
            self.assertFalse(timeout["passed"])
            following = run_case(
                "following", [sys.executable, "-c", "print('PASS later')"], os.environ
            )
            self.assertTrue(following["passed"])
            self.assertIn("FAILED slow timeout", output.getvalue())


if __name__ == "__main__":
    unittest.main()
