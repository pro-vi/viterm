"""Drive disposable menus and closures on the actual AppKit GUI."""

import json
import os
import re
import shutil
import subprocess
import time
from pathlib import Path

from probe import (
    DEFERRED_INPUT,
    LATER_KEYS,
    MODE_KEYS,
    REGISTRIES,
    SIBLING_MODES,
    capture,
    check,
    endpoint,
    final_answer,
    inputs_by_pane,
    recipient,
    request_for,
    wait_for,
)


class Session:
    def __init__(self, root, app, observe, first):
        self.root, self.app, self.observe = root, app, observe
        self.pid = app.pid
        self.current = first

    def keys(self, *events):
        subprocess.run(
            [self.root / "observe", "keys", str(self.pid), *events],
            check=True,
            timeout=14,
        )

    def press(self, key):
        self.keys(f"{key}/1", f"{key}/0")

    def shortcut(self, key):
        self.keys(f"{key}/1/393216", f"{key}/0/393216", "56/0", "59/0")

    def snapshot(self, label):
        return capture(self.root, self.observe, self.pid, label)

    def pixels(self, initial, label):
        before, files = initial
        after, current = self.snapshot(label)
        check(
            before == after and files.keys() == current.keys(),
            "changed visible windows",
        )
        differences = []
        for wid, pic in files.items():
            result = self.observe(pic, current[wid])
            if result["changed"] and not label.endswith("opened"):
                print(label, wid, result, flush=True)
                destination = os.getenv("CHECK_OBSERVATIONS")
                if destination and os.getenv("CHECKS_VM") == "1":
                    folder = Path(destination)
                    for image in (pic, current[wid]):
                        shutil.copyfile(image, folder / image.name)
            differences.append(result["changed"])
        return differences

    def switch(self, label, *, identical=True):
        if identical:
            # Wait for startup and focus transitions to finish before
            # retaining the comparison frame. Every pixel still counts.
            def ready():
                sample = self.snapshot(label + "-setup")
                time.sleep(0.20)
                changes = self.pixels(sample, label + "-setup-opened")
                print("panel baseline", changes, flush=True)
                return sample if not any(changes) else None

            stable = wait_for(ready, "could not establish a stable comparison frame")
        before = self.snapshot(label + "-before")
        if identical:
            check(
                stable[0] == before[0] and stable[1].keys() == before[1].keys()
                and all(not self.observe(pic, before[1][wid])["changed"] for wid, pic in stable[1].items()),
                "comparison frame changed before the update",
            )
        else:
            time.sleep(0.20)
            print("panel baseline", self.pixels(before, label + "-control"), flush=True)
        request = request_for(self.current)
        start = endpoint(self.pid, "update", **request)
        check(start["status"] == "waiting", "no update started")
        final = wait_for(
            lambda: final_answer(self.pid, request), "no generation receipt"
        )
        print("panel", label, final["status"], final["reason"], flush=True)
        check(
            final["status"] == "committed"
            and final["renderer_pid"] != self.current["renderer_pid"],
            "new image not presented",
        )
        self.current = final
        changed = self.pixels(before, label + "-after")
        print("panel pixel differences", changed, flush=True)
        if identical:
            if any(changed):
                time.sleep(0.6)
                self.pixels(before, label + "-settled")
            check(not any(changed), "panel or highlight changed during update")
        return changed


def dialogs(root, app, observe, case, first):
    s = Session(root, app, observe, first)
    log = root / "dialog-events"

    def events():
        if not log.exists():
            return []
        out = []
        for line in log.read_text().splitlines():
            match = re.fullmatch(r"(\d+) ([a-z-]+)", line)
            check(match, "malformed fixture callback")
            out.append((int(match[1]), match[2]))
        return out

    def expect(version, name):
        wait_for(
            lambda: (version, name) in events(), "missing " + name + " callback", 15
        )

    def choices():
        return [
            (rev, action)
            for rev, action in events()
            if action != "ready" and not action.startswith(("open-", "visible-"))
        ]

    def expect_choices(expected):
        wait_for(lambda: len(choices()) >= len(expected), "action did not complete", 10)
        time.sleep(0.25)
        print("observed", choices(), flush=True)
        check(choices() == expected, "wrong handler, entry, or extra delivery")

    def change_registry(n):
        pending = root / "new-revision"
        pending.write_text(str(n))
        pending.replace(root / "revision")
        expect(n, "ready")
        time.sleep(0.35)

    def open_panel(version, name, code):
        before = s.snapshot("closed-" + name)
        s.shortcut(code)
        expect(version, "visible-" + name)
        wait_for(
            lambda: any(s.pixels(before, "open-" + name)), "overlay never appeared", 9
        )
        time.sleep(0.35)

    try:
        expect(0, "ready")
        open_panel(0, "choose", 1)
        s.press(38)
        time.sleep(0.45)
        if case == "interactions":
            s.switch("duplicate")
        change_registry(1)
        if case == "interactions":
            s.switch("after-reload")
        check(choices() == [], "staging fired a callback")
        s.press(36)
        if case == "callback-collision":
            expect_choices([(1, "wrong")])
            print("PASS reproduced old callback collision with real GUI")
            return
        wanted = [(0, "second")]
        expect_choices(wanted)
        open_panel(1, "choose", 1)
        change_registry(2)
        s.press(53)
        wanted.append((1, "dismiss"))
        expect_choices(wanted)
        open_panel(2, "nested", 45)
        change_registry(3)
        s.press(36)
        wanted.append((2, "nested"))
        expect_choices(wanted)
        time.sleep(0.6)
        s.press(0)
        time.sleep(0.35)
        if case == "interactions":
            s.switch("nested-prompt")
        change_registry(4)
        s.press(11)
        s.press(36)
        wanted.append((2, "edited"))
        expect_choices(wanted)
        open_panel(4, "confirm", 16)
        change_registry(5)
        if case == "interactions":
            s.switch("confirmation")
        s.press(45)
        wanted.append((4, "no"))
        expect_choices(wanted)
        open_panel(5, "confirm", 16)
        change_registry(6)
        s.press(16)
        wanted.append((5, "yes"))
        expect_choices(wanted)
        if case == "interactions":
            s.shortcut(15)
            expect(6, "visible-binding")
            change_registry(7)
            open_panel(6, "supplied", 1)
            s.switch("window-binding")
            s.press(36)
            wanted.append((6, "first"))
            expect_choices(wanted)
        check(
            not any(f.stat().st_size for f in root.glob("input.*")),
            "dialog input reached terminal",
        )
        print(
            "PASS duplicate labels, original callback, cancellation, nested prompt and both confirmation choices"
        )
    except BaseException:
        print("fixture callback history", events()[-24:], flush=True)
        raise


def local_cli(s, *args):
    """Use the exact GUI mirror, which can lag the server's split operation."""
    socket = Path.home() / ".local/share/wezterm" / f"gui-sock-{s.pid}"
    check(os.getenv("CHECKS_VM") == "1" and s.app.poll() is None and socket.is_socket(),
          "missing isolated GUI")
    return subprocess.check_output(
        [s.root / "wezterm", "--skip-config", "cli", "--no-auto-start", *args],
        env=dict(os.environ, WEZTERM_UNIX_SOCKET=str(socket)), timeout=6,
    )


def local_panes(s):
    return json.loads(local_cli(s, "list", "--format", "json"))


def reporting_split(s, active=None):
    panes = local_panes(s)
    marked = [p for p in panes if p["title"] == "Reporting split"]
    if len(marked) != 1:
        return False
    right = marked[0]
    pair = [p for p in panes if p["tab_id"] == right["tab_id"]]
    return (len(pair) == 2 and min(p["left_col"] for p in pair) < right["left_col"]
            and (active is None or right["is_active"] == active))


