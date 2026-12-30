"""Record one continuous guest window across activation and matched actions."""

import ctypes
import json
import os
import shutil
import subprocess
import time
from pathlib import Path


def prompt(home, inputs):
    # One disposable PTY. All text and paths are synthetic.
    end = time.monotonic() + 45
    while not (home / "show-sample").is_file():
        if time.monotonic() >= end:
            return
        time.sleep(0.08)
    for n in range(120):
        os.write(1, f"  {n:03d}  Changes to the sample workspace\r\n".encode())

    def draw():
        text = (
            "\033[2J\033[H\r\n"
            "  \033[38;2;120;225;211mViTerm\033[0m   ~/workspace/terminal\r\n\r\n"
            "  $ ls src\r\n\r\n"
            "    engine.rs\r\n"
            "    window_host.rs\r\n"
            "    layout.rs\r\n"
            "    renderer.rs\r\n\r\n"
            "  $ grep -n 'draw' src/layout.rs\r\n"
            "    104   fn draw_row(widths: &[f32])\r\n"
            "    189   fn draw_title(label: &str)\r\n\r\n"
            "  \033[38;2;120;225;211m$\033[0m "
        )
        os.write(1, text.encode())

    draw()
    (home / ("prompt-" + str(os.getpid()))).touch()
    while True:
        data = os.read(0, 256)
        if not data:
            return
        inputs.write(data)
        if data == b"\x1b":
            draw()
        else:
            os.write(1, data)


