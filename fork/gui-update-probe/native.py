"""Real AppKit input on the isolated desktop, including marked text."""

import json
import os
import select
import subprocess
import time

from interactions import Session
from probe import (
    check,
    endpoint,
    final_answer,
    observer_for_pid,
    request_for,
    stop,
    wait_for,
)


def select_keyboard(tool, source=None):
    check(os.getenv("CHECKS_VM") == "1", "input source adjustment outside VM")
    args = [tool, "keyboard"]
    if source:
        check(source in ("us", "abc", "pinyin"), "unknown input source")
        args.append(source)
    return subprocess.check_output(args, timeout=8).decode("ascii").strip()


def visible_origin(s):
    key = (
        subprocess.check_output([s.root / "observe", "front", str(s.pid)], timeout=6)
        .decode()
        .strip()
    )
    state = s.observe(s.pid)
    w = state["windows"][key]
    check(w["visible"] and w["space"] == state["active"], "fixture not frontmost")
    return key, w


def point(s, key, kind, x, y, flags=0):
    subprocess.run(
        [
            s.root / "observe",
            "front-pointer",
            str(s.pid),
            key,
            kind,
            str(x),
            str(y),
            str(flags),
        ],
        timeout=7,
        check=True,
    )


def composition_target(session):
    def marked():
        state, pictures = session.snapshot("identifying")
        if not state["front"] or len(pictures) != 2:
            return None
        targets = {}
        for wid, pic in pictures.items():
            boxes = session.observe("fills", pic)["boxes"]
            colors = [color for color, box in zip(("magenta", "cyan"), boxes[4:]) if box[-1]]
            if len(colors) != 1:
                return None
            targets[wid] = colors[0]
        if len(set(targets.values())) == 2:
            return state, targets

    state, targets = wait_for(marked, "missing distinct pane colors")
    origin, _ = visible_origin(session)
    inputs = {
        marker.read_text(): session.root / ("input" + marker.suffix)
        for marker in session.root.glob("marker.*")
    }
    check(set(inputs) == set(targets.values()), "unidentified terminal inputs")
    original = session.snapshot("unmarked")
    check(original[0] == state and visible_origin(session)[0] == origin, "composition focus changed")
    print("operation composing in window", origin, targets[origin], flush=True)
    return original, origin, inputs[targets[origin]]


def literal_reference(s, original, origin, recipient, name):
    trigger = s.root / (name + recipient.suffix)
    trigger.touch()
    try:
        def visible():
            state, pictures = s.snapshot(name + "-reference")
            check(state == original[0], "reference moved a window")
            if s.observe(original[1][origin], pictures[origin])["changed"]:
                return pictures

        reference = wait_for(visible, "literal output was never displayed")
        check(not any(s.pixels((original[0], reference), name + "-direct")),
              "the reference output changed")
    finally:
        trigger.unlink()
    wait_for(
        lambda: not any(s.pixels(original, name + "-erased-opened")),
        "literal output did not return to the original state",
    )
    return reference