def panels(root, app, observe, case, first, cli, panes):
    s = Session(root, app, observe, first)

    def events():
        file = root / "panel-actions"
        return file.read_text().splitlines() if file.is_file() else []

    def open_panel(label, code):
        before = s.snapshot(label + "-before-open")
        s.shortcut(code)
        wait_for(
            lambda: any(s.pixels(before, label + "-opened")),
            "no " + label + " panel",
            14,
        )
        time.sleep(0.5)

    if case in DEFERRED_INPUT + REGISTRIES:
        if not observe(s.pid)["front"]:
            # Before sending input or requesting an update, let the guest
            # companion return keyboard focus to this exact process.
            check(os.getenv("CHECKS_VM") == "1", "foreground setup requires the guest")
            handoff = subprocess.run(
                [root / "observe", "hold", str(s.pid)], input=b"x", capture_output=True, timeout=16, check=False
            )
            check(handoff.returncode == 0 and handoff.stdout.strip() == b"ready",
                  "guest companion could not hand back focus")
        wait_for(lambda: observe(s.pid)["front"], "no foreground fixture", 12)
    if case in REGISTRIES:
        if case == "registry-actions":
            s.shortcut(15)
        else:
            open_panel("window-commands", 15)
        name = wait_for(events, "window configuration was not applied", 10)[0]
        check(re.fullmatch(r"user-defined-[0-9]+", name), "missing callback identity")
        expected = [name]

        def recorded(source):
            expected.append(source)
            wait_for(lambda: len(events()) >= len(expected), "no registered callback", 8)
            check(events() == expected, "wrong interpreter or duplicate callback")

        if case == "registry-actions":
            s.shortcut(9)
            recorded("first")
            for label, key in (("picker", 35), ("card", 8), ("palette", 0)):
                open_panel(label, key)
                if label == "palette":
                    for code in (6, 6, 12):
                        s.press(code)
                s.switch(label)
                s.press(36)
                recorded("first")
        else:
            mapping = dict(zip("user-dfin0123456789",
                               (32, 1, 14, 15, 27, 2, 3, 34, 45, 29, 18, 19, 20, 21, 23, 22, 26, 28, 25)))
            for char in name:
                s.press(mapping[char])
            s.switch(case)
            s.press(36)
            recorded("second")
        s.shortcut(1)
        recorded("second")
        check(not inputs_by_pane(root), "a command leaked to a terminal")
        print("PASS original callbacks and current key map after window override", case)
        return
    if case != "quick-select":
        s.press(7)
        active = wait_for(lambda: recipient(root, b"x"), "could not identify the active pane", 6)
    if case == "panels":
        open_panel("palette", 35)
        for code in [6, 6, 12]:
            s.press(code)
        time.sleep(0.6)
        s.switch("palette")
        time.sleep(0.45)
        s.switch("palette-repeat")
        check(not events(), "command fired during staging")
        s.press(36)
        wait_for(
            lambda: events() == ["palette"], "selected command was not delivered", 8
        )
    if case in ("character", "panels"):
        open_panel("character", 5)
        for code in [19, 22, 29, 20]:
            s.press(code)
        time.sleep(0.75)
        s.switch("character")
        check(recipient(root, b"x") == active, "character emitted early")
        s.press(36)
        wait_for(
            lambda: recipient(root, "x☃".encode()) == active, "wrong character recipient", 8
        )
        check(
            events() == (["palette"] if case == "panels" else []), "unexpected command"
        )
        print("PASS exact Unicode input through switch", case)
        return
    if case == "quick-select":
        open_panel("quick", 38)
        s.press(0)
        time.sleep(0.5)
        s.switch("quick-prefix")
        check(not inputs_by_pane(root) and not events(), "partial label fired too early")
        s.press(0)
        wait_for(lambda: events() == ["Choice4"], "wrong quick selection target", 8)
        check(not inputs_by_pane(root), "unexpected quick selection paste")
        print("PASS partial label preserved and original match selected once")
        return
    if case == "debug":
        open_panel("debug", 2)
        s.switch("debug")
        s.press(53)
        time.sleep(0.6)
        s.press(7)
        wait_for(
            lambda: recipient(root, b"xx") == active,
            "debug overlay did not return input to its pane",
            6,
        )
        print("PASS retained debug overlay exited on Escape")
        return

    pane_id = int(active.with_name("pane" + active.suffix).read_text())
    original = next(p for p in panes() if p["pane_id"] == pane_id)
    program = ["--", "/usr/bin/python3", "-B", str(Path(__file__).with_name("pane.py"))]

    if case == "launcher":
        new = int(cli("spawn", "--window-id", str(original["window_id"]), *program))
        wait_for(
            lambda: any(p["pane_id"] == new for p in panes()), "second tab missing", 15
        )
        # A remote CLI spawn does not establish the GUI's active tab.
        time.sleep(1)
        s.shortcut(11)
        time.sleep(0.45)
        s.press(16)

        def active_second_tab():
            pane = next((p for p in root.glob("pane.*") if p.read_text() == str(new)), None)
            if pane:
                target = root / ("input" + pane.suffix)
                if inputs_by_pane(root) == {active: b"x", target: b"y"}:
                    return target

        second_tab = wait_for(active_second_tab, "second tab inactive", 8)
        open_panel("tabs", 17)
        s.press(126)
        time.sleep(0.5)
        s.switch("tab-navigator")
        s.press(36)
        time.sleep(0.6)
        s.press(6)
        wait_for(
            lambda: inputs_by_pane(root) == {active: b"xz", second_tab: b"y"},
            "launcher activated a different tab",
            8,
        )
        print("PASS tab navigator selected the original tab")
        return

    other_tab = None
    if case in ("deferred-tab", "deferred-switch-paste", "deferred-close-dialog",
                "deferred-switch-moved"):
        tab_pane = int(cli("spawn", "--window-id", str(original["window_id"]), *program))

        def opened_tab():
            marker = next((f for f in root.glob("pane.*") if f.read_text() == str(tab_pane)), None)
            if marker:
                return root / ("input" + marker.suffix)

        other_tab = wait_for(opened_tab, "new tab missing", 12)
        wait_for(lambda: len(local_panes(s)) == len(panes()), "GUI did not receive the new tab")
        s.shortcut(29)
    second = int(cli("split-pane", "--pane-id", str(pane_id), "--right", *program, "report-mouse"))

    def current():
        return [p for p in panes() if p["pane_id"] in (second, pane_id)]

    def on_right():
        return any(p["pane_id"] == second and p["is_active"] for p in current())

    def zoomed():
        return any(p["is_zoomed"] for p in current())

    wait_for(lambda: len(current()) == 2, "split not attached", 15)
    time.sleep(0.6)
    if case in DEFERRED_INPUT:
        wait_for(lambda: reporting_split(s), "GUI did not receive the mouse mode and split")
        s.shortcut(4)
        wait_for(
            lambda: any(p["pane_id"] == pane_id and p["is_active"] for p in current())
                and reporting_split(s, False),
            "the left split was not active",
            8,
        )
        s.switch("initial-split")
        if case in ("deferred-confirm-live", "deferred-confirm-lost"):
            s.shortcut(37)
            wait_for(on_right, "missing right split")
            s.switch("before-confirm")
            screen = s.snapshot("still-open")
            s.shortcut(6)
            wait_for(lambda: any(s.pixels(screen, "confirm-opened")), "no split confirmation")
            s.switch("show-confirm")
            s.shortcut(16)
            notice = root / "dialog-events"
            wait_for(lambda: notice.is_file() and "confirm " in notice.read_text(),
                     "no active confirmation notice")
            info = dict(row.split() for row in notice.read_text().splitlines())
            check("split" in info and info["split"] != info["confirm"],
                  "the confirmation reused the terminal")

        if case == "deferred-history":
            s.shortcut(37)
            wait_for(on_right, "reporting pane not selected")
            baseline = s.snapshot("bottom")
            s.shortcut(15)
            wait_for(lambda: any(s.pixels(baseline, "scrolled-opened")), "no scrollback visible")
            s.switch("scrolled")
        delayed_input(s, active, second, case, other_tab, panes, cli)
        return
    s.shortcut(37)
    wait_for(on_right, "second split not active", 15)
    time.sleep(0.75)
    s.shortcut(6)
    wait_for(zoomed, "activation did not zoom", 12)
    open_panel("panes", 1)
    wait_for(lambda: not zoomed(), "pane selector never opened the split", 12)
    time.sleep(0.4)
    s.switch("pane-labels")
    s.press(53)
    wait_for(zoomed, "cancellation did not restore zoom", 12)
    check(on_right(), "cancellation changed active pane")
    open_panel("panes-again", 1)
    wait_for(lambda: not zoomed(), "second pane selector absent", 12)
    s.switch("pane-choice")
    s.press(0)
    wait_for(lambda: zoomed() and not on_right(), "pane label or zoom changed", 14)
    s.press(6)
    wait_for(lambda: active.read_bytes() == b"xz", "wrong selected pane", 8)
    print("PASS pane labels, cancel, original zoom and next typed key")

    from native import point, visible_origin

    s.shortcut(6)
    wait_for(lambda: not zoomed() and not on_right(), "left pane no longer active", 8)
    s.switch("reporting-split")
    key, frame = visible_origin(s)
    for event in ("move", "down", "up"):
        point(s, key, event, frame["width"] * .77, frame["height"] * .46)
    target = next(
        path for path in root.glob("input.*")
        if int(path.with_name("pane" + path.suffix).read_text()) == second
    )
    s.press(16)
    wait_for(lambda: target.read_bytes().endswith(b"y"), "click did not activate right split")
    reports = re.fullmatch(rb"\x1b\[<0;(\d+;\d+)M\x1b\[<0;\1my", target.read_bytes())
    check(reports and active.read_bytes() == b"xz", "incomplete or displaced mouse report")
    check(
        not any(p.stat().st_size for p in root.glob("input.*") if p not in (active, target)),
        "click reached another window",
    )
    print("PASS inactive split received one press and release at the same cell")


