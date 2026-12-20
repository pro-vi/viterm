"""Measure synthetic, window-specific echoes. Numbers are guest observations."""

import json
import os
import re
import shutil
import statistics
import subprocess
import time
from pathlib import Path
from types import SimpleNamespace

from native import point, visible_origin
from probe import (
    check,
    endpoint,
    final_answer,
    request_for,
    stop,
    wait_for,
    worker_children,
)

HERE = Path(__file__).resolve().parent
KEY_COUNT = 24
SCROLL_COUNT = 36
GENERATIONS = {"direct": 0, "split": 1, "swaps": 5, "delayed": 1, "uptime": 1}


def instrument(root):
    meter = root / "meter"
    if os.getenv("CHECK_METER"):
        shutil.copy2(os.environ["CHECK_METER"], meter)
    else:
        frameworks = [
            "Cocoa",
            "AVFoundation",
            "CoreGraphics",
            "CoreMedia",
            "CoreVideo",
            "ScreenCaptureKit",
        ]
        flags = [arg for f in frameworks for arg in ["-framework", f]]
        subprocess.run(
            [
                "/usr/bin/clang",
                "-mmacosx-version-min=15.0",
                "-fobjc-arc",
                *flags,
                HERE / "meter.m",
                "-o",
                meter,
            ],
            timeout=60,
            check=True,
        )
    return meter


def samples(log):
    raw = log.read_text(errors="replace")
    keys = [
        (kind, int(t))
        for kind, t in re.findall(
            r"native-input [0-9]+ (down|repeat|up|scroll) ([0-9]+)", raw
        )
    ]
    accepted = [
        list(map(int, r.split()))
        for r in re.findall(r"accepted-frame ((?:[0-9]+ ){10}[01])", raw)
    ]
    perf = [
        r.strip()
        for r in raw.splitlines()
        if r.startswith(
            (
                "Key(gui.key_to_paint)",
                "Key(gui.renderer.",
                "Key(gui.paint.impl)",
                "Key(gui.event.RawKeyEvent)",
                "Key(gui.event.KeyEvent)",
                "STATS ",
            )
        )
    ]
    return keys, accepted, perf, raw.count("ERROR"), raw.count("panicked")


def read_frames(file):
    text = file.read_bytes()
    return [json.loads(line) for line in text.split(b"\n")[:-1] if line]


def cursor_motion_rows(frames, key_time, bounds):
    """Track the glow outside the typed glyph and its cursor block."""
    left, top, right, bottom = bounds
    width = next(frame["width"] for frame in frames if "width" in frame)
    ref_start, ref_end = width - 1 - right, width - left
    if left < ref_end and right >= ref_start:
        return set()
    height = bottom - top + 1
    adjacent = set(range(top - height, top)) | set(range(bottom + 1, bottom + height + 1))
    changed = {}
    restored = set()
    for frame in frames:
        stamp = frame.get("display", 0)
        if stamp < key_time or frame.get("initial"):
            continue
        # An opacity change can skip opaque pixels. Require a quiet patch
        # opposite the echo before counting repeated changes above or below it.
        if any(
            row in adjacent and start < ref_end and end > ref_start
            for row, start, end in frame["spans"]
        ):
            continue
        for row, start, end in frame["spans"]:
            if row not in adjacent:
                continue
            for column in range(max(start, left), min(end, right + 1)):
                if changed.setdefault((row, column), stamp) < stamp:
                    restored.add(row)
    return restored


