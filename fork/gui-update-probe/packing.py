"""Compare working release engines against the live owner in a disposable app."""

import ctypes
import json
import os
import runpy
import shutil
import subprocess
import time
from pathlib import Path
from types import SimpleNamespace

from native import point, visible_origin
from probe import (
    capture,
    check,
    endpoint,
    final_answer,
    recipient,
    request_for,
    wait_for,
    worker_children,
)
from verify_build import info


def image(pid):
    buf = ctypes.create_string_buffer(4096)
    check(
        ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidpath(pid, buf, len(buf)) > 0,
        "unidentified running image",
    )
    return Path(os.fsdecode(buf.value))


def replace(root, gui, source, tag):
    dest = gui.parents[2]
    check(
        dest == root / "WezTerm.app" and os.environ.get("CHECKS_VM") == "1",
        "not a disposable guest application",
    )
    incoming = root / "incoming" / "WezTerm.app"
    saved = root / tag / dest.name
    saved.parent.mkdir()
    check(source.parents[2].suffix == ".app", "signed candidate required")
    shutil.copytree(source.parents[2], incoming, symlinks=True)
    subprocess.run(
        ["/usr/bin/codesign", "--verify", "--strict", "--deep", incoming],
        check=True,
        timeout=20,
    )
    dest.rename(saved)
    incoming.rename(dest)
    return info(gui)


def supervisor(root, gui, bootstrap, domain, flags, expect):
    machines = root / "machines.tsv"
    machines.touch()
    env = {
        k: os.environ[k]
        for k in ("HOME", "TMPDIR", "USER", "LOGNAME", "LANG")
        if k in os.environ
    }
    env.update(
        PATH="/usr/bin:/bin:/usr/sbin:/sbin",
        CHECKS_VM="1",
        VITERM_RELOAD_BIN_DIR=str(gui.parent),
        VITERM_RELOAD_STATE_DIR=str(root / "state"),
        VITERM_RELOAD_MACHINES_FILE=str(machines),
    )
    r = subprocess.run(
        [
            "/bin/zsh",
            "-f",
            bootstrap / "bin/viterm",
            "reload-gui",
            "--domain",
            domain,
            "--json",
            *flags,
        ],
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        check=False,
        timeout=105,
    )
    outcome = json.loads(r.stdout)
    results = outcome.get("attachments", [])
    check(len(results) == 1, "wrong number of selected attachment owners")
    rec = results[0]
    print(
        "supervisor",
        rec["outcome"],
        rec.get("detail"),
        rec.get("generation"),
        flush=True,
    )
    check(
        rec["outcome"] == expect and r.returncode == int(expect == "reopen_required"),
        "unconfirmed update decision",
    )
    return rec