def delayed_input(s, left, right_id, case, other_tab, panes, cli):
    """Clicks and terminal writes retain their relative order across native completion."""
    from native import point, visible_origin

    check(os.getenv("CHECKS_VM") == "1", "clipboard outside VM")
    right = next(
        s.root / ("input" + path.suffix)
        for path in s.root.glob("pane.*")
        if path.read_text() == str(right_id)
    )
    later = LATER_KEYS.get(case)
    mode = MODE_KEYS.get(case)
    sibling_mode = SIBLING_MODES.get(case)
    return_left = case == "deferred-overlay-back"
    left_overlay = case == "deferred-overlay-resized"
    if mode or left_overlay or sibling_mode or later:
        (s.root / "observe-reading").touch()

        def open_mode(name):
            s.shortcut(3 if name == "search" else 7)

            def opened():
                for f in s.root.glob("selection.*"):
                    if f.suffix[1:].isdigit() and f.read_text().split()[2] == name:
                        return f

            return wait_for(opened, "missing original key table", 10)

        if mode or sibling_mode or later:
            s.shortcut(37)
            wait_for(lambda: reporting_split(s, True), "missing active right split")
        if sibling_mode:
            right_mode = open_mode(sibling_mode)
            s.shortcut(4)
            wait_for(lambda: right_mode.read_text().split()[2] == "-", "left split not active", 8)
        if later:
            target_id, = (p["pane_id"] for p in local_panes(s) if p["title"] == "Reporting split")
            mode_file = open_mode("search")
            s.shortcut(4)
            wait_for(lambda: mode_file.read_text().split()[2] == "-", "left split not active", 8)
            previous = later
        else:
            previous = "copy" if mode == "search" else "search"
            mode_file = open_mode(previous)
        s.switch("open-overlay")

    key, frame = visible_origin(s)
    x, y = frame["width"] * 0.77, frame["height"] * 0.46
    point(s, key, "move", x, y)

    def edges():
        text = (s.root / "events").read_text(errors="replace")
        return re.findall(r"native-input \d+ (press|release|drag|down|up|repeat) \d+", text)

    # Keyboard shortcuts go to the process, mouse events to the session.
    # Confirm delivery before changing routes and before releasing the hold.
    start = len(edges())
    expected = []

    def received():
        wait_for(lambda: len(edges()) >= start + len(expected), "missing native input", 6)
        check(edges()[start:] == expected, "unexpected native input order")

    def click(column):
        received()
        expected.append("press")
        point(s, key, "down", column, y)
        try:
            received()
        finally:
            point(s, key, "up", column, y)
        expected.append("release")
        received()

    def send(action, code):
        action(code)
        expected.extend(("down", "up"))

    if case in ("split-drag", "split-chord", "split-shift", "split-reporting"):
        send(s.shortcut, 37)
        received()
        wait_for(lambda: any(p["pane_id"] == right_id and p["is_active"] for p in panes())
                 and reporting_split(s, True), "mouse reporting split not active", 14)
        s.switch("reporting-owner")

        delivered = b""

        def drag(end_y, both=False):
            nonlocal delivered
            offset = len(delivered)
            point(s, key, "move", x, y)
            point(s, key, "down", x, y)
            try:
                expected.append("press")
                received()
                wait_for(lambda: right.read_bytes()[offset:].endswith(b"M"), "missing SGR press", 8)
                if case == "split-reporting":
                    wait_for(lambda: any(p["title"] == "Reports off" for p in local_panes(s)),
                             "the GUI did not see mouse reporting stop", 15)
                if both:
                    point(s, key, "right-down", x, y)
                try:
                    if both:
                        expected.append("press")
                        received()
                        wait_for(lambda: right.read_bytes()[offset:].count(b"M") == 2,
                                 "missing second button press", 8)
                    point(s, key, "drag", x, end_y)
                    expected.append("drag")
                    received()
                finally:
                    if both:
                        point(s, key, "right-up", x, end_y)
            finally:
                point(s, key, "up", x, end_y, 131072 if case == "split-shift" else 0)
            buttons = 2 if both else 1
            expected.extend(["release"] * buttons)
            received()
            send(s.press, 16)
            received()
            wait_for(lambda: right.read_bytes().endswith(b"y"), "missing key after drag", 10)
            reports = [b"0M", b"2M", b"2m", b"0m"] if both else [b"0M", b"0m"]
            keys = b"y"
            if case == "split-shift":
                reports = [b"0M", b"4m"]
            elif case == "split-reporting":
                # On re-enabling drag tracking, motion with no button held
                # must remain silent. A missed release produces SGR motion.
                wait_for(lambda: any(p["title"] == "Drags only" for p in local_panes(s)),
                         "the GUI did not see drag tracking resume", 15)
                point(s, key, "move", x - 30, y + 20)
                point(s, key, "move", x + 30, y + 20)
                send(s.press, 6)
                received()
                wait_for(lambda: right.read_bytes().endswith(b"z"), "no key after hover")
                reports, keys = [b"0M"], b"yz"
            data = right.read_bytes()[offset:]
            sequence = b"".join(rb"\x1b\[<" + report[:1] + rb";\d+;\d+" + report[1:]
                                for report in reports)
            check(re.fullmatch(sequence + keys, data),
                  "missing or duplicated application release before the next key")
            delivered += data

        if case == "split-drag":
            drag(y + 20)
        if case == "split-shift":
            drag(y + 20)
        else:
            drag(frame["height"] - 9, both=case == "split-chord")
        s.switch("drag-complete")
        check(inputs_by_pane(s.root) == {left: b"x", right: delivered},
              "unexpected input in the dragged pane or its siblings")
        print("PASS application drag ended in the original split", case)
        return

    def switch_mode():
        if mode == "copy":
            send(s.shortcut, 7)  # Enter copy mode.
            send(s.press, 12)  # q must now close it.
        else:
            send(s.shortcut, 3)  # Enter case-sensitive search.
            s.keys("15/1/262144", "15/0/262144", "59/0")  # Ctrl+R ignores case.
            expected.extend(("down", "up"))
        received()

    def check_mode():
        if mode == "copy":
            wait_for(lambda: mode_file.read_text().split()[2] == "-", "copy mode did not close on q", 7)
        else:
            # Only ignore-case matches SPOT-065 against Spot-065. A second
            # invocation would switch to smart-case, which respects capitals.
            def selected():
                text, _, table, *_ = mode_file.read_text().split()
                return table == "search" and text == "Spot-065"

            wait_for(selected, "search did not change match type", 7)
            check(s.observe(s.pid)["front"], "search lost focus")
            s.keys("8/1/1048576", "8/0/1048576", "55/0")
            wait_for(lambda: subprocess.check_output(["/usr/bin/pbpaste"], timeout=3) == b"Spot-065",
                     "search did not copy the selected match", 7)
            s.press(53)
        s.press(6)
        wait_for(lambda: right.read_bytes() == b"z", "next key missed the original split", 7)
        check(inputs_by_pane(s.root) == {left: b"x", right: b"z"}, "overlay input reached the PTY")
        print("PASS new bindings on the same overlay and next key in the original split", case)

    switch_tab = case == "deferred-switch-moved"
    second_press = left_overlay or switch_tab or case in (
        "deferred-second-stay", "deferred-second-moved", "deferred-second-resized",
    )
    move_split = switch_tab or case in ("deferred-press-moved", "deferred-second-moved")
    resize_split = left_overlay or case in ("deferred-press-resized", "deferred-second-resized")
    check_press = second_press or move_split or resize_split or case == "deferred-press-stay"
    hold = s.root / "wait-for-ack"
    reached = s.root / "ack-held"
    request = request_for(s.current)
    subprocess.run(["/usr/bin/pbcopy"], input=b"p", check=True, timeout=5)
    if mode and case.endswith("-direct"):
        click(x)
        switch_mode()
        check_mode()
        return
    hold.touch()
    try:
        endpoint(s.pid, "update", **request)
        wait_for(reached.is_file, "native completion was not held", 14)
        if second_press or sibling_mode:
            first_x = frame["width"] * 0.25
            point(s, key, "move", first_x, y)
            click(first_x)
            if left_overlay or sibling_mode:
                send(s.shortcut, 7)  # Change modes in the left split.
            elif switch_tab:
                send(s.shortcut, 46)  # Paste and activate another tab.
            else:
                send(s.shortcut, 9)  # SendString leaves focus unchanged.
            received()
            point(s, key, "move", x, y)
        click(x)
        if sibling_mode:
            if return_left:
                send(s.shortcut, 7)
                received()
                point(s, key, "move", first_x, y)
                click(first_x)
            send(s.press, 12)  # q now belongs to the clicked copy overlay.
        elif later:
            send(s.press, 6)  # z is unbound when it arrives.
            received()
            if later == "leader":
                s.keys("0/1/262144", "0/0/262144", "59/0")  # Ctrl+A
                expected.extend(("down", "up"))
            else:
                send(s.shortcut, 14)  # Activate the one-shot window table.
        elif mode:
            switch_mode()
        elif case == "deferred-input":
            send(s.press, 16)
            for code in (9, 32, 40, 12, 13):
                send(s.shortcut, code)
            received()
            subprocess.run(["/usr/bin/pbcopy"], input=b"z", check=True, timeout=5)
        elif case in ("deferred-search", "deferred-search-click"):
            send(s.shortcut, 3)
            if case == "deferred-search-click":
                click(x)
            send(s.press, 7)
        elif case in ("deferred-tab", "deferred-switch-paste"):
            send(s.shortcut, 46 if case == "deferred-tab" else 38)
            send(s.press, 16)
        elif check_press:
            # Use the GUI's ids to identify the recipient. The server has
            # its own ids and can finish a move before the GUI sees it.
            layout = local_panes(s)
            original, = (p for p in layout if p["title"] == "Reporting split")
            sibling, = (p for p in layout if p["tab_id"] == original["tab_id"]
                        and p["pane_id"] != original["pane_id"])
            next_target = sibling if move_split or resize_split else original
            if switch_tab:
                next_target, = (p for p in layout if p["window_id"] == original["window_id"]
                                and p["tab_id"] != original["tab_id"])
            if move_split:
                source = next(p for p in panes() if p["pane_id"] == right_id)
                cli("move-pane-to-new-tab", "--pane-id", str(right_id),
                    "--window-id", str(source["window_id"]))

                def moved():
                    return any(
                        p["pane_id"] == original["pane_id"]
                        and p["window_id"] == original["window_id"]
                        and p["tab_id"] != original["tab_id"]
                        and p["title"] == "Reporting split"
                        for p in local_panes(s)
                    )

                wait_for(moved, "move not applied in GUI", 12)
            elif resize_split:
                # Stale coordinates invalidate the click. The binding still
                # belongs to the same pane in its original tab.
                local_cli(s, "adjust-pane-size", "--pane-id", str(original["pane_id"]),
                          "--amount", "3", "Right")

                def resized():
                    return any(
                        p["pane_id"] == original["pane_id"]
                        and p["tab_id"] == original["tab_id"]
                        and p["left_col"] != original["left_col"]
                        and not p["is_active"]
                        for p in local_panes(s)
                    )

                wait_for(resized, "resize not applied in GUI", 12)
            print("operation shortcut targets", original["pane_id"], next_target["pane_id"],
                  flush=True)
            send(s.shortcut, 11)
        elif case == "deferred-close-paste":
            send(s.shortcut, 17)
        elif case in ("deferred-confirm-live", "deferred-confirm-lost"):
            notice = s.root / "dialog-events"
            identities = dict(row.split() for row in notice.read_text().splitlines())
            owner_id = int(identities["split"])

            def attached():
                return any(row["pane_id"] == owner_id for row in local_panes(s))

            check(attached(), "split absent before exit")
            if case == "deferred-confirm-lost":
                check(any(p["pane_id"] == right_id for p in panes()), "wrong remote split")
                cli("kill-pane", "--pane-id", str(right_id))
                wait_for(lambda: not attached(), "removed split remained in the GUI", 10)
            send(s.shortcut, 11)
        elif case == "deferred-close-split":
            send(s.shortcut, 5)
            send(s.shortcut, 40)
        elif case == "deferred-close-dialog":
            for code in (2, 17, 0):
                send(s.shortcut, code)
        elif case == "deferred-clicks":
            point(s, key, "move", frame["width"] * 0.25, y)
            click(frame["width"] * 0.25)
            send(s.press, 16)
        received()
        if mode or left_overlay or sibling_mode or later:
            # A fresh sample must still show the original mode while the
            # frame is held, even if the later outcome would be correct.
            seq = int(mode_file.read_text().split()[1])

            def held_table():
                _, counter, table, *_ = mode_file.read_text().split()
                return table if int(counter) > seq else None

            observed = wait_for(held_table, "no fresh key table sample", 7)
            check(observed == previous, "bindings changed before presentation completed")
        pending = endpoint(
            s.pid, "query", instance=request["instance"], request=request["request"]
        )
        check(pending["status"] == "submitted", "presentation was released early")
        if check_press or later:
            check(not (s.root / "dialog-events").exists(), "shortcut overtook the click")
        check(
            inputs_by_pane(s.root) == {left: b"x"},
            "terminal shortcut overtook the pending click",
        )
    finally:
        hold.unlink(missing_ok=True)
    done = wait_for(
        lambda: final_answer(s.pid, request), "missing presentation receipt"
    )
    check(done["status"] == "committed", "submitted renderer did not commit")
    if later:
        notice = s.root / "dialog-events"

        def found():
            value, _, name, *_ = mode_file.read_text().split()
            return value == "z" and name == "search"

        wait_for(lambda: notice.is_file() or found(), "z did not reach the original search", 7)
        check(not notice.exists(), "earlier key used later binding")
        s.press(11)  # b must still have its new meaning.
        wait_for(lambda: notice.is_file() and notice.read_bytes().endswith(b"\n"),
                 "no complete callback record for b", 7)
        check(notice.read_text().splitlines() == [f"later {target_id}"], "wrong callback recipient")
        s.keys("8/1/1048576", "8/0/1048576", "55/0")
        wait_for(lambda: subprocess.check_output(["/usr/bin/pbpaste"], timeout=3) == b"z",
                 "search did not select the earlier character", 7)
        s.press(53)
        s.press(6)
        wait_for(lambda: inputs_by_pane(s.root) == {left: b"x", right: b"z"},
                 "unexpected input after closing search", 7)
        print("PASS search received z once before the later binding consumed b", case)
        return
    if sibling_mode:
        wait_for(lambda: mode_file.read_text().split()[2] == "-", "q missed the clicked overlay", 7)
        s.press(6)
        after = {left: b"xz"} if return_left else {left: b"x", right: b"z"}
        wait_for(lambda: inputs_by_pane(s.root) == after, "wrong terminal after closing copy mode", 7)
        s.shortcut(37 if return_left else 4)
        wait_for(lambda: mode_file.read_text().split()[2] == "copy", "other overlay lost copy mode", 7)
        check(inputs_by_pane(s.root) == after, "a binding leaked into a terminal")
        print("PASS q closed the clicked overlay and left its sibling in copy mode", case)
        return
    if mode:
        check_mode()
        return
    if check_press:
        notice = s.root / "dialog-events"
        s.shortcut(0)
        wait_for(lambda: notice.is_file() and "next " in notice.read_text(),
                 "no response after pending input")
        data = [line.split() for line in notice.read_text().splitlines()]
        print("operation shortcut recipients", data, flush=True)
        expected_left = b"x"
        if left_overlay:
            wait_for(lambda: mode_file.read_text().split()[2] == "copy", "left binding did not change", 7)
        elif second_press:
            expected_left = b"xp" if switch_tab else b"xs"
            wait_for(lambda: left.read_bytes() == expected_left, "first shortcut missed the left split", 9)
        if not move_split:
            owner = str(original["pane_id"])
            check(data == [["queued", owner], ["next", str(next_target["pane_id"])]],
                  "shortcut did not run once at the clicked split")
        else:
            check([name for name, _ in data] == ["next"],
                  "a shortcut ran after its clicked split moved")
            check(data[0][1] == str(next_target["pane_id"]),
                  "the next shortcut missed the active split")
        expected_bytes = {left: expected_left}
        if not move_split and not resize_split:
            wait_for(lambda: b"m" in right.read_bytes(), "missing mouse release in clicked split", 8)
            report = right.read_bytes()
            check(re.fullmatch(rb"\x1b\[<0;(\d+;\d+)M\x1b\[<0;\1m", report),
                  "unexpected input in clicked split")
            expected_bytes[right] = report
        check(inputs_by_pane(s.root) == expected_bytes, "unexpected terminal input after shortcuts")
        print("PASS pending shortcut requires the tab that received the press")
        return
    if case in ("deferred-confirm-live", "deferred-confirm-lost"):
        s.shortcut(0)
        wait_for(lambda: "next " in notice.read_text(), "no response after confirmation")
        data = [line.split() for line in notice.read_text().splitlines()]
        callbacks = ["split", "confirm"]
        if case == "deferred-confirm-live":
            callbacks.append("queued")
            check(dict(data).get("queued") == identities["confirm"],
                  "live dialog lost the pending action")
        else:
            check(dict(data)["next"] != identities["confirm"], "orphan is still focused")
        check([k for k, v in data] == callbacks + ["next"],
              "pending input reached a closed confirmation")
        print("PASS pending action requires the live split behind its confirmation")
        return
    if case in ("deferred-close-paste", "deferred-close-split", "deferred-close-dialog"):
        wait_for(
            lambda: all(p["pane_id"] != right_id for p in panes()),
            "the command did not close the clicked pane",
        )
        # The old PTY can exit before a delayed paste arrives. Check the
        # transport too, on the same log that recorded both mouse edges.
        log = (s.root / "events").read_text(errors="replace")
        encoded = re.findall(r"encode_async (SendMouseEvent|KillPane|SendPaste) ", log)
        check(encoded.count("SendMouseEvent") >= 2 and "KillPane" in encoded,
              "missing click or close on the connection")
        check("SendPaste" not in encoded and b"p" not in right.read_bytes(),
              "a paste was sent to a closed pane")
        if case == "deferred-close-dialog":
            notice = s.root / "dialog-events"
            wait_for(
                lambda: notice.is_file() and "next " in notice.read_text(),
                "no callback in the surviving tab",
                15,
            )
            records = [line.split() for line in notice.read_text().splitlines()]
            check([name for name, _ in records] == ["split", "dialog", "next"],
                  "a queued action ran in a closed dialog")
            check(len({pid for _, pid in records}) == 3,
                  "the split, dialog and surviving tab did not have distinct recipients")
            print("PASS closing a dialog's tab cancelled its remaining actions")
        elif case == "deferred-close-split":
            check(any(p["pane_id"] == int(left.with_name("pane" + left.suffix).read_text())
                      for p in panes()), "closing a split also closed its sibling")
            check(left.read_bytes() == b"x", "a paste moved to the sibling split")
            print("PASS no queued paste followed a removed split")
        else:
            print("PASS no paste on a tab closed by the same command")
        return
    if case != "deferred-input":
        s.current = done
        s.switch("after-commands")
        if case in ("deferred-search", "deferred-search-click"):
            # Keeping the terminal silent would also pass if the key were
            # lost. Only the unique one-letter match can produce this copy.
            check(s.observe(s.pid)["front"], "search window lost focus")
            s.keys("8/1/1048576", "8/0/1048576", "55/0")

            def copied():
                return subprocess.run(
                    ["/usr/bin/pbpaste"], capture_output=True, timeout=3, check=True
                ).stdout == b"x"

            wait_for(copied, "Search did not receive the next key", 6)
            print("PASS copied the occurrence selected by the queued key")
            s.press(53)
        s.press(6)
        wait_for(lambda: any(v.endswith(b"z") for v in inputs_by_pane(s.root).values()),
                 "no input after the next update")
        report = rb"\x1b\[<0;(\d+;\d+)M\x1b\[<0;\1m"
        tail = {
            "deferred-search": b"z",
            "deferred-search-click": b"z",
            "deferred-tab": b"p",
            "deferred-switch-paste": b"p",
            "deferred-clicks": b"",
            "deferred-history": b"z",
        }[case]
        received = right.read_bytes()
        check(re.fullmatch(report + tail, received), "incomplete click or unexpected pane input")
        expected = {left: b"xyz" if case == "deferred-clicks" else b"x", right: received}
        if other_tab is not None:
            expected[other_tab] = b"yz"
        check(inputs_by_pane(s.root) == expected, "wrong input after a queued change of focus")
        print("PASS matching button coordinates and exact terminal after queued actions", case)
        return
    wait_for(
        lambda: right.read_bytes().endswith(b"l"), "last callback missed its split"
    )
    data = right.read_bytes()
    check(
        re.fullmatch(rb"\x1b\[<0;(\d+;\d+)M\x1b\[<0;\1myskpml", data)
        and inputs_by_pane(s.root) == {left: b"x", right: data},
        "missing, reordered or redirected input after activation",
    )
    print(
        "PASS queued press, release, key, text, mapped key, original paste, compound action and Lua result"
    )