def check_cursor_motion(s, gui):
    wid, geometry = visible_origin(s)
    timeline = s.root / "motion.jsonl"
    log = s.root / "events"
    with timeline.open("wb") as out:
        watch = subprocess.Popen(
            [instrument(s.root), "motion", str(s.pid), gui, wid],
            stdin=subprocess.PIPE,
            stdout=out,
        )
    try:
        def ready():
            check(watch.poll() is None, "motion observer stopped")
            return any(v.get("initial") for v in read_frames(timeline))

        wait_for(ready, "no initial cursor image", 12)

        def stable():
            image = s.snapshot("cursor-reference")
            time.sleep(0.40)
            return image if not any(s.pixels(image, "cursor-reference-opened")) else None

        before = wait_for(stable, "cursor reference did not settle")
        start = len(samples(log)[0])
        s.press(16)
        # The stream spans the effect. Separate screenshots can both
        # arrive after its last frame, even if taken only 300 ms apart.
        time.sleep(2.05)
        idle = s.snapshot("lantern-settled")
        time.sleep(0.4)
        check(not any(s.pixels(idle, "lantern-idle-control")), "cursor effect did not stop")
        check(before[0] == idle[0] and idle[0]["front"] and idle[0]["windows"][wid] == geometry,
              "window changed during cursor input")
        check(before[1].keys() == idle[1].keys(), "changed visible windows")
        for key, source in before[1].items():
            if key != wid:
                check(not s.observe(source, idle[1][key])["changed"], "peer changed on key")
        echo = s.observe(before[1][wid], idle[1][wid])
        check(echo["changed"], "new character did not reach the display")
        native = [t for kind, t in samples(log)[0][start:] if kind == "down"]
        check(len(native) == 1, "ambiguous cursor input")
        frames = read_frames(timeline)
        size = next(r for r in frames if "width" in r)
        check(size["width"] * size["height"] == echo["pixels"], "wrong frame extent")
        restored = cursor_motion_rows(frames, native[0], echo["bounds"])
        print("operation cursor", echo["bounds"], "restored rows", len(restored), flush=True)
        if os.getenv("CHECK_OBSERVATIONS"):
            evidence = Path(os.environ["CHECK_OBSERVATIONS"]) / "motion.json"
            evidence.write_text(json.dumps({"key_time": native[0], "bounds": echo["bounds"], "frames": frames}))
        check(restored, "cursor effect did not advance")
    finally:
        watch.stdin.close()
        try:
            check(watch.wait(8) == 0, "could not finish motion observation")
        except subprocess.TimeoutExpired:
            watch.kill()
            watch.wait()
            raise


def analyze(rows, native, nkeys, nscroll):
    scale = next(x["ns_per_tick"] for x in rows if "ns_per_tick" in x)
    arrivals = [v for kind, v in native if kind == "down"]
    check(
        len(arrivals) == nkeys
        and sum(kind == "up" for kind, _ in native) == nkeys
        and not any(kind == "repeat" for kind, _ in native),
        "unpaired native input",
    )
    scrolling = [v for kind, v in native if kind == "scroll"]
    check(len(scrolling) == nscroll, "unconfirmed scroll event count")
    changes = []
    complete = 0
    invalid = 0
    previous = -1
    for row in rows:
        if row.get("status") != 0:
            continue
        complete += 1
        if row["value"] < 0:
            invalid += 1
            continue
        check(
            row["display"] > 0 and row["display"] <= row["seen"],
            "absent or inconsistent window server timestamp",
        )
        if row["value"] != previous:
            changes.append((row["value"], row["display"]))
            previous = row["value"]
    print(
        "display changes",
        changes[:3],
        changes[-3:],
        "sample count",
        complete,
        "invalid",
        invalid,
        flush=True,
    )
    # The first sample can be SCFrameStatusStarted. Never count it as an
    # echo. A skipped, repeated, blank or reordered marker is a failed trial.
    echoes = [(v, t) for v, t in changes if v < 1600 and v != 0]
    check(invalid == 0, "undecodable frame")
    check(
        [v for v, t in echoes] == list(range(1, nkeys + 1)),
        "missed, duplicated or stale visible echo",
    )
    for v, t in changes:
        if v == 0:
            check(t <= echoes[0][1], "marker reset after input")
    delays = [(t - s) * scale / 1e6 for (_, t), s in zip(echoes, arrivals)]
    check(min(delays) >= 0, "echo preceded native event")
    scroll = [(v, t) for v, t in changes if v >= 1600]
    check(len(scroll) > 1 and scroll[0][1] >= scrolling[0], "scroll not observed")
    check(
        all(scroll[i][0] < scroll[i - 1][0] for i in range(1, len(scroll))),
        "scroll reversed",
    )
    intervals = [
        (scroll[i][1] - scroll[i - 1][1]) * scale / 1e6 for i in range(1, len(scroll))
    ]
    check(min(intervals) > 0, "non-monotonic scroll timestamps")
    return {
        "echo_ms": delays,
        "scroll_intervals_ms": intervals,
        "scroll_markers": [v for v, t in scroll],
        "scroll_first_ms": (scroll[0][1] - scrolling[0]) * scale / 1e6,
        "scroll_tail_ms": (scroll[-1][1] - scrolling[-1]) * scale / 1e6,
        "complete": complete,
        "invalid": invalid,
    }


