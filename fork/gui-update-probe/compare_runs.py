#!/usr/bin/env python3
"""Summarize matched guest trials without imputing results for missing samples."""

import argparse
import json
import math
import re
from collections import defaultdict
from itertools import combinations
from pathlib import Path
from statistics import median

from measure import GENERATIONS, KEY_COUNT, SCROLL_COUNT


def distribution(values):
    samples = sorted(values)
    if not samples:
        return None
    return {
        "n": len(samples),
        "min": samples[0],
        "median": median(samples),
        "p95": samples[math.ceil(0.95 * len(samples)) - 1],
        "max": samples[-1],
    }


def rate(before, after):
    stats = defaultdict(float)
    for p, q in zip(before, after):
        if (p["pid"], p["start"]) != (q["pid"], q["start"]) or q["mach"] <= p["mach"]:
            raise ValueError("process or clock changed inside sample")
        ticks = q["mach"] - p["mach"]
        cpu = 100 * ((q["user"] - p["user"]) + (q["system"] - p["system"])) / ticks
        stats["cpu_percent"] += cpu
        stats["window_cpu_percent" if p is before[0] else "child_cpu_percent"] += cpu
        for key in ("idle", "interrupts"):
            stats[key + "_wakeups_per_second"] += (
                (q[key] - p[key]) * 1e9 / (ticks * p["ns_per_tick"])
            )
    if len(before) != len(after):
        raise ValueError("process set changed inside sample")
    return stats


def frame_metrics(doc):
    values = {}
    keys = [t for kind, t in doc["events"] if kind == "down"]
    frames = [
        row["display"]
        for row in doc["frames"]
        if row.get("status") == 0 and keys[0] <= row["display"] <= keys[-1]
    ]
    if len(frames) > 1:
        scale = next(
            row["ns_per_tick"] for row in doc["frames"] if "ns_per_tick" in row
        )
        gaps = [(b - a) * scale / 1e6 for a, b in zip(frames, frames[1:])]
        if min(gaps) <= 0:
            raise ValueError("inconsistent typing frame timestamps")
        values["typing_frame_interval_ms"] = median(gaps)
        values["p95_typing_frame_interval_ms"] = distribution(gaps)["p95"]
    elif doc["schedule"] == "paced":
        raise ValueError("missing complete frames during typing")

    render = doc["accepted"]
    if render:
        if min(r[9] for r in render) < 1:
            raise ValueError("lost all retained images")
        values["retained_high"] = max(r[9] for r in render)
        visible = [r for r in render if r[0] == doc["generation"] and r[10]]
        if not visible:
            raise ValueError("no visible frames from the final renderer")
        for name, col in [
            ("capture", 3),
            ("roundtrip", 4),
            ("child_paint", 5),
            ("stage", 6),
            ("gpu_blit", 7),
            ("accept", 8),
        ]:
            spans = [r[col] * 1e-6 for r in visible if r[col]]
            if spans:
                values[name + "_ms"] = median(spans)
                values["p95_" + name + "_ms"] = distribution(spans)["p95"]
        values["blits_timed"] = sum(r[7] > 0 for r in visible)
        values["drawable_frames"] = len(visible)
    # The host's histogram survives swaps, including the direct warmup.
    for prefix, key in (
        ("launch_key_to_paint", "gui.key_to_paint"),
        ("launch_paint_impl", "gui.paint.impl"),
    ):
        rows = [s.split() for s in doc["tables"] if s.startswith("Key(" + key + ")")]
        # Some archived trials multiplexed two processes onto stderr.
        # Never read a truncated or interleaved timing row as a percentile.
        # Engines since 2026-12-24 add three counts of slow values to a row.
        values[prefix + "_invalid_rows"] = sum(
            len(r) not in (6, 9) or not r[4].isdigit() for r in rows
        )
        if rows and len(rows[-1]) in (6, 9) and rows[-1][4].isdigit():
            values[prefix + "_samples"] = int(rows[-1][4])
            for field, cell in [("p50", rows[-1][1]), ("p95", rows[-1][3])]:
                match = re.fullmatch(r"([\d.]+)(ns|µs|ms|s)", cell)
                if match:
                    values[prefix + "_" + field + "_ms"] = (
                        float(match[1])
                        * {"ns": 1e-6, "µs": 0.001, "ms": 1.0, "s": 1e3}[match[2]]
                    )
    return values


def trial_metrics(doc):
    if (
        doc["generation"] != GENERATIONS[doc["mode"]]
        or bool(doc["accepted"]) != bool(doc["generation"])
        or [row[0] for row in doc["producer"]] != list(range(1, KEY_COUNT + 1))
        or any(
            sum(kind == name for kind, _ in doc["events"]) != count
            for name, count in (
                ("down", KEY_COUNT),
                ("up", KEY_COUNT),
                ("repeat", 0),
                ("scroll", SCROLL_COUNT),
            )
        )
        or any(
            len(doc[k]) != KEY_COUNT
            for k in ("echo_ms", "ingress_ms", "producer_ms", "display_ms")
        )
        or len(doc["scroll_intervals_ms"]) != len(doc["scroll_markers"]) - 1
    ):
        raise ValueError("incomplete input or renderer observations")
    values = {}
    for key in (
        "echo_ms",
        "ingress_ms",
        "producer_ms",
        "display_ms",
        "scroll_intervals_ms",
    ):
        values[key] = median(doc[key])
        values["p95_" + key] = distribution(doc[key])["p95"]
    values["first_echo_ms"] = doc["echo_ms"][0]
    values["scroll_first_ms"] = doc["scroll_first_ms"]
    values["scroll_tail_ms"] = doc["scroll_tail_ms"]
    values["scroll_observed"] = len(doc["scroll_markers"])
    values["scroll_received"] = sum(k == "scroll" for k, _ in doc["events"])
    values.update(frame_metrics(doc))
    stages = {r["phase"]: r["processes"] for r in doc["stats"]}
    for label, first, last in (
        ("rest", "rest", "awake"),
        ("typing", "typing", "typed"),
        ("scroll", "scrolling", "scrolled"),
    ):
        for k, v in rate(stages[first], stages[last]).items():
            values[label + "_" + k] = v
    for stage in ("awake", "scrolled"):
        for mem in ("rss", "footprint"):
            sizes = [p[mem] / 1048576 for p in stages[stage]]
            values[f"{stage}_sum_{mem}_mib"] = sum(sizes)
            values[f"{stage}_window_{mem}_mib"] = sizes[0]
            if len(sizes) > 1:
                values[f"{stage}_child_{mem}_mib"] = sizes[1]
    activations = [r for r in doc["stats"] if r["phase"] == "activated"]
    if len(activations) != doc["generation"] or len(
        {s["processes"][1]["start"] for s in activations}
    ) != len(activations):
        raise ValueError("did not observe distinct renderers")
    if activations:
        values["swap_observed_ms"] = median(r["duration_ms"] for r in activations)
    if doc["errors"] or doc["panics"] or doc["invalid"]:
        raise ValueError("trial includes errors or missing display data")
    return values