def reveal_selected_card(s):
    from native import point, visible_origin

    # Hover replaces the selected background. Move into the upper margin
    # before submission so the pending click can use the actual selection.
    key, frame = visible_origin(s)
    point(s, key, "move", frame["width"] * 0.96, frame["height"] * 0.15)

    def painted():
        _, pics = s.snapshot("card-ready")
        return s.observe("fills", pics[key])["boxes"][4][-1]

    wait_for(painted, "selection not painted before submission", 10)


def click_selected_card(s):
    from native import point, visible_origin

    key, frame = visible_origin(s)
    _, pics = s.snapshot("selected-card")
    painted = s.observe("fills", pics[key])
    lo, top, hi, bottom, area = painted["boxes"][4]
    check(area > 0 and hi > lo and bottom > top, "selected card not visible")
    x = (lo + hi + 1) * frame["width"] / (2 * painted["width"])
    y = (top + bottom + 1) * frame["height"] / (2 * painted["height"])
    print("selected card bounds", lo, top, hi, bottom, flush=True)
    for action in ("move", "down", "up"):
        point(s, key, action, x, y)
        time.sleep(0.08)


def custom_selectors(root, app, observe, case, first):
    s = Session(root, app, observe, first)
    history = root / "selector-events"
    wanted = []

    def seen():
        if not history.exists():
            return []
        return [
            event
            for event in history.read_text().splitlines()
            if re.fullmatch(r"[0-9]+ [a-z-]+", event)
        ]

    def expect(version, name):
        wanted.append(f"{version} {name}")
        wait_for(lambda: len(seen()) >= len(wanted), "no selector event " + name, 10)
        check(seen() == wanted, "wrong selector model or callback")
        time.sleep(0.45)

    def reload(version):
        path = root / "revision"
        tmp = root / "next-revision"
        tmp.write_text(str(version))
        tmp.replace(path)
        expect(version, "ready")

    def change(label):
        if case == "selectors":
            s.switch(label)
            check(seen() == wanted, "selector fired during handoff")

    try:
        expect(0, "ready")
        if case in ("deferred-card", "deferred-filter"):
            filtered = case == "deferred-filter"
            # Run only against the copy in which native completion is
            # withheld after presentation. AppKit continues dispatching.
            hold = root / "wait-for-ack"
            reached = root / "ack-held"
            s.shortcut(31)
            expect(0, "grid")
            if filtered:
                s.press(44)
                s.press(13)
                s.press(97)
                expect(0, "page-four")
            for reopen in (True, False):
                reveal_selected_card(s)
                reached.unlink(missing_ok=True)
                hold.touch()
                req = request_for(s.current)
                try:
                    endpoint(s.pid, "update", **req)
                    wait_for(reached.is_file, "native completion was not held", 14)
                    click_selected_card(s)
                    observed = endpoint(
                        s.pid, "query", instance=req["instance"], request=req["request"]
                    )
                    check(
                        observed["status"] == "submitted" and seen() == wanted,
                        "pointer ran before presentation confirmation",
                    )
                    if reopen:
                        s.press(53)
                        if not filtered:
                            s.shortcut(31)
                            expect(0, "grid")
                        s.press(97)
                        expect(0, "page-one" if filtered else "page-three")
                finally:
                    hold.unlink(missing_ok=True)
                s.current = wait_for(
                    lambda req=req: final_answer(s.pid, req), "late completion missing"
                )
                check(s.current["status"] == "committed", "no committed image")
                if reopen:
                    time.sleep(0.45)
                    print("after reopening", seen(), flush=True)
                    check(seen() == wanted, "old click activated a replacement panel")
                else:
                    expect(0, "card-one-" if filtered else "card-three-")
            s.switch("after-pointer-release")
            check(
                seen() == wanted
                and not any(f.stat().st_size for f in root.glob("input.*")),
                "old pointer release reached another target",
            )
            print(
                "PASS deferred clicks follow the original panel, release does not block a subsequent update"
            )
            return
        if case != "cards-direct":
            s.shortcut(35)
            expect(0, "root")
            change("picker-root")
            s.press(97)
            expect(0, "again-alpha")
            s.press(48)
            expect(0, "drill")
            change("picker-drill")
            s.press(53)
            expect(0, "root")
            reload(1)
            change("picker-return")
            change("picker-second")
            s.press(36)
            expect(0, "confirm-alpha")
            # A fresh open must actually see the reordered list.
            s.shortcut(35)
            expect(1, "root")
            s.press(36)
            expect(1, "confirm-beta")
            print("PASS same pane and subitem through drill, back and registry reorder")
        else:
            reload(1)
        if case != "picker-direct":
            s.shortcut(31)
            expect(1, "grid")
            change("cards-page")
            s.press(97)
            expect(1, "page-three")
            s.press(44)
            for code in (13, 14, 1, 17):
                s.press(code)
            time.sleep(0.6)
            change("cards-filter")
            reload(2)
            change("cards-reload")
            s.press(36)
            expect(1, "card-four-west")
            # Reverse the underlying order again and use the first click
            # in a different open grid. Locate the target from its actual
            # selected fill, independently of the host's returned hit map.
            s.shortcut(31)
            expect(2, "grid")
            s.press(97)
            expect(2, "page-three")
            reload(3)
            change("cards-click")
            change("cards-click-repeat")
            click_selected_card(s)
            expect(2, "card-three-")
            check(seen() == wanted, "card release caused a second action")
            print("PASS selected card, later page, filter and original action")
        check(
            not any(f.stat().st_size for f in root.glob("input.*")),
            "selector input reached the application",
        )
    except BaseException:
        print("fixture actions", seen(), "expected", wanted, flush=True)
        raise