def measure(root, app, gui, observe, first, clients, mode):
    check(os.getenv("CHECKS_VM") == "1", "guest only")
    meter = instrument(root)
    pid = app.pid
    ui = SimpleNamespace(root=root, pid=pid, observe=observe)
    log = root / "events"
    timeline = root / "samples"
    pair = root / "pair.json"
    schedule = "paced" if mode.startswith("paced-") else "burst"
    mode = mode.removeprefix("paced-")
    count = KEY_COUNT
    nscroll = SCROLL_COUNT
    state = first
    snapshots = []
    size_log = []

    def pair_ready():
        if not pair.exists():
            return False
        data = json.loads(pair.read_bytes())
        if not size_log or size_log[-1] != data:
            print("geometry", data, flush=True)
            size_log.append(data)
        return (
            data
            if (
                len(data) == 2
                and sum(p["focused"] for p in data) == 1
                and len({p["dpi"] for p in data}) == 2
                and all(
                    p["shader"]
                    and p["fps"] == 60
                    and p["opacity"] < 1
                    and p["cell"] < 1
                    for p in data
                )
            )
            else None
        )

    wait_for(
        pair_ready, "missing focused/inactive pair with shader and different scales", 12
    )
    time.sleep(0.9)
    data = pair_ready()
    check(data, "geometry changed before test")
    (root / "configured").touch()
    wait_for(lambda: len(list(root.glob("history.*"))) == 2, "missing scrollback")
    time.sleep(1.3)
    active = next(d for d in data if d["focused"])
    wid, frame = visible_origin(ui)

    def stats(name):
        procs = [pid] + ([state["renderer_pid"]] if state.get("renderer_pid") else [])
        values = [
            json.loads(
                subprocess.check_output([meter, "usage", str(p), gui], timeout=4)
            )
            for p in procs
        ]
        snapshots.append({"phase": name, "processes": values})
        return values

    def swap():
        nonlocal state
        req = request_for(state)
        t = time.monotonic()
        endpoint(pid, "update", **req)
        updated = wait_for(lambda: final_answer(pid, req), "no update result")
        check(
            updated["status"] == "committed"
            and updated["generation"] == state["generation"] + 1,
            "failed activation",
        )
        state = updated
        wait_for(
            lambda: worker_children(pid, gui) == [state["renderer_pid"]],
            "worker accumulation",
            7,
        )
        stats("activated")
        snapshots[-1]["duration_ms"] = (time.monotonic() - t) * 1e3

    stats("embedded")
    for _ in range(GENERATIONS[mode]):
        swap()
    check(
        clients() == [pid] and visible_origin(ui) == (wid, frame),
        "replaced host or window",
    )
    # Idle observations are outside the stream capture interval.
    time.sleep(2.5)
    stats("rest")
    time.sleep(4)
    stats("awake")
    if mode == "uptime":
        # Sample a continuously changing pair without a camera and without
        # creating fresh processes in the application. Measure actual
        # accepted frames, process births and deaths, not invalidations.
        owner = state["renderer_pid"]
        source = root / "animate"
        source.touch()
        observed = []
        try:
            for i in range(14):
                time.sleep(7)
                _, accepted, _, errors, panics = samples(log)
                check(
                    not errors and not panics and accepted,
                    "failed under sustained output",
                )
                check(worker_children(pid, gui) == [owner], "renderer count changed")
                readings = stats("running")
                n = len(accepted)
                check(
                    n > (observed[-1]["frames"] if observed else 2), "no frame progress"
                )
                high = max(row[9] for row in accepted)
                check(
                    high <= 2 * state["views"],
                    "surface count exceeded two live batches",
                )
                sizes = [round(p["footprint"] / 1048576, 2) for p in readings]
                observed.append({"frames": n, "surfaces": high, "mib": sizes})
                print("steady sample", n, high, sizes, flush=True)
        finally:
            source.unlink(missing_ok=True)
        wait_for(
            lambda: len(list(root.glob("done.*"))) == 2, "no final producer marker", 12
        )
        time.sleep(3)
        stats("settled")
        check(
            clients() == [pid] and visible_origin(ui) == (wid, frame), "lost idle owner"
        )
        check(
            all(p.stat().st_size == 0 for p in root.glob("input.*")),
            "unsolicited input",
        )
        report = {
            "mode": mode,
            "observed": observed,
            "stats": snapshots,
            "build": state["engine_build"],
            "inputs": [int(p.read_text()) for p in root.glob("done.*")],
            "geometry": data,
        }
        if "CHECK_OBSERVATIONS" in os.environ:
            dest = Path(os.environ["CHECK_OBSERVATIONS"]) / f"uptime-{pid}.json"
            with dest.open("x") as f:
                json.dump(report, f)
        print("PASS renderer residency", observed[-1], "writes", report["inputs"])
        return
    p = None
    stopped = False

    def readings():
        check(p.poll() is None, "capture stopped " + str(p.returncode))
        return read_frames(timeline)

    try:
        with timeline.open("wb") as output:
            p = subprocess.Popen(
                [
                    meter,
                    "watch",
                    str(pid),
                    gui,
                    wid,
                    str(active["cols"]),
                    str(active["rows"]),
                ],
                stdin=subprocess.PIPE,
                stdout=output,
                stderr=subprocess.DEVNULL,
            )
        wait_for(
            lambda: any(r.get("value") == 0 for r in readings()),
            "zero marker not visible",
            9,
        )
        # Use the same actual foreground dispatch as the repeat and drag test.
        stats("typing")
        # In the paced trials the next key waits for evidence of the last
        # displayed echo. The independent burst trial still sends six keys
        # without waiting and still fails on any missing numbered image.
        batch = 1 if schedule == "paced" else 6
        for start in range(0, count, batch):
            subprocess.run(
                [root / "observe", "front-keys", str(pid), *(["7/1", "7/0"] * batch)],
                timeout=12,
                check=True,
            )
            wait_for(
                lambda start=start: any(
                    f.get("value") == start + batch and f.get("status") == 0
                    for f in readings()
                ),
                "echo batch did not arrive",
                7,
            )
        stats("typed")
        check(
            sorted(f.read_bytes() for f in root.glob("input.*")) == [b"", b"x" * count],
            "incorrect terminal bytes",
        )
        point(ui, wid, "move", frame["width"] * 0.53, frame["height"] * 0.57)
        time.sleep(0.35)
        stats("scrolling")
        subprocess.run(
            [meter, "scroll", str(pid), gui, wid, str(nscroll), "38"],
            timeout=15,
            check=True,
        )
        time.sleep(0.6)
        stats("scrolled")
        check(visible_origin(ui) == (wid, frame), "unexpected display change")
        p.stdin.close()
        check(p.wait(6) == 0, "capture error")
        stopped = True
    finally:
        if p and p.poll() is None:
            stop(p)
        if timeline.exists():
            rows = read_frames(timeline)
            print("display sample", rows[:3], rows[-2:], flush=True)
        native, accepted, perf, errors, panics = samples(log)
        if not stopped:
            producer = [
                list(map(int, r.split()))
                for f in root.glob("producer.*")
                for r in f.read_text().splitlines()
            ]
            sizes = sorted(
                (f.stat().st_size, f.read_bytes().count(b"x"))
                for f in root.glob("input.*")
            )
            print(
                "failed input observations",
                {
                    k: sum(z[0] == k for z in native)
                    for k in ["down", "up", "repeat", "scroll"]
                },
                "producer",
                len(producer),
                "terminal count",
                sizes,
                flush=True,
            )
            for prefix in ("RawKeyEvent", "KeyEvent"):
                counts = [
                    s.split()[-2]
                    for s in perf
                    if s.startswith("Key(gui.event." + prefix + ")")
                ]
                print("dispatch totals", prefix, counts[-2:], flush=True)
            if "CHECK_OBSERVATIONS" in os.environ and timeline.exists():
                dest = (
                    Path(os.environ["CHECK_OBSERVATIONS"])
                    / f"incomplete-{schedule}-{mode}-{pid}.json"
                )
                with dest.open("x") as f:
                    json.dump(
                        {
                            "frames": rows,
                            "events": native,
                            "accepted": accepted,
                            "producer": producer,
                            "sizes": sizes,
                            "stats": snapshots,
                            "tables": perf,
                            "host": first["host_build"],
                            "geometry": data,
                        },
                        f,
                    )
        print(
            "dispatch",
            len(native),
            "accepted",
            len(accepted),
            "errors",
            errors,
            "panics",
            panics,
            flush=True,
        )
    check(not errors and not panics, "render or capture error")
    check(bool(accepted) == (mode != "direct"), "no presentation measurements")
    producer = [
        list(map(int, line.split()))
        for f in root.glob("producer.*")
        for line in f.read_text().splitlines()
    ]
    check(
        [line[0] for line in producer] == list(range(1, count + 1)),
        "producer lost or repeated an input",
    )
    try:
        summary = analyze(rows, native, count, nscroll)
        markers = summary["scroll_markers"]
        check(
            markers[-1] == 2001 - active["rows"] - nscroll,
            "wrong final scroll position",
        )
        check(
            all(2001 - active["rows"] > v >= markers[-1] for v in markers),
            "scroll advanced beyond available data",
        )
        measured = [s for k, s in native if k == "down"]
        indices = [r["value"] for r in rows if r.get("status") == 0]
        check(all(i in indices for i in range(1, count + 1)), "missing display sample")
        times = {
            i: next(
                r["display"]
                for r in rows
                if r.get("value") == i and r.get("status") == 0
            )
            for i in range(1, count + 1)
        }
        scale = snapshots[0]["processes"][0]["ns_per_tick"] / 1e6
        check(
            all(
                measured[i - 1] <= start <= begin <= times[i]
                for i, _, start, begin, _ in producer
            ),
            "timestamps not comparable",
        )
        summary["ingress_ms"] = [
            (start - measured[i - 1]) * scale for i, _, start, _, _ in producer
        ]
        summary["producer_ms"] = [
            (begin - start) * scale for _, _, start, begin, _ in producer
        ]
        summary["display_ms"] = [
            (times[i] - begin) * scale for i, _, _, begin, _ in producer
        ]
    except Exception:
        if "CHECK_OBSERVATIONS" in os.environ:
            dest = (
                Path(os.environ["CHECK_OBSERVATIONS"])
                / f"rejected-{schedule}-{mode}-{pid}.json"
            )
            with dest.open("x") as f:
                json.dump(
                    {
                        "frames": rows,
                        "events": native,
                        "accepted": accepted,
                        "producer": producer,
                        "stats": snapshots,
                        "tables": perf,
                        "host": first["host_build"],
                        "geometry": data,
                    },
                    f,
                )
        raise
    check(
        any(r.startswith("Key(gui.key_to_paint)") for r in perf),
        "original paint timer not observed",
    )
    check(
        clients() == [pid]
        and endpoint(pid, "inspect")["generation"] == state["generation"],
        "lost active renderer",
    )
    check(
        sorted(f.read_bytes() for f in root.glob("input.*")) == [b"", b"x" * count],
        "extra input on scroll",
    )
    targets = re.findall(r"renderer-target ([01])\b", log.read_text(errors="replace"))
    report = dict(
        allocations=targets.count("0") if targets else None,
        reuses=targets.count("1") if targets else None,
        schedule=schedule,
        producer=producer,
        mode=mode,
        geometry=data,
        host=first["host_build"],
        build=state["engine_build"],
        fingerprint=state["engine_fingerprint"],
        generation=state["generation"],
        frames=rows,
        events=native,
        accepted=accepted,
        stats=snapshots,
        tables=perf,
        errors=errors,
        panics=panics,
        **summary,
    )
    if "CHECK_OBSERVATIONS" in os.environ:
        dest = (
            Path(os.environ["CHECK_OBSERVATIONS"])
            / f"measure-{schedule}-{mode}-{pid}.json"
        )
        with dest.open("x") as f:
            json.dump(report, f)
    print(
        "PASS",
        mode,
        "echo median",
        round(statistics.median(summary["echo_ms"]), 2),
        "scroll intervals",
        len(summary["scroll_intervals_ms"]),
        "worker swaps",
        state["generation"],
        flush=True,
    )