def change_layout(root, app, observe, gui, first, clients, panes, arguments):
    check(
        len(arguments) in (2, 3),
        "packing needs BOOTSTRAP REPACKED_GUI [INCOMPATIBLE_GUI]",
    )
    launcher, balanced, *replaced = map(Path, arguments)
    pid = app.pid
    ui = SimpleNamespace(root=root, pid=pid, observe=observe)
    original = info(gui)
    domain = first["domain"]
    original_image = gui.stat()
    events = root / "events"
    sockets = Path.home() / ".local/share/wezterm"
    api = sockets / f"gui-sock-{pid}"
    stat = api.stat()
    check(
        api.is_socket() and os.path.samestat(image(pid).stat(), original_image),
        "wrong launch image or socket",
    )

    def selection():
        return root / ("selection." + str(state("reader")["window"]))

    def state(which):
        file = root / (which + ".json")
        return json.loads(file.read_text()) if file.is_file() else {}

    def focus(which):
        (root / "focus").write_text(which)
        wait_for(lambda: state(which).get("focused"), "focus request lost")
        return visible_origin(ui)

    def press(code, flags=0, n=1):
        pair = [f"{code}/1/{flags}", f"{code}/0/{flags}"]
        chords = pair * n
        for bit, key in [(131072, 56), (262144, 59), (1048576, 55)]:
            if flags & bit:
                chords.append(f"{key}/0")
        subprocess.run(
            [root / "observe", "front-keys", str(pid), *chords], check=True, timeout=18
        )

    def selected(n):
        if not selection().exists():
            return False
        fields = selection().read_text().split()
        return fields[0] == f"Spot-{n:03d}" and fields[2] == "search"

    def copy(n):
        subprocess.run(["/usr/bin/pbcopy"], input=b"before-copy", check=True, timeout=3)
        press(8, 1048576)
        wait_for(
            lambda: (
                subprocess.check_output(["/usr/bin/pbpaste"], timeout=3)
                == f"Spot-{n:03d}".encode()
            ),
            "wrong clipboard after switch",
            6,
        )

    def topology():
        return sorted((p["window_id"], p["tab_id"], p["pane_id"]) for p in panes())

    def sizes():
        return {p.name: p.stat().st_size for p in root.glob("resize.*")}

    def observe_service(rec):
        current = endpoint(pid, "inspect")
        check(original["build"] == first["host_build"], "launch build mismatch")
        for key in (
            "instance",
            "host_pid",
            "host_build",
            "host_fingerprint",
            "epoch",
            "views",
        ):
            check(
                first[key] == current[key] == rec[key],
                "changed attachment identity: " + key,
            )
        for key in ("engine_build", "generation", "renderer_pid", "engine_fingerprint"):
            check(rec[key] == current[key], "inconsistent receipt: " + key)
        check(
            os.path.samestat(original_image, image(pid).stat()),
            "new window owner image",
        )
        check(os.path.samestat(stat, api.stat()), "replaced client socket")
        check(clients() == [pid], "extra terminal client")
        check(topology() == initial, "different terminal layout")
        check(sizes() == initial_sizes, "swap resized a terminal")
        check(observe(pid) == initial_windows, "window, Space or activation changed")
        # A real request on the GUI's socket must still resolve these views.
        env = dict(os.environ, WEZTERM_UNIX_SOCKET=str(api))
        env["CHECK_MUX"] = str(root / "isolated.sock")
        env["CHECK_DOMAIN"] = domain
        env["CHECK_ROOT"] = str(root)
        env["CHECK_PANE"] = str(Path(__file__).with_name("pane.py"))
        result = subprocess.run(
            [
                root / "wezterm",
                "--config-file",
                Path(__file__).parent / "config/probe.lua",
                "cli",
                "--no-auto-start",
                "list",
                "--format",
                "json",
            ],
            capture_output=True,
            check=False,
            env=env,
            timeout=12,
        )
        check(
            result.returncode == 0 and len(json.loads(result.stdout)) == 8,
            "GUI-specific socket unusable",
        )
        wait_for(
            lambda: worker_children(pid, gui) == [rec["renderer_pid"]],
            "extra or missing renderer",
            8,
        )
        return current

    def marker(label, expected):
        _, pics = capture(root, observe, pid, label)
        file = pics[strip]
        colors = observe("fills", file)
        boxes = colors["boxes"]
        print(
            label,
            "measured fills",
            boxes,
            "reported rows",
            state("strip").get("counts"),
            flush=True,
        )
        check(
            all(b[-1] > 12 for b in boxes), "missing folded or individual painted tab"
        )
        check(
            state("strip")["counts"] == expected,
            "mismatch between measured rows and reported rows",
        )
        if output:
            for key, pic in pics.items():
                shutil.copyfile(
                    pic,
                    output
                    / (label + ("-strip" if key == strip else "-reader") + ".png"),
                )
        return colors, pics

    output = (
        Path(os.environ["CHECK_OBSERVATIONS"])
        if "CHECK_OBSERVATIONS" in os.environ
        else None
    )
    wait_for(
        lambda: state("strip").get("counts") == [6, 0] and state("reader"),
        "no fold or tabs do not fit the top row",
        12,
    )
    (root / "observe-reading").touch()
    strip, frame = focus("strip")
    reader, _ = focus("reader")
    check(reader != strip, "not two distinct native views")
    press(3, 393216)
    wait_for(lambda: selected(89), "search did not open")
    for n in (81, 73, 65, 57, 49, 45):
        press(36, n=8 if n != 45 else 4)
        wait_for(lambda n=n: selected(n), "wrong scrolled search occurrence", 7)
    copy(45)
    initial = topology()
    initial_sizes = sizes()
    initial_windows = observe(pid)

    def reload(outcome="committed", *flags):
        decision = supervisor(root, gui, launcher, domain, flags, outcome)
        return observe_service(decision) if outcome != "dry_run" else decision

    saved = reload("dry_run", "--dry-run")
    check(
        saved["generation"] == 0 and saved["engine_build"] == original["build"],
        "preflight changed the host",
    )
    base = reload()
    check(
        base["engine_build"] == original["build"] and base["generation"] == 1,
        "initial renderer missing",
    )
    old, pics = marker("original", [6, 0])
    x = [b[0] for b in old["boxes"]]
    check(
        x == sorted(x)
        and len(set(x)) == 6
        and max(b[1] for b in old["boxes"]) - min(b[1] for b in old["boxes"]) < 5,
        "original row not intact",
    )
    widths = [x[i] - x[i - 1] for i in range(1, len(x))] + [
        old["boxes"][-1][2] + 1 - x[-1]
    ]
    cuts = sorted((abs(sum(widths[:i]) - sum(widths[i:])), i) for i in range(1, 6))
    check(cuts[0][0] != cuts[1][0], "ambiguous split on observed widths")
    mid = cuts[0][1]
    new = replace(root, gui, balanced, "original")
    check(
        new["host_fingerprint"] == first["host_fingerprint"]
        and new["engine_fingerprint"] != base["engine_fingerprint"],
        "not a compatible renderer change",
    )
    active = reload()
    check(
        new["build"] == active["engine_build"]
        and active["renderer_pid"] != base["renderer_pid"],
        "no new program",
    )
    wait_for(
        lambda: state("strip")["counts"] == [mid, 6 - mid],
        "split differs from measured optimum",
        6,
    )
    now, after = marker("repacked", [mid, 6 - mid])
    check(
        observe(pics[reader], after[reader])["changed"] == 0 and selected(45),
        "changed search or scrolled pixels",
    )
    boxes = now["boxes"]
    check(
        max(b[3] for b in boxes[:mid]) < min(b[1] for b in boxes[mid:]),
        "repacked second row is not below the first",
    )
    check(
        [b[0] for b in boxes[mid:]] == sorted(b[0] for b in boxes[mid:]),
        "reordered tabs",
    )
    check(focus("strip")[0] == strip, "wrong tab window")
    view = state("strip")
    idx = next(
        i for i in range(5, mid - 1, -1) if view["tabs"][i + 1] != view["active"]
    )
    target = view["tabs"][idx + 1]
    b = boxes[idx]
    x = (b[0] + b[2] + 1) * frame["width"] / (2 * now["width"])
    y = (b[1] + b[3] + 1) * frame["height"] / (2 * now["height"])
    check(b[1] > max(t[3] for t in old["boxes"]), "click overlaps an old target")
    for kind in ("move", "down", "up"):
        point(ui, strip, kind, x, y)
        time.sleep(0.09)
    wait_for(
        lambda: state("strip")["active"] == target,
        "new hit region selected the wrong tab",
        6,
    )
    if output:
        current = state("strip")
        _, chosen = capture(root, observe, pid, "clicked")
        shutil.copyfile(chosen[strip], output / "activated-strip.png")
        (output / "packing.json").write_text(
            json.dumps(
                {
                    "window": int(strip),
                    "reader": int(reader),
                    "frame": frame,
                    "launch": original["build"],
                    "engine": new["build"],
                    "host_pid": pid,
                    "requested_point": [x, y],
                    "observed_slot": idx + 1,
                    "widths": widths,
                    "expected_split": mid,
                    "counts": current["counts"],
                    "previous_active": view["active"],
                    "active": current["active"],
                    "expected_tab": target,
                    "fill": b,
                    "measured_original": old,
                    "measured_repacked": now,
                    "times": {f.name: f.stat().st_mtime for f in output.glob("*.png")},
                }
            )
        )
    check(focus("reader")[0] == reader and selected(45), "lost original selection")
    copy(45)
    if replaced:
        incompatible = replace(root, gui, replaced[0], "balanced")
        check(
            incompatible["host_fingerprint"] != first["host_fingerprint"],
            "host edit ineffective",
        )
        refused = reload("reopen_required")
        req = request_for(refused)
        endpoint(pid, "update", **req)
        rejected = wait_for(
            lambda: final_answer(pid, req), "no decision for incompatible program"
        )
        check(
            rejected["status"] == "reopen_required",
            "host accepted incompatible program",
        )
        kept = observe_service(rejected)
        for key in (
            "generation",
            "engine_build",
            "activated_at_ms",
            "engine_fingerprint",
            "renderer_pid",
        ):
            check(kept[key] == active[key], "rejected update changed " + key)
        copy(45)
    press(36)
    wait_for(lambda: selected(44), "next search match changed", 5)
    copy(44)
    time.sleep(2.25)
    report = runpy.run_path(str(launcher / "scripts/viterm-perf.py"))
    segments = report["launches"](events)
    print(
        "metric intervals",
        [(s.get("generation"), s["engine"], len(s["sets"])) for s in segments],
        flush=True,
    )
    check(
        [s["engine"] for s in segments]
        == [original["build"], original["build"], new["build"]],
        "incorrect metrics attribution",
    )
    for s, live in zip(segments[1:], [base, active]):
        check(
            s["generation"] == live["generation"]
            and s["host"] == original["build"]
            and s["pid"] == pid
            and s["digest"] == live["engine_fingerprint"],
            "wrong metric identity",
        )
    check(len(segments[-1]["sets"]) >= 2, "no measurements on replacement engine")
    print(
        "PASS measured widths",
        widths,
        "split",
        mid,
        "clicked",
        idx + 1,
        "copied occurrences 45, 44, activation count",
        len(segments) - 1,
    )