def input_sequence(root, app, observe, first, case):
    s = Session(root, app, observe, first)

    # Process-targeted keyboard events do not deliver autorepeat. Send
    # repeats through the guest's normal input path with focus checked.
    def send(*events):
        subprocess.run(
            [root / "observe", "front-keys", str(s.pid), *events],
            check=True,
            timeout=12,
        )

    recipient = None

    def data():
        return sorted(f.read_bytes() for f in root.glob("input.*"))

    def received(expected):
        wait_for(
            lambda: data() == [b"", expected] and (
                recipient is None or recipient.read_bytes() == expected
            ),
            "terminal did not receive the expected bytes",
            10,
        )

    def begin(reason):
        start = request_for(first)
        ticket = endpoint(app.pid, "update", **start)
        check(ticket["status"] == "waiting", "operation did not start")
        seen = []

        def held():
            result = endpoint(
                app.pid, "query", request=start["request"], instance=start["instance"]
            )
            if not seen or seen[-1] != result["reason"]:
                seen.append(result["reason"])
                print("operation", case, result["status"], result["reason"], flush=True)
            check(
                result["status"] == "waiting"
                and result["generation"] == first["generation"]
                and result["renderer_pid"] == first["renderer_pid"],
                "swap crossed an unfinished input",
            )
            return result["reason"] in reason

        wait_for(held, "operation was not observed by native input monitor", 28)
        time.sleep(0.20)
        check(held(), "pending input lost its guard")
        return start

    def finish(request):
        response = wait_for(
            lambda: final_answer(app.pid, request), "no update after release"
        )
        check(
            response["status"] == "committed"
            and response["generation"] > first["generation"]
            and response["views"] == 2,
            f"no complete frame set after release ({response['reason']})",
        )
        s.current = response

    def press_command(code):
        s.keys(f"{code}/1/1048576", f"{code}/0/1048576", "55/0")

    if case == "drag":
        key, w = visible_origin(s)
        grid = root / "focused-size"
        wait_for(grid.exists, "unknown focused grid")
        g = json.loads(grid.read_bytes())
        dx = w["width"] / g["cols"]
        dy = w["height"] / g["rows"]
        start = (8.2 * dx, 3.5 * dy)
        end = (2.2 * dx, 1.5 * dy)
        print("drag grid", g["cols"], g["rows"], w["width"], w["height"], flush=True)
        control = s.snapshot("drag-start")
        point(s, key, "move", *start)
        point(s, key, "down", *start)
        try:
            button = subprocess.check_output(
                [root / "observe", "button", str(s.pid)], timeout=6
            ).strip()
            check(button == b"1", "AppKit does not see the button held")
            point(s, key, "drag", *end)
            time.sleep(0.3)
            check(
                sum(s.pixels(control, "drag-opened")) > 0,
                "missing live selection before release",
            )
            request = begin({"waiting for a mouse release", "window input in progress"})
        finally:
            point(s, key, "up", *end)
        finish(request)
        check(os.getenv("CHECKS_VM") == "1", "clipboard outside VM")
        target = b"123456\n123456\n123456"

        def copy():
            subprocess.run(["/usr/bin/pbcopy"], input=b"clear", timeout=5, check=True)
            press_command(8)
            wait_for(
                lambda: (
                    subprocess.check_output(["/usr/bin/pbpaste"], timeout=5) == target
                ),
                "reversed rectangular selection copied other bytes",
                9,
            )

        copy()
        s.switch("reverse-block")
        copy()
        received(b"")
    elif case == "hover":
        key, w = visible_origin(s)
        grid = root / "focused-size"
        wait_for(grid.exists, "unknown hover grid")
        dims = json.loads(grid.read_bytes())
        print("preview prerequisites", dims, flush=True)
        check(dims["domain"] and dims["configured"], "preview configuration not active")
        wait_for(
            lambda: json.loads(grid.read_bytes())["available"],
            "missing preview line",
            7,
        )
        dx, dy = w["width"] / dims["cols"], w["height"] / dims["rows"]

        def previews():
            return {p.suffix for p in root.glob("preview.*")}

        def completed():
            return {p.suffix for p in root.glob("closed.*")}

        # key_modifiers requires the device-specific left Option bit too.
        option = 524288 | 0x20
        point(s, key, "move", 7 * dx, 1.5 * dy)
        send(f"58/1/{option}")
        try:
            for step in range(8, 12):
                point(s, key, "move", step * dx, 1.5 * dy, option)
                time.sleep(0.04)
            opened = wait_for(previews, "no preview for synthetic file", 7)
            check(len(opened) == 1, "an operation started duplicate helpers")
            request = begin(
                {"waiting for modifier release", "waiting for a key release"}
            )
            point(s, key, "move", 16 * dx, 1.5 * dy, option)
            time.sleep(0.25)
            check(
                previews() == opened and not completed(),
                "hover was replaced during staging",
            )
        finally:
            send("58/0")
        finish(request)
        wait_for(lambda: completed() == opened, "preview did not close on release", 6)
        s.switch("preview-release")
        check(previews() == completed() == opened, "preview was revived")
        received(b"")
    elif case == "repeat":
        send("7/1")
        try:
            received(b"x")
            request = begin({"waiting for a key release"})
            send("7/1/0/1", "7/1/0/1")
            received(b"xxx")
            check(
                endpoint(app.pid, "inspect")["generation"] == first["generation"],
                "repeat ended the guard",
            )
        finally:
            send("7/0")
        finish(request)
        s.press(16)
        received(b"xxxy")
    elif case == "shortcut-paste":
        check(os.getenv("CHECKS_VM") == "1", "clipboard outside VM")
        target = "贴上".encode()
        subprocess.run(["/usr/bin/pbcopy"], input=target, timeout=5, check=True)
        s.keys("9/1/1048576")
        try:
            received(target)
            request = begin(
                {"waiting for a key release", "waiting for modifier release"}
            )
        finally:
            s.keys("9/0/1048576", "55/0")
        finish(request)
        s.press(16)
        received(target + b"y")
    elif case == "focus-loss":
        visible_origin(s)
        check(
            endpoint(app.pid, "inspect", retirement=True).get("retirement_safe")
            is True,
            "idle window refused retirement before modifier press",
        )
        send("55/1/1048584")
        released = False
        try:
            held_retire = endpoint(app.pid, "inspect", retirement=True)
            blocker = held_retire.get("retirement_blocker")
            check(
                held_retire.get("retirement_safe") is False
                and blocker in (None, {"reason": "waiting for modifier release"}),
                f"held Command did not block retirement ({held_retire})",
            )
            request = begin({"waiting for modifier release"})
            with subprocess.Popen(
                [root / "observe", "hold", str(app.pid)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                bufsize=0,
            ) as other:
                try:
                    check(
                        select.select([other.stdout], [], [], 15)[0]
                        and other.stdout.readline() == b"ready\n",
                        "companion app did not become active",
                    )
                    wait_for(
                        lambda: observer_for_pid(root, other.pid)["front"]
                        and not observe(app.pid)["front"],
                        "focus did not transfer to companion app",
                        10,
                    )
                    subprocess.run(
                        [root / "observe", "front-keys", str(other.pid), "55/0/0"],
                        check=True,
                        timeout=10,
                    )
                    released = True
                    finish(request)
                    after_retire = endpoint(app.pid, "inspect", retirement=True)
                    check(
                        after_retire.get("retirement_safe") is True
                        and after_retire.get("retirement_blocker") is None,
                        f"retirement stayed blocked after focus loss ({after_retire})",
                    )
                    other.stdin.write(b"x")
                    other.stdin.close()
                    check(other.wait(timeout=8) == 0, "companion exit")
                finally:
                    if other.poll() is None:
                        stop(other)
        finally:
            if not released:
                if (
                    subprocess.run(
                        [root / "observe", "front-keys", str(app.pid), "55/0/0"],
                        check=False,
                        timeout=6,
                    ).returncode
                    != 0
                ):
                    s.keys("55/0")
        wait_for(
            lambda: observe(app.pid)["front"],
            "focus did not return from companion app",
            10,
        )
        s.press(16)
        received(b"y")
    elif case in ("dead-key", "pinyin", "pinyin-display"):
        original, origin, recipient = composition_target(s)
        if case == "pinyin-display":
            preedit = literal_reference(s, original, origin, recipient, "preedit")
            reference = literal_reference(s, original, origin, recipient, "literal")
        if case == "dead-key":
            s.keys("14/1/524288", "14/0/524288", "58/0")
        else:
            for code in (45, 34, 4, 0, 31):
                s.press(code)
        time.sleep(0.55)
        print(
            "composition",
            case,
            "pre-commit byte counts",
            [len(v) for v in data()],
            flush=True,
        )
        check(data() == [b"", b""], "composition was already committed")
        shown, marked = s.snapshot("marked-opened")
        check(shown == original[0] and marked.keys() == original[1].keys(), "input views changed")
        changed = [wid for wid, pic in marked.items() if observe(original[1][wid], pic)["changed"]]
        check(changed == [origin], "marked text did not appear only in the focused window")
        if case == "pinyin-display":
            check(
                all(not observe(pic, marked[wid])["changed"] for wid, pic in preedit.items()),
                "marked Pinyin did not match the independently drawn letters",
            )
        request = begin(
            {"native composition or live resize", "window input in progress"}
        )
        if case == "dead-key":
            s.press(14)
            expected = "é".encode()
        else:
            if case == "pinyin-display":
                choosing, pending = s.snapshot("choosing")
                check(
                    choosing == shown
                    and pending.keys() == marked.keys()
                    and all(not observe(pic, pending[wid])["changed"] for wid, pic in marked.items()),
                    "marked text changed while awaiting candidate selection",
                )
                check(data() == [b"", b""], "input reached a pane before selection")
                waiting = endpoint(
                    app.pid, "query", instance=request["instance"], request=request["request"]
                )
                check(
                    waiting["status"] == "waiting"
                    and waiting["generation"] == first["generation"],
                    "update finished before a candidate was selected",
                )
            s.press(49)
            expected = "你好".encode()
        received(expected)
        finish(request)
        received(expected)
        if case == "pinyin-display":
            confirmed, settled = s.snapshot("confirmed")
            check(
                confirmed == choosing and settled.keys() == pending.keys(),
                "composition moved a window",
            )
            changed = [
                wid for wid in pending if observe(pending[wid], settled[wid])["changed"]
            ]
            check(changed == [origin], "composition did not finish in the original window")
            check(
                all(not observe(pic, settled[wid])["changed"] for wid, pic in reference.items()),
                "confirmed Pinyin differs from the direct terminal output",
            )
            check(visible_origin(s)[0] == origin, "composition changed the focused window")
            print("operation pinyin committed in window", changed[0], flush=True)
            s.switch("after-composition")
            received(expected)
            check(not any(s.pixels((confirmed, reference), "literal-after-swap")),
                  "the committed text disappeared on the next update")
    print("PASS input in one view held the entire pair, delivered once", case)


def key_series(root, app, observe, first, case):
    """Compare AppKit arrivals, GUI dispatch and actual PTY input without a camera."""
    import re

    pid = app.pid
    tool = root / "observe"
    log = root / "events"

    def inputs():
        return sorted(f.read_bytes() for f in root.glob("input.*"))

    def report_counts():
        events = log.read_text(errors="replace")
        kinds = re.findall(
            r"native-input \d+ (down|repeat|up|modifiers) [0-9]+", events
        )
        counts = {k: kinds.count(k) for k in ("down", "up", "repeat", "modifiers")}
        for key in ["RawKeyEvent", "KeyEvent", "AdviseDeadKeyStatus"]:
            samples = [
                int(s)
                for s in re.findall(
                    r"^Key\(gui.event." + key + r"\)\s+\S+\s+\S+\s+\S+\s+(\d+) ",
                    events,
                    re.MULTILINE,
                )
            ]
            counts[key] = samples[-1] if samples else 0
        counts["terminal"] = [(len(d), d.count(b"x")) for d in inputs()]
        counts["errors"] = events.count("ERROR")
        counts["source"] = select_keyboard(tool)
        print("key series", case, counts, flush=True)
        return counts

    wait_for(lambda: inputs() == [b"", b""], "test pane not attached")
    if case == "keys-split":
        request = request_for(first)
        endpoint(pid, "update", **request)
        first = wait_for(lambda: final_answer(pid, request), "initial keyboard update")
        check(first["status"] == "committed", "renderer did not activate")
    rounds = 12
    sent = 0
    waiting = None
    for i in range(rounds):
        if case == "keys-split" and i == 4:
            waiting = request_for(first)
            endpoint(pid, "update", **waiting)
        events = ["7/1", "7/0"] * 10
        subprocess.run([tool, "front-keys", str(pid), *events], check=True, timeout=14)
        sent += 10
        try:
            wait_for(
                lambda sent=sent: inputs() == [b"", b"x" * sent],
                "wrong terminal bytes",
                4,
            )
        except RuntimeError:
            report_counts()
            raise
        if waiting and i == 6:
            done = wait_for(
                lambda waiting=waiting: final_answer(pid, waiting),
                "keyboard handoff never settled",
            )
            check(done["status"] == "committed", "keyboard handoff failed")
            first = done
    time.sleep(1.25)
    seen = report_counts()
    if case != "keys-legacy":
        check(
            seen["down"] == seen["up"] == sent and seen["repeat"] == 0,
            "incomplete native dispatch",
        )
    check(inputs() == [b"", b"x" * sent], "additional terminal input")
    print("PASS repeated AppKit keys on a real terminal", case, sent)