def product_selectors(root, app, observe, first, case, expected_pane, right_panes):
    s = Session(root, app, observe, first)
    path = root / "product-actions"
    wanted = []

    def events():
        return path.read_text().splitlines() if path.is_file() else []

    def expect(label):
        wanted.append(label)
        wait_for(
            lambda: len(events()) >= len(wanted), "missing model event " + label, 14
        )
        check(events() == wanted, "incorrect project, pane, workspace or extra action")
        time.sleep(0.45)

    def deliveries():
        return {
            int((root / ("pane" + f.suffix)).read_text()): f.read_bytes()
            for f in root.glob("input.*")
        }

    inputs = deliveries()
    check(len(inputs) == 4 + len(right_panes) and expected_pane in inputs, "unidentified PTYs")
    expected = dict.fromkeys(inputs, b"")

    def verify_key(pane, code, character, error):
        check(deliveries() == expected, "picker leaked input")
        subprocess.run(
            [root / "observe", "front-keys", str(s.pid), f"{code}/1", f"{code}/0"],
            check=True, timeout=8,
        )
        wait_for(lambda: deliveries() != expected, "no input after activation")
        expected[pane] = character
        check(deliveries() == expected, error)

    if case == "projects":
        s.shortcut(4)
        s.shortcut(35)
        expect("root")
        s.switch("project")
        s.press(124)
        expect("drill")
        s.switch("project-tabs")
        s.press(53)
        expect("root")
        s.switch("after-back")
        s.press(36)
        expect("target")
        window = int((root / "opening-window").read_text())
        verify_key(right_panes[window], 16, b"y", "project did not activate its right pane")
    s.shortcut(31)
    expect("spaces")
    s.switch("workspace-filter")
    s.press(36)
    expect("workspace")
    verify_key(expected_pane, 7, b"x", "input went to another window in the same workspace")
    print("PASS filtered card focused the selected parked window", case)
    if case == "projects":
        print("PASS root, drill, original query and pane, filtered workspace with launcher models")