def record(root, app, gui, observe, initial, clients):
    from interactions import Session
    from measure import instrument, read_frames
    from native import point, visible_origin
    from probe import check, endpoint, stop, wait_for

    check(os.environ.get("CHECKS_VM") == "1", "not a guest")
    dest = Path(os.environ["CHECK_OBSERVATIONS"])
    meter = instrument(root)
    meta = root / "movie.jsonl"
    movie = root / "terminal.mp4"
    s = Session(root, app, observe, initial)
    wid, w = visible_origin(s)
    tick = ctypes.CDLL(None).mach_absolute_time
    tick.restype = ctypes.c_uint64
    (root / "show-sample").touch()
    wait_for(
        lambda: len(list(root.glob("prompt-*"))) == 2, "expected two synthetic PTYs"
    )
    size = root / "focused-size"
    try:
        wait_for(
            lambda: size.is_file() and json.loads(size.read_bytes()).get("sample"),
            "no sample rows",
            12,
        )
    finally:
        print(
            "geometry witness",
            json.loads(size.read_bytes()) if size.is_file() else None,
            flush=True,
        )
    time.sleep(0.4)
    grid = json.loads(size.read_bytes())
    dx, dy = w["width"] / grid["cols"], w["height"] / grid["rows"]
    check(grid["rows"] >= 16, "sample is clipped")
    point(s, wid, "move", 34 * dx, 10 * dy)
    events = []
    measurements = []
    snapshots = []

    def event(name):
        events.append([name, tick()])

    def photo(name):
        state, pics = s.snapshot(name)
        check(state["windows"][wid] == w, "recorded view changed")
        src = pics[wid]
        target = dest / (name + ".png")
        shutil.copyfile(src, target)
        snapshots.append({"name": target.name, "captured": time.time(), "tick": tick()})
        return src

    def send(*parts):
        subprocess.run(
            [root / "observe", "front-keys", str(s.pid), *parts], timeout=10, check=True
        )

    def typed():
        return sorted(f.read_bytes() for f in root.glob("input.*"))

    def copied():
        subprocess.run(["/usr/bin/pbcopy"], input=b"pending", timeout=4, check=True)
        send("8/1/1048576", "8/0/1048576", "55/0")
        wait_for(
            lambda: (
                subprocess.check_output(["/usr/bin/pbpaste"], timeout=3)
                == b"window_host.rs"
            ),
            "selection bytes changed",
            5,
        )

    def actions(label, target):
        event(label + "-type")
        send(
            *(
                cmd
                for code in (37, 0, 16, 31, 32, 17)
                for cmd in (f"{code}/1", f"{code}/0")
            )
        )
        wait_for(lambda: typed() == [b"", target], "key sequence did not arrive", 7)
        time.sleep(0.4)
        entered = photo(label + "-typed")
        event(label + "-scroll")
        subprocess.run(
            [meter, "scroll", str(s.pid), gui, wid, "8", "55"], timeout=10, check=True
        )
        time.sleep(0.4)
        check(
            observe(entered, photo(label + "-up"))["changed"] > 0,
            "scroll was not visible",
        )
        send("11/1/393216", "11/0/393216", "56/0", "59/0")
        time.sleep(0.4)
        check(
            observe(entered, photo(label + "-bottom"))["changed"] == 0,
            "did not return to the same viewport",
        )
        event(label + "-select")
        start, end = 4.2 * dx, (4.2 + len("window_host.rs")) * dx
        # The file is eight display rows above the prompt.
        line = json.loads(size.read_bytes())["prompt"] - 8
        print("target row", line, flush=True)
        y = (line + 0.5) * dy
        point(s, wid, "move", start, y)
        point(s, wid, "down", start, y)
        try:
            for step in range(1, 11):
                point(s, wid, "drag", start + (end - start) * step / 10, y)
                time.sleep(0.024)
        finally:
            point(s, wid, "up", end, y)
        time.sleep(0.32)
        event(label + "-copy")
        selected = photo(label + "-selected")
        copied()
        check(observe(entered, selected)["changed"] > 0, "no visible selection")
        measurements.append({"phase": label, "selection_verified": True})
        time.sleep(0.6)
        return selected

    def started():
        check(camera.poll() is None, "movie recorder failed " + str(camera.returncode))
        marks = read_frames(meta)
        return any("recording" in m for m in marks) and any("width" in m for m in marks)

    with meta.open("wb") as out:
        camera = subprocess.Popen(
            [meter, "record", str(s.pid), gui, wid, movie.name],
            cwd=root,
            stdin=subprocess.PIPE,
            stdout=out,
            stderr=subprocess.DEVNULL,
        )
    try:
        wait_for(started, "no verified window recording", 15)
        event("initial")
        photo("initial")
        time.sleep(0.6)
        before = actions("before", b"layout")
        event("request")
        s.switch("held-selection")
        event("committed")
        after = photo("immediate")
        check(observe(before, after)["changed"] == 0, "selected display changed")
        copied()
        time.sleep(0.8)
        event("reset")
        send("53/1", "53/0")
        wait_for(lambda: typed() == [b"", b"layout\x1b"], "fixture reset failed", 6)
        time.sleep(0.4)
        after_selection = actions("after", b"layout\x1blayout")
        check(
            observe(before, after_selection)["changed"] == 0,
            "different outcome after handoff",
        )
        event("end")
        time.sleep(0.75)
        camera.stdin.close()
        check(camera.wait(20) == 0 and movie.stat().st_size > 0, "incomplete movie")
    finally:
        if camera.poll() is None:
            stop(camera)
        stamps = read_frames(meta)
        print("recording markers", stamps, flush=True)
    check(clients() == [s.pid], "the owner was replaced")
    active = endpoint(s.pid, "inspect")
    check(
        active["generation"] == s.current["generation"] and active["generation"] > 0,
        "not the chosen engine",
    )
    first = next(m["recording"] for m in stamps if "recording" in m)
    factor = next(m["ns_per_tick"] for m in stamps if "ns_per_tick" in m) * 1e-9
    shutil.copyfile(movie, dest / movie.name)
    report = {
        "events": [[name, (mark - first) * factor] for name, mark in events],
        "window": int(wid),
        "pid": s.pid,
        "state": w,
        "pictures": snapshots,
        "checks": measurements,
        "stamps": stamps,
        "grid": grid,
        "build": active["host_build"],
        "activated": active["activated_at_ms"],
        "renderer": active["engine_build"],
        "generation": active["generation"],
        "renderer_pid": active["renderer_pid"],
    }
    (dest / "recording.json").write_text(json.dumps(report, indent=2))
    print(
        "PASS recorded matched typing, scroll, selection and copy in the original window"
    )