def summarize(dirs):
    comparisons = defaultdict(list)
    conditions = set()
    launches = set()
    failures = []
    for folder in dirs:
        if not folder.is_dir():
            raise ValueError("missing trial folder")
        for path in sorted(folder.glob("*.json")):
            match = re.fullmatch(
                r"(measure|rejected|incomplete)-(paced|burst)-(direct|split|swaps|delayed)-(\d+)\.json",
                path.name,
            )
            if not match:
                continue
            outcome, schedule, mode, pid = match.groups()
            doc = json.loads(path.read_bytes())
            if outcome != "measure":
                shown = {r.get("value") for r in doc["frames"] if r.get("status") == 0}
                failures.append(
                    {
                        "path": path.name,
                        "schedule": schedule,
                        "outcome": outcome,
                        "native_down": sum(k == "down" for k, _ in doc["events"]),
                        "echoes_written": len(doc["producer"]),
                        "unobserved": [
                            row[0] for row in doc["producer"] if row[0] not in shown
                        ],
                    }
                )
                continue
            if schedule != doc["schedule"] or mode != doc["mode"]:
                raise ValueError("inconsistent fixture name")
            conditions.add(
                (
                    doc["host"],
                    doc["build"],
                    doc["fingerprint"],
                    tuple(
                        sorted(
                            tuple(sorted((k, v) for k, v in r.items() if k != "id"))
                            for r in doc["geometry"]
                        )
                    ),
                )
            )
            owners = {
                (snapshot["processes"][0]["pid"], snapshot["processes"][0]["start"])
                for snapshot in doc["stats"]
            }
            if len(owners) != 1 or doc["stats"][0]["processes"][0]["pid"] != int(pid):
                raise ValueError("inconsistent owner identity inside the trial")
            owner = owners.pop()
            if owner in launches:
                raise ValueError("duplicate launch sample")
            launches.add(owner)
            comparisons[schedule].append((owner[1], mode, trial_metrics(doc)))
    if len(conditions) != 1:
        raise ValueError("missing or unmatched conditions")
    host, build, fingerprint, geo = conditions.pop()
    result = {
        "host": host,
        "build": build,
        "fingerprint": fingerprint,
        "geometry": [dict(row) for row in geo],
        "rejected": failures,
    }
    for schedule, trials in comparisons.items():
        grouped = defaultdict(lambda: defaultdict(list))
        ordered = sorted(trials, key=lambda row: row[0])
        if len({row[0] for row in ordered}) != len(ordered):
            raise ValueError("indeterminate trial order")
        for _, mode, trial in ordered:
            for name, score in trial.items():
                grouped[mode][name].append(score)
        result[schedule] = {
            "order": [m for _, m, _ in ordered],
            "trials": {
                mode: {k: distribution(v) for k, v in series.items()}
                for mode, series in grouped.items()
            },
        }
    return result


def require_paired(result):
    if any(item["schedule"] == "paced" for item in result["rejected"]):
        raise SystemExit("paced trials include rejected or incomplete samples")
    modes = ("direct", "split", "swaps", "delayed")
    order = result.get("paced", {}).get("order", [])
    rounds = [order[i : i + len(modes)] for i in range(0, len(order), len(modes))]
    if len(rounds) < 5:
        raise SystemExit("insufficient repeated trials")
    if not all(set(r) == set(modes) for r in rounds):
        raise SystemExit("each round must cover all four modes exactly once")
    # For an odd number of rounds the two orders can differ by one.
    for a, b in combinations(modes, 2):
        leads = sum(r.index(a) < r.index(b) for r in rounds)
        if abs(leads - (len(rounds) - leads)) > 1:
            raise SystemExit(f"unbalanced order for {a} and {b}")
    trials = result["paced"]["trials"]
    if trials["delayed"]["echo_ms"]["min"] <= trials["split"]["echo_ms"]["max"]:
        raise SystemExit("the delayed producer did not separate from baseline")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("folders", type=Path, nargs="+")
    p.add_argument("--require-paired", action="store_true")
    p.add_argument("--output", type=Path)
    args = p.parse_args()
    result = summarize(args.folders)
    document = json.dumps(result, sort_keys=True, indent=2)
    if args.output:
        with args.output.open("x") as output:
            print(document, file=output)
    else:
        print(document)
    if args.require_paired:
        require_paired(result)
        if args.output:
            print(
                "PASS distinct paired trials with balanced order and delayed producer control"
            )


if __name__ == "__main__":
    main()