def fitted_windows(sample, case, original=None):
    windows = sample["windows"]
    if sorted(w["tabs"] for w in windows.values()) != [1, 7]:
        return None
    selected = sample.get("selected")
    if original is None:
        if selected is not None:
            return None
    else:
        if selected not in windows or windows.keys() != original.keys():
            return None
        if any(w["tabs"] != original[key]["tabs"] for key, w in windows.items()):
            return None
        count = {"tab-fit-one": 1, "tab-fit-seven": 7}.get(case)
        if count is not None and windows[selected]["tabs"] != count:
            return None
    for key, window in windows.items():
        rows = 3 if selected == key else 2
        fit = window.get("fit")
        if window["rows"] != rows or not fit or fit["rows"] != rows:
            return None
        if sum(fit["counts"]) != window["tabs"]:
            return None
    return windows


def tab_fit(root, app, observe, first, case):
    s = Session(root, app, observe, first)
    file = root / "fit.json"

    def sizes():
        return sorted((f.name, f.stat().st_size) for f in root.glob("resize.*"))

    def read():
        return json.loads(file.read_bytes()) if file.exists() else None

    def check_fit(original=None):
        def fitting():
            sample = read()
            return sample and fitted_windows(sample, case, original)

        try:
            values = wait_for(fitting, "missing fit reports or incorrect row counts", 16)
        finally:
            print("tab measurements", read(), flush=True)
            totals = re.findall(
                r"accepted-frame ([0-9]+) ([0-9]+) ([0-9]+)",
                (root / "events").read_text(errors="replace"),
            )
            print("tab frame count", len(totals), "recent", totals[-4:], flush=True)
        time.sleep(0.55)
        before = sizes()
        s.switch("rows-2-2" if original is None else "rows-2-3")
        time.sleep(0.5)
        sequence = read()["sequence"]

        def fresh():
            sample = read()
            return sample if sample["sequence"] > sequence else None

        after = wait_for(fresh, "no new window measurements after the update")
        check(
            values == fitted_windows(after, case, original),
            "tab fit, window identity or status geometry changed",
        )
        check(sizes() == before, "switch caused a terminal resize")
        return values

    initial = check_fit()
    (root / "override").touch()
    check_fit(initial)
    print("PASS per-window row override and fit reports, no update resize")