def repeated_pair(reports, generation):
    # Input arrived after the first view. Both complete batches must
    # belong to the accepted worker and contain the very same two views.
    first, second = reports[:2], reports[2:4]
    views = {v for _, v, _ in first}
    return (
        len(views) == 2
        and views == {v for _, v, _ in second}
        and all(g == generation for g, _, _ in first + second)
        and len({serial for _, _, serial in first + second}) == 4
    )


def paired_windows(root, app, gui, observe, first, clients, candidate):
    """Withhold the second completed view at the real renderer boundary."""
    pid = app.pid

    def controls():
        return {
            file.stem: json.loads(file.read_bytes())
            for file in root.glob("strip-*.json")
        }

    def fits(expected):
        data = controls()
        return len(data) == 2 and all(r["counts"] == expected for r in data.values())

    def current(label):
        state, pics = capture(root, observe, pid, label)
        check(len(pics) == 2 and state == starting, "not the same two displayed views")
        return pics

    def delta(a, b):
        check(a.keys() == b.keys(), "native view changed")
        return [observe(a[key], b[key])["changed"] for key in sorted(a)]

    def expect_unchanged(a, b):
        check(not any(delta(a, b)), "a window changed before the whole set was ready")

    def begin(info):
        req = request_for(info)
        start = endpoint(pid, "update", **req)
        check(start["status"] == "waiting", "attempt did not start")
        return req

    def decision(req):
        return wait_for(lambda: final_answer(pid, req), "no owner decision", 36)

    def send(code):
        subprocess.run(
            [root / "observe", "front-keys", str(pid), f"{code}/1", f"{code}/0"],
            check=True,
            timeout=8,
        )

    wait_for(lambda: fits([6, 0]), "expected two full first rows", 15)
    starting, baseline = capture(root, observe, pid, "baseline")
    # Negative control. Deliberately change the first window only, and
    # demonstrate that the exact comparison below rejects this real display.
    (root / "partial").write_text(min(controls()))

    def partial():
        pics = current("partial")
        return pics if sum(v > 0 for v in delta(baseline, pics)) == 1 else None

    one = wait_for(partial, "could not create a real one-window change", 9)
    try:
        expect_unchanged(baseline, one)
    except RuntimeError as err:
        check("before the whole set" in str(err), "wrong early-display rejection")
    else:
        raise RuntimeError("early one-window display was not detected")
    (root / "partial").unlink()
    wait_for(
        lambda: not any(delta(baseline, current("restored"))),
        "control did not restore original appearance",
        9,
    )
    old = decision(begin(first))
    check(
        old["status"] == "committed" and old["renderer_pid"] and fits([6, 0]),
        "initial renderer failed",
    )
    expect_unchanged(baseline, current("embedded-to-worker"))
    new = replace(root, gui, Path(candidate), "original")
    check(
        new["host_fingerprint"] == old["host_fingerprint"]
        and new["engine_fingerprint"] != old["engine_fingerprint"],
        "candidate mismatch",
    )
    block = root / "withhold"
    (root / "observe-batch").touch()

    def completed(worker):
        f = root / f"completed-{worker}"
        if not f.is_file():
            return []
        return [
            tuple(map(int, r.split()))
            for r in f.read_text().splitlines()
            if len(r.split()) == 3
        ]

    def withheld():
        ids = [
            child for child in worker_children(pid, gui) if child != old["renderer_pid"]
        ]
        check(len(ids) <= 1, "extra candidates")
        if not ids or not completed(ids[0]):
            return None
        check(len(completed(ids[0])) == 1, "candidate did not withhold one window")
        return ids[0]

    for fail in [True, False]:
        block.touch()
        req = begin(old)
        blocked = wait_for(withheld, "no completed first frame from the candidate", 21)
        try:
            state = endpoint(pid, "inspect")
            check(
                state["renderer_pid"] == old["renderer_pid"]
                and state["generation"] == old["generation"]
                and fits([6, 0]),
                "early installation or layout",
            )
            expect_unchanged(baseline, current("partial-reply"))
            if fail:
                import signal

                check(withheld() == blocked, "fixture candidate changed")
                os.kill(blocked, signal.SIGKILL)
            else:
                origin = str(observe("front", pid))
                send(7)
                source = wait_for(
                    lambda: recipient(root, b"x"),
                    "old renderer stopped serving input",
                )

                def typed(baseline=baseline, origin=origin):
                    candidate = current("pending-output")
                    change = observe(baseline[origin], candidate[origin])
                    if change["changed"] and sum(n > 0 for n in delta(baseline, candidate)) == 1:
                        # The folded group has a solid red fill at the top
                        # of the first row. Green also occurs in the PTY.
                        tab_top = observe("fills", candidate[origin])["boxes"][0][1]
                        if change["bounds"][3] < tab_top:
                            return candidate
                    return None

                observed = wait_for(typed, "old renderer never painted the input", 10)
                original = baseline
                baseline = current("new-output")
                expect_unchanged(observed, baseline)
                check(
                    withheld() == blocked and fits([6, 0]),
                    "incomplete generation escaped while typing",
                )
        finally:
            block.unlink(missing_ok=True)
        answer = decision(req)
        if fail:
            check(
                answer["status"] == "aborted_old_retained"
                and answer["renderer_pid"] == old["renderer_pid"],
                "one completion was enough to select a dead candidate",
            )
            expect_unchanged(baseline, current("dead-candidate"))
            old = answer
    check(
        answer["status"] == "committed"
        and answer["renderer_pid"] == blocked
        and answer["engine_build"] == new["build"]
        and answer["views"] == 2,
        "did not install both views",
    )
    reports = completed(blocked)
    check(
        repeated_pair(reports, answer["generation"]),
        "input did not invalidate both original tickets",
    )
    wait_for(lambda: fits([2, 4]), "both returned layouts were not installed", 6)
    painted = current("complete")
    check(all(delta(baseline, painted)), "new appearance missing on one window")
    for name, pic in painted.items():
        before = observe("fills", baseline[name])["boxes"]
        after = observe("fills", pic)["boxes"]
        tab_top = min(before[0][1], after[0][1])
        change = observe(baseline[name], pic)
        check(
            tab_top > 0 and change["bounds"][1] >= tab_top,
            "terminal pixels changed above the updated tab bar",
        )
        if name == origin:
            # The pre-input picture must fail that same check. Otherwise
            # the comparison never exercised the newly typed content.
            old = observe(original[name], pic)
            check(old["changed"] and old["bounds"][1] < tab_top, "missing input control")
        check(
            all(b[-1] for b in before + after)
            and min(b[1] for b in after[2:]) > max(b[3] for b in before)
            and max(b[3] for b in after[:2]) < min(b[1] for b in after[2:]),
            "visible layout did not match new geometry",
        )
    send(16)
    wait_for(
        lambda: recipient(root, b"xy") == source,
        "post-commit input missing, repeated or delivered to another pane",
    )
    check(
        clients() == [pid] and worker_children(pid, gui) == [blocked],
        "owner or worker leak",
    )
    print(
        "PASS withheld second image, early-window control, candidate loss and input-triggered full repaint"
    )
