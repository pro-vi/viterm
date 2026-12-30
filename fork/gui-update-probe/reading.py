"""Exercise the live search overlay and the next real editing action in the guest."""

import json
import os
import re
import subprocess
import time

from probe import capture, check, endpoint, final_answer, keys, request_for, wait_for


def reading_case(root, app, first, observe, case):
    pid = app.pid

    def send_keys(*events):
        if case.startswith("reading-native") or case == "reading-media":
            subprocess.run(
                [
                    root / "observe",
                    "front-keys" if case == "reading-media" else "keys",
                    str(pid),
                    *events,
                ],
                timeout=12,
                check=True,
            )
        else:
            keys(pid, *events)

    def press(code, flags=0):
        chords = [f"{code}/1/{flags}", f"{code}/0/{flags}"]
        for bit, key in [(131072, 56), (262144, 59), (1048576, 55)]:
            if flags & bit:
                chords.append(f"{key}/0")
        send_keys(*chords)

    def selected():
        records = [
            f.read_text().split()[0]
            for f in root.glob("selection.[0-9]*")
            if f.suffix[1:].isdigit() and f.is_file()
        ]
        values = [
            int(value[5:]) for value in records if re.fullmatch(r"Spot-[0-9]{3}", value)
        ]
        check(len(values) <= 1, "selection appeared in multiple windows")
        return values[0] if values else None

    def counts():
        entries = [
            f.read_text().strip().split()
            for f in root.glob("selection.*")
            if f.suffix[1:].isdigit()
        ]
        return max(
            ((int(v[3]), int(v[4])) for v in entries if len(v) == 5), default=(0, 0)
        )

    def expect(n):
        print("expected occurrence", n, "last observed", selected(), flush=True)
        previous = []

        def matched():
            value = selected()
            if not previous or value != previous[-1]:
                print(
                    "observed occurrence", value, "raw,translated", counts(), flush=True
                )
                previous.append(value)
            return value == n

        try:
            wait_for(matched, "unexpected occurrence after search navigation", 10)
        except RuntimeError:
            print(
                "last witnesses",
                [
                    f.read_text()
                    for f in root.glob("selection.*")
                    if re.fullmatch(
                        r"(?:-|Spot-[0-9]{3}) [0-9]+ (?:search|copy|-) [0-9]+ [0-9]+",
                        f.read_text(),
                    )
                ],
            )
            print(
                "terminal received", sum(f.stat().st_size for f in root.glob("input.*"))
            )
            raise

    def clip(n):
        # Only the isolated guest's synthetic selection may be copied or compared.
        check(os.getenv("CHECKS_VM") == "1", "clipboard check outside VM")
        check(observe(pid)["front"], "search window lost foreground before copy")
        subprocess.run(["/usr/bin/pbcopy"], input=b"pending", timeout=3, check=True)
        press(8, 1048576)
        target = f"Spot-{n:03d}".encode()

        def matches():
            r = subprocess.run(
                ["/usr/bin/pbpaste"], capture_output=True, timeout=3, check=True
            )
            return r.stdout == target

        wait_for(matches, "the active match was not copied", 6)

    def switch(current, label):
        original, old = capture(root, observe, pid, "search-before-" + label)
        args = request_for(current)
        endpoint(pid, "update", **args)
        answer = wait_for(lambda: final_answer(pid, args), "no search handoff result")
        print("search", label, answer["status"], answer["reason"], flush=True)
        check(answer["status"] == "committed", "active search prevented the update")

        def changes(prefix):
            after, painted = capture(root, observe, pid, prefix + label)
            check(original == after, "native view changed")
            diff = {k: observe(f, painted[k])["changed"] for k, f in old.items()}
            print("search pixel changes", prefix, diff, flush=True)
            return diff

        # Keep both captures. A later repaint can diagnose an initial
        # mismatch, but must never turn it into a passing result.
        if any(changes("search-after-").values()):
            time.sleep(0.5)
            changes("search-later-")
            raise RuntimeError("active search pixels differed on the first capture")
        return answer

    (root / "observe-reading").touch()
    wait_for(
        lambda: (
            len([f for f in root.glob("selection.*") if f.suffix[1:].isdigit()]) == 2
        ),
        "could not sample both windows",
        10,
    )

    def tiles():
        _, pics = capture(root, observe, pid, "image-witness")
        return sorted(observe("fills", file)["boxes"][0][-1] for file in pics.values())

    if case == "reading-media":
        base = tiles()
        print("live bottom red area", base, flush=True)
    press(3, 393216)
    expect(89)
    # The active match must be well above the live viewport. Using Return
    # exercises the real direction and the occurrence index, including zero.
    press(36)
    expect(88)
    if case == "reading-stepped":
        for n in range(87, 64, -1):
            press(36)
            expect(n)
    elif case in ("reading-bursts", "reading-native-bursts"):
        time.sleep(0.5)
        previous = 88
        for n in [7, 8, 8, 12, 14, 16, 4, 4, 12, 14]:
            raw = counts()
            send_keys(*(["36/1", "36/0"] * n))
            time.sleep(0.8)
            moved = selected()
            now = counts()
            print(
                "Return batch",
                n,
                "move",
                (previous - moved) % 90 if moved is not None else None,
                "events",
                now[0] - raw[0],
                now[1] - raw[1],
                flush=True,
            )
            if now != (raw[0] + n * 2, raw[1] + n) or moved != (previous - n) % 90:
                # Keep the first sample as the test result. Determine whether
                # the delivery counters were still advancing when sampled.
                for delay in (0.25, 0.5, 1, 2, 5):
                    time.sleep(delay)
                    print(
                        "follow-up counters",
                        raw,
                        counts(),
                        "selected",
                        selected(),
                        flush=True,
                    )
            check(
                (now[0] - raw[0], now[1] - raw[1]) == (n * 2, n),
                "incomplete raw or translated key delivery",
            )
            check(
                moved == (previous - n) % 90,
                "complete event batch reached the wrong match",
            )
            previous = moved
        check(
            previous == (88 - 99) % 90,
            "burst input did not advance exactly once per Return",
        )
        print("PASS repeated Return before any update")
        return
    else:
        for prior, goal in [(88, 81), (81, 73), (73, 65)]:
            send_keys(*(["36/1", "36/0"] * (prior - goal)))
            expect(goal)
    time.sleep(0.45)
    if case == "reading-media":

        def media():
            samples = tiles()
            if not media.seen or samples != media.seen[-1]:
                media.seen.append(samples)
                print("scrolled red area", samples, flush=True)
            return samples if samples[-1] > base[-1] + 64 * 32 else None

        media.seen = []
        before = wait_for(media, "known inline tile absent from scrolled viewport", 8)
    changed = switch(first, "occurrence")
    if case == "reading-media":
        check(tiles() == before, "image data replaced by a placeholder")
    expect(65)
    clip(65)
    press(36)
    expect(64)
    press(125)
    expect(65)
    press(32, 262144)
    expect(None)
    time.sleep(0.65)
    changed = switch(changed, "empty-query")
    expect(None)
    # Type into the existing editor. A replay of the original constructor
    # would append to its saved regex and return no match.
    press(1, 131072)
    for code in (35, 31, 17, 27, 29, 26, 23):
        press(code)
    expect(75)
    changed = switch(changed, "edited")
    expect(75)
    clip(75)
    press(53)
    press(7)
    wait_for(
        lambda: b"".join(f.read_bytes() for f in root.glob("input.*")) == b"x",
        "editor or cancellation leaked input into the application",
        6,
    )
    print(
        "PASS scrolled search, prior/next, empty edit, typed query, exact copies and Escape"
    )