def tab_groups(root, app, observe, case, first):
    s = Session(root, app, observe, first)
    wait_for(
        lambda: len(list(root.glob("configured.[0-9]*"))) == 2, "missing tab groups", 20
    )
    time.sleep(0.8)
    if case in ("group-expand", "group-expand-fit"):
        s.switch("expanded")
    closed = s.snapshot("closed")
    hints = case == "group-hints"
    name = "hints" if hints else "popup"
    s.shortcut(4 if hints else 5)
    outcome = root / ("open-" + name)
    wait_for(outcome.exists, "group key was not delivered")
    opened = json.loads(outcome.read_bytes())
    check(opened["ok"], "group did not open")
    target = root / ("active." + opened["window"])
    time.sleep(0.6)
    check(
        sum(s.pixels(closed, name + "-opened")) > 0, "group produced no visual change"
    )
    if case == "group-grid":
        first_page = s.snapshot("unscrolled-popup")
        s.press(125)
        time.sleep(0.7)
        check(sum(s.pixels(first_page, "scroll-opened")) > 0, "grid did not scroll")
        s.switch("scrolled-popup")
        s.press(126)
        time.sleep(0.7)
        check(
            not any(s.pixels(first_page, "back-to-start")),
            "grid did not restore the first row",
        )
    else:
        s.switch(name)
    if hints:
        check(opened["second"] != opened["active"], "ambiguous initial tab")
        hinted = s.snapshot("hinted")
        s.press(0)  # First folded group, without activating a tab.
        time.sleep(0.6)
        check(sum(s.pixels(hinted, "drill-opened")) > 0, "group was not selected")
        check(int(target.read_text()) == opened["active"], "hint moved active tab")
        s.switch("drill")
        s.press(1)  # Second tab of that group.
        wait_for(
            lambda: int(target.read_text()) == opened["second"], "wrong tab activated"
        )
    else:
        s.press(53)
        time.sleep(0.7)
        check(int(target.read_text()) == opened["active"], "Escape changed tab")
        check(
            not any(s.pixels(closed, name + "-closed")),
            "popup did not return to original layout",
        )
    check(
        not any(p.stat().st_size for p in root.glob("input.*")),
        "group key reached a pane",
    )
    print("PASS folded group, selected member and keyboard target", case)


def command_view(root, app, observe, first, clients, case):
    direct = case in ("command-direct", "command-search")
    s = Session(root, app, observe, first)

    def can_reopen(allowed):
        if case == "command-search":
            return
        response = endpoint(app.pid, "inspect", retirement=True)
        check(response.get("retirement_safe") is allowed, "wrong retirement result")
        check(
            "retirement_safe" not in endpoint(app.pid, "inspect"),
            "retirement check persisted in a snapshot",
        )

    def command_key(code):
        s.keys(f"{code}/1/1048576", f"{code}/0/1048576", "55/0")

    def remote_input():
        return sorted(f.read_bytes() for f in original)

    original = list(root.glob("input.*"))
    check(len(original) == 2, "expected two original panes")
    can_reopen(True)
    initial = s.snapshot("command-absent")
    if case == "command-retirement":
        from contextlib import ExitStack

        with ExitStack() as hold:
            response = endpoint(app.pid, "inspect", retirement=True, hold=hold)
            check(response.get("retirement_held") is True and response.get("retirement_safe") is True,
                  "no live command reservation")
            command_key(29)
            wait_for((root / "command-routed").exists, "no local command request")
            can_reopen(False)
            time.sleep(0.4)
            check(not list(root.glob("local.*")), "local PTY started during retirement")
        print("operation released the command reservation", flush=True)
    else:
        command_key(29)
    marker = wait_for(lambda: next(root.glob("local.*"), None), "command did not start")
    local = marker.with_name(marker.name.replace("local.", "input."))
    pid = int(marker.suffix[1:])
    time.sleep(0.65)
    check(sum(s.pixels(initial, "command-opened")) > 0, "missing local command")
    can_reopen(False)
    if not direct:
        s.switch("command-visible")
    s.press(7)
    wait_for(lambda: local.read_bytes() == b"x", "wrong command input route")
    time.sleep(0.4)
    if case == "command-retirement":
        command_key(29)
        time.sleep(0.6)
        check(not any(s.pixels(initial, "command-hidden")), "covered tab changed")
        can_reopen(False)
        s.switch("command-hidden")
        can_reopen(False)
        s.press(16)
        wait_for(lambda: remote_input() == [b"", b"y"], "wrong hidden route")
        command_key(29)
        time.sleep(0.6)
        s.press(6)
        wait_for(lambda: local.read_bytes() == b"xz", "new command after hiding")
        check(list(root.glob("local.*")) == [marker], "more than one command")
        print("PASS hidden command kept its PTY and prevented retirement")
        return
    active = s.snapshot("active-command")

    def state():
        token = root / "command-state"
        return json.loads(token.read_bytes()) if token.exists() else {}

    print("before search", state())
    s.shortcut(3)
    time.sleep(0.85)
    changed = sum(s.pixels(active, "nested-search-opened"))
    print("after search", state(), changed, "input", local.stat().st_size)
    if not changed:
        time.sleep(4)
        print(
            "later",
            state(),
            sum(s.pixels(active, "later-opened")),
            "input",
            local.stat().st_size,
        )
    check(changed > 0, "search did not open")
    if not direct:
        s.switch("nested-search")
    check(os.getenv("CHECKS_VM") == "1", "clipboard check outside VM")
    subprocess.run(["/usr/bin/pbcopy"], input=b"unmatched", check=True, timeout=3)
    command_key(8)
    wait_for(
        lambda: (
            subprocess.check_output(["/usr/bin/pbpaste"], timeout=3) == b"OverlayOnly"
        ),
        "wrong nested search result",
        8,
    )
    s.press(53)
    time.sleep(0.3)
    command_key(29)
    time.sleep(0.6)
    can_reopen(False)
    check(not any(s.pixels(initial, "command-hidden")), "covered tab changed")
    sizes = sorted((f.name, f.stat().st_size) for f in root.glob("resize.*"))
    if not direct:
        s.switch("command-hidden")
    s.press(16)
    wait_for(
        lambda: remote_input() == [b"", b"y"], "hidden command received the tab's key"
    )
    command_key(29)
    time.sleep(0.5)
    s.press(6)
    wait_for(lambda: local.read_bytes() == b"xz", "command was replaced while hidden")
    check(
        remote_input() == [b"", b"y"] and list(root.glob("local.*")) == [marker],
        "duplicate input or command",
    )
    check(
        sizes == sorted((f.name, f.stat().st_size) for f in root.glob("resize.*")),
        "command resized",
    )
    os.kill(pid, 0)
    check(clients() == [app.pid], "additional mux client")
    print(
        "PASS same visible, searched and hidden command PTY, independent input and retirement"
    )