def history_case(root, app, first, observe, case):
    from interactions import Session
    from native import visible_origin

    ui = Session(root, app, observe, first)
    target, _ = visible_origin(ui)

    def fills(tag):
        _, pics = ui.snapshot(tag)
        return {
            wid: tuple(box[-1] for box in observe("fills", p)["boxes"][4:])
            for wid, p in pics.items()
        }

    if case == "active-overlap":
        ui.switch("complete-image")
        initial = fills("before-image")
        check(len(initial) == 2, "missing original windows")
        (root / "draw-overlap").touch()
        wait_for(
            lambda: len(list(root.glob("painted.*"))) == 2,
            "image writers did not start",
        )

        def live_text():
            current = fills("overlap")
            return current.keys() == initial.keys() and all(
                current[w][0] > initial[w][0] for w in initial
            )

        wait_for(live_text, "new text blocked by an ambiguous image", 42)
        current = endpoint(app.pid, "inspect")
        for key in ("generation", "renderer_pid"):
            check(
                current[key] == ui.current[key],
                "text reappeared only after renderer recovery",
            )
        request = request_for(current, timeout=1800)
        endpoint(app.pid, "update", **request)
        reply = wait_for(
            lambda: final_answer(app.pid, request), "no receipt for incomplete image"
        )
        check(
            reply["status"] == "aborted_old_retained"
            and reply["generation"] == current["generation"]
            and reply["renderer_pid"] == current["renderer_pid"]
            and reply["reason"] == "incomplete visible rows or window layout",
            "missing layers satisfied an update or caused an unrelated refusal",
        )
        check(live_text(), "text disappeared on refusal")
        print(
            "PASS original renderer kept current text and rejected a partial replacement"
        )
        return

    dimensions = root / "extent.json"

    def extent():
        dimensions.unlink(missing_ok=True)
        ui.shortcut(1)
        wait_for(dimensions.exists, "no live viewport dimensions")
        value = json.loads(dimensions.read_bytes())
        check(
            value["active"] and visible_origin(ui)[0] == target,
            "viewport focus changed",
        )
        return value

    wait_for(lambda: all(fills("at-bottom")[target]), "missing final two row markers")
    if case == "grow-worker":
        ui.switch("before-resize")
    before = extent()
    ui.shortcut(32)

    def scrolled():
        last, prior = fills("scrolled")[target]
        return prior and not last

    wait_for(scrolled, "one-row scroll did not move the bottom marker away")
    ui.shortcut(5)

    def larger():
        after = extent()
        if (
            after["rows"] > before["rows"]
            and after["top"] + after["rows"] == before["top"] + before["rows"]
        ):
            return after

    after = wait_for(larger, "the client did not learn the new bottom bound")
    check(
        after["cols"] == before["cols"] and after["top"] < before["top"] - 1,
        "the new viewport did not move past the original scroll position",
    )
    wait_for(
        lambda: all(fills("larger")[target]), "bottom markers missing after growth"
    )
    print("PASS taller viewport retained the final terminal rows", case)