def text_target(root, app, observe, first, case):
    s = Session(root, app, observe, first)
    check(os.getenv("CHECKS_VM") == "1", "clipboard check outside VM")
    expected = (
        b"alphaOmega" if case == "wrapped-target" else b"https://example.invalid/ink"
    )
    result = root / "target-result"

    def copy():
        subprocess.run(["/usr/bin/pbcopy"], input=b"empty", check=True, timeout=3)
        from native import visible_origin

        before, _ = visible_origin(s)
        started = (root / "events").stat().st_size
        delivery = "keys" if (root / "process-directed").exists() else "front-keys"
        subprocess.run(
            [
                root / "observe",
                delivery,
                str(s.pid),
                "8/1/1048576",
                "8/0/1048576",
                "55/0",
            ],
            check=True,
            timeout=8,
        )
        try:
            wait_for(
                lambda: (
                    subprocess.check_output(["/usr/bin/pbpaste"], timeout=3) == expected
                ),
                "wrong copy destination",
                7,
            )
        finally:
            actual = subprocess.check_output(["/usr/bin/pbpaste"], timeout=3)
            with (root / "events").open("rb") as f:
                f.seek(started)
                arrivals = re.findall(
                    rb"native-input [0-9]+ (down|up|repeat|modifiers) ", f.read()
                )
            print(
                "copy evidence",
                delivery,
                "same active window",
                before == visible_origin(s)[0],
                "expected",
                actual == expected,
                "sentinel",
                actual == b"empty",
                "events",
                arrivals,
                flush=True,
            )

    before = s.snapshot(case + "-plain")
    s.shortcut(38)
    time.sleep(0.7)
    check(sum(s.pixels(before, case + "-open-opened")) > 0, "no quick select overlay")
    s.press(0)
    wait_for(
        lambda: result.exists() and result.stat().st_size, "target not selected", 9
    )
    check(result.read_text() == "exact", "selected visible text instead of the target")
    time.sleep(0.6)
    check(
        sum(s.pixels(before, case + "-selected-opened")) > 0, "missing target highlight"
    )
    copy()
    s.switch(case)
    copy()
    check(result.read_text() == "exact", "target executed twice")
    check(
        not any(f.stat().st_size for f in root.glob("input.*")),
        "selection caused a paste",
    )
    print("PASS highlighted runs and copied target before and after update", case)


def shader(root, app, observe, first, case, gui):
    s = Session(root, app, observe, first)
    before = s.snapshot("plain")
    if case == "pane-shader":
        # Build an independent unfiltered reference with the same text
        # and cursor as the frame we will have after disabling the filter.
        s.press(7)
        wait_for(lambda: sum(s.pixels(before, "typed-opened")) > 0, "no unfiltered input")
        reference = s.snapshot("reference")
        s.press(51)
        wait_for(lambda: not any(s.pixels(before, "erased-opened")), "reference was not erased")
    s.shortcut(1)
    # Acknowledgement of the shortcut is asynchronous. Start the visual
    # comparison only once the focused window has loaded the requested effect.
    marker = root / "shader-state"
    rate = {"animated": 20, "lantern": 60}.get(case, 0)
    wait_for(
        lambda: marker.exists() and f"enabled loaded {rate} focused" in marker.read_text().splitlines(),
        "the focused window did not enable the requested filter",
    )
    time.sleep(0.8)
    if case == "lantern":
        def settled():
            # A cold pipeline can finish loading after the first keyboard
            # event. Require one changed window, then measure input against
            # its rendered idle state, not against the unfiltered window.
            if sum(v > 0 for v in s.pixels(before, "lantern-ready-opened")) != 1:
                return None
            sample = s.snapshot("lantern-ready")
            time.sleep(0.20)
            return sample if not any(s.pixels(sample, "lantern-stable-opened")) else None

        before = wait_for(settled, "cursor filter did not settle before input", 14)
        s.press(7)
        time.sleep(0.12)
        check(sum(s.pixels(before, "lantern-opened")) > 0, "no cursor response")
        time.sleep(1.7)
        s.switch("lantern-idle")
        from measure import check_cursor_motion

        check_cursor_motion(s, gui)
        s.switch("lantern-again")
        check(
            sorted(p.read_bytes() for p in root.glob("input.*")) == [b"", b"xy"],
            "changed shader input route",
        )
        print(
            "PASS real cursor effect advanced and settled with same input across two switches"
        )
        return

    def state():
        path = root / "shader-state"
        return (
            re.findall(
                r"(?:enabled|disabled) (?:loaded|none) [0-9]+ (?:focused|other)",
                path.read_text(),
            )
            if path.exists()
            else []
        )

    changed = s.pixels(before, "shader-opened")
    print("shader setup", state(), changed, flush=True)
    if sum(n > 0 for n in changed) != 1:
        time.sleep(3)
        print(
            "shader setup later",
            state(),
            s.pixels(before, "setup-later-opened"),
            flush=True,
        )
    check(sum(n > 0 for n in changed) == 1, "shader did not affect exactly one window")
    # A ticket must describe the shader actually running. Changing the file
    # after loading it must not silently select new code in a replacement.
    suffix = "glsl" if case == "pane-shader" else "wgsl"
    (root / ("shader." + suffix)).write_text("not a valid program")
    if case == "animated":
        active = s.snapshot("animated")
        time.sleep(0.4)
        moving = s.pixels(active, "clock-before-opened")
        print("animation before", moving, flush=True)
        check(sum(moving) > 0, "no initial animation")
        s.switch("animated", identical=False)
        after = s.snapshot("after-animation")
        time.sleep(0.4)
        changed = s.pixels(after, "clock-after-opened")
        print("animation after", changed, state(), flush=True)
        if not any(changed):
            for i in range(3):
                time.sleep(1)
                print(
                    "later animation",
                    i,
                    s.pixels(after, f"animation-{i}-opened"),
                    state(),
                    flush=True,
                )
        check(sum(changed) > 0, "animation stopped")
        check(sum(s.pixels(before, "still-filtered-opened")) > 0, "shader went missing")
    else:
        if case == "pane-shader":
            s.press(7)
            time.sleep(0.6)
        s.switch(case)
        s.switch(case + "-again")
    if case == "pane-shader":
        check(
            sorted(f.read_bytes() for f in root.glob("input.*")) == [b"", b"x\x7fx"],
            "shader control and test received different input",
        )
        check(any(s.pixels(reference, "filtered")), "no visible filter on the typed input")
    else:
        reference = before
    s.shortcut(2)
    wait_for(
        lambda: any(line.startswith("disabled none ") for line in state()),
        "the effective configuration did not disable the shader",
        8,
    )
    wait_for(
        lambda: not any(s.pixels(reference, "unfiltered-opened")),
        "did not restore the unfiltered image",
        8,
    )
    check(not any(s.pixels(reference, "disabled")), "disabled shader changed the reference")
    s.switch(case + "-off")
    print(
        "PASS active postprocess source, opacity, animation policy and disabling", case
    )
