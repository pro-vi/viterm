"""Black-box checks for the windowless macOS renderer. Only in checks-vm."""

import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
PANE = ("/usr/bin/python3", "-B", str(HERE / "pane.py"))

DIALOGS = ("interactions", "callbacks", "callback-collision")
# The two modes reuse an overlay but have different key bindings.
MODE_KEYS = {
    "deferred-copy-direct": "copy",
    "deferred-copy-swap": "copy",
    "deferred-search-direct": "search",
    "deferred-search-swap": "search",
}
# The sibling may already be in copy mode, or switch to it before
# the next click returns to the first split.
SIBLING_MODES = {"deferred-overlay-other": "copy", "deferred-overlay-back": "search"}
LATER_KEYS = {"deferred-later-leader": "leader", "deferred-later-table": "table"}
DEFERRED_INPUT = (
    *LATER_KEYS,
    *MODE_KEYS,
    *SIBLING_MODES,
    "deferred-input",
    "deferred-search",
    "deferred-search-click",
    "deferred-tab",
    "deferred-switch-paste",
    "deferred-press-stay",
    "deferred-press-moved",
    "deferred-second-stay",
    "deferred-second-moved",
    "deferred-switch-moved",
    "deferred-press-resized",
    "deferred-second-resized",
    "deferred-overlay-resized",
    "deferred-close-paste",
    "deferred-confirm-live",
    "deferred-confirm-lost",
    "deferred-close-split",
    "deferred-close-dialog",
    "split-drag",
    "split-chord",
    "split-shift",
    "split-reporting",
    "deferred-clicks",
    "deferred-history",
)
REGISTRIES = ("registry-palette", "registry-launcher", "registry-actions")
PANELS = (*DEFERRED_INPUT, *REGISTRIES, "panels", "character", "pane-labels", "quick-select", "debug", "launcher")
SELECTORS = (
    "selectors",
    "picker-direct",
    "cards-direct",
    "deferred-card",
    "deferred-filter",
)
COMMANDS = ("command-view", "command-direct", "command-search", "command-retirement")
TARGETS = ("link-target", "wrapped-target")
SHADERS = ("shader", "animated", "pane-shader", "lantern")
NATIVE_INPUT = (
    "drag",
    "replay",
    "hover",
    "repeat",
    "dead-key",
    "pinyin",
    "pinyin-display",
    "shortcut-paste",
    "focus-loss",
)
GROUPS = (
    "group-popup",
    "group-hints",
    "group-expand",
    "group-grid",
    "group-expand-fit",
)
HISTORY = ("active-overlap", "grow-direct", "grow-worker")
READING = (
    "reading",
    "reading-stepped",
    "reading-media",
    "reading-bursts",
    "reading-native",
    "reading-native-bursts",
)
FULLSCREEN = (
    "native",
    "desktop",
    "background",
    "background-lua",
    "native-lua",
    "native-held",
)
WINDOW_CASES = (
    *DIALOGS,
    *PANELS,
    *SELECTORS,
    *COMMANDS,
    *TARGETS,
    *SHADERS,
    *NATIVE_INPUT,
    *GROUPS,
    *READING,
    *HISTORY,
    *FULLSCREEN,
    "group",
    "input",
    "desktop-origin",
    "leave-native",
    "leave-desktop",
    "background-control",
    "background-cursor",
    "death",
    "owner-death",
    "minimized",
    "output",
    "identity",
    "topology",
    "busy-host",
    "stale-socket",
    "closed-input",
    "closed-input-gui",
    "wrapped-process",
    "tab-fit",
    "tab-fit-one",
    "tab-fit-seven",
    "packing",
    "pair",
    "keys-legacy",
    "keys-uncomposed",
    "keys-split",
    "keys-direct",
    "measure-uptime",
    "measure-paced-direct",
    "measure-paced-split",
    "measure-paced-swaps",
    "measure-paced-delayed",
    "measure-direct",
    "measure-split",
    "measure-swaps",
    "measure-delayed",
    "attach-many",
    "late-attach",
    "projects",
    "projects-peer",
    "character-silent",
)


def check(value, message):
    if not value:
        raise RuntimeError(message)


def descriptor_isolation(root, gui):
    def holds(pid, name):
        recorded = subprocess.run(
            ["/usr/sbin/lsof", "-nP", "-a", "-p", str(pid), "-Fpf", name],
            check=False,
            timeout=8,
            capture_output=True,
        )
        check(
            recorded.returncode in (0, 1) and not recorded.stderr,
            "descriptor check failed",
        )
        return b"p" + str(pid).encode() in recorded.stdout.splitlines()

    stream, child = socket.socketpair()
    with stream, child, (root / "unrelated").open("wb") as marker:
        stream.settimeout(40)
        engine = subprocess.Popen(
            [gui, "--gui-engine"],
            cwd=root,
            stdin=child,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            pass_fds=(marker.fileno(),),
        )
        try:
            child.close()
            with stream.makefile("rb") as fp:
                size = int.from_bytes(fp.read(4), "big")
                check(0 < size <= 4096, "missing renderer response")
                check("Hello" in json.loads(fp.read(size)), "unexpected handshake")
            check(holds(os.getpid(), marker.name), "test file not open in parent")
            check(not holds(engine.pid, marker.name), "renderer kept unrelated file")
            check(engine.poll() is None, "renderer exited before verification")
            stream.shutdown(socket.SHUT_WR)
            check(engine.wait(timeout=8) != 0, "renderer accepted incomplete handshake")
        finally:
            stop(engine)
    print("PASS unrelated file closed before rendering, private channel intact")


def transport(root, gui):
    descriptor_isolation(root, gui)
    # Normal startup would read this config, write a marker and open a window.
    marker = root / "loaded"
    env = {
        **os.environ,
        "WEZTERM_CONFIG_FILE": str(HERE / "config" / "probe.lua"),
        "TEST_GUI_CONFIG_MARKER": str(marker),
    }
    proc = subprocess.run(
        [gui, "--check-gui-engine"],
        cwd=root,
        env=env,
        check=False,
        capture_output=True,
        text=True,
        timeout=55,
    )
    check(proc.returncode == 0, f"surface transfer failed ({proc.returncode})")
    match = re.fullmatch(
        r"Renderer (\d+) returned independent red and blue images\. Child exited\.\s*",
        proc.stdout,
    )
    check(match, "did not observe both pixels after renderer exit")
    check(not marker.exists(), "test unexpectedly initialized user config")
    sock = Path.home() / ".local/share/wezterm" / ("gui-sock-" + match[1])
    check(not sock.exists(), "windowless engine left a GUI socket")
    invalid = subprocess.run(
        [gui, "--gui-engine"],
        stdin=subprocess.DEVNULL,
        env=env,
        cwd=root,
        check=False,
        capture_output=True,
        timeout=10,
    )
    check(
        invalid.returncode and b"GUI engine:" in invalid.stderr,
        "child mode accepted an unconnected stream",
    )
    print("PASS Metal images survived worker exit, missing channel refused")


def scene(root, gui):
    check_gui = subprocess.run(
        [gui, "--check-window-scene"],
        cwd=root,
        check=False,
        capture_output=True,
        text=True,
        timeout=60,
    )
    check(check_gui.returncode == 0, f"scene render failed ({check_gui.returncode})")
    match = re.fullmatch(
        r"Terminal scene rendered: (\d+) text pixels, restored exactly\s*",
        check_gui.stdout,
    )
    check(match and int(match[1]) > 0, "no terminal ink, or round trip not verified")
    print(
        "PASS scrolled terminal and selection, restored", int(match[1]), "text pixels"
    )


POLL_INTERVAL = 0.08


def wait_for(predicate, message, timeout=40):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        found = predicate()
        if found:
            return found
        time.sleep(POLL_INTERVAL)
    raise RuntimeError(message)


def endpoint(pid, action, *, hold=None, **params):
    sent = time.monotonic()
    sock = Path.home() / ".local/share/wezterm" / ("engine-control-" + str(pid))
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(6)
        s.connect(str(sock))
        s.sendall(json.dumps(dict(op=action, **params)).encode() + b"\n")
        with s.makefile("rb") as fp:
            packet = fp.readline(8192)
            check(
                bool(packet),
                f"owner closed {action} without a receipt after {time.monotonic() - sent:.3f}s",
            )
            out = json.loads(packet)
        check(out.get("host_pid") == pid, "wrong control peer")
        if hold is not None:
            hold.enter_context(s.dup())
        return out


def stop(process):
    address = Path.home() / ".local/share/wezterm" / f"engine-control-{process.pid}"
    owned = None
    if process.poll() is None and address.is_socket():
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                s.settimeout(0.5)
                s.connect(str(address))
                if s.getsockopt(0, 2) == process.pid:
                    owned = address.lstat()
        except OSError:
            pass
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(6)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
    if owned is not None:
        try:
            if os.path.samestat(owned, address.lstat()):
                address.unlink()
        except FileNotFoundError:
            pass


def report(out):
    print(
        "generation",
        out["generation"],
        "views",
        out["views"],
        out["status"],
        out["reason"],
        flush=True,
    )


def observer(root):
    tool = root / "observe"
    cached = os.environ.get("CHECK_OBSERVER")
    if cached:
        shutil.copy2(cached, tool)
    else:
        subprocess.run(
            [
                "/usr/bin/clang",
                "-fobjc-arc",
                "-framework",
                "Cocoa",
                "-framework",
                "Carbon",
                "-framework",
                "CoreGraphics",
                HERE / "observe.m",
                "-o",
                tool,
            ],
            check=True,
            timeout=40,
        )
    bound = set()

    def invoke(*args):
        data = json.loads(subprocess.check_output([tool, *map(str, args)], timeout=10))
        if len(args) == 1 and bound:
            data["windows"] = {
                wid: info for wid, info in data["windows"].items() if wid in bound
            }
        return data

    invoke.identities = bound
    return invoke


def observer_for_pid(root, pid):
    return json.loads(subprocess.check_output([root / "observe", str(pid)], timeout=5))


def capture(root, observe, pid, label):
    state = observe(pid)
    files = {}
    for wid, item in state["windows"].items():
        if not item["visible"]:
            continue
        out = root / (label + "-" + wid + ".png")

        def capture_this_window(wid=wid, out=out):
            result = subprocess.run(
                ["/usr/sbin/screencapture", "-x", "-o", "-l" + wid, out],
                check=False,
                capture_output=True,
                timeout=10,
            )
            if result.returncode == 0:
                return True
            print(
                "capture unavailable",
                label,
                wid,
                "before",
                state,
                "now",
                observe(pid),
                flush=True,
            )
            check(
                observe(pid) == state,
                "lost or moved a native window before observation",
            )
            return False

        wait_for(
            capture_this_window, "native window never produced a readable image", 4
        )
        files[wid] = out
    proof = os.getenv("CHECK_CAPTURE_EVIDENCE")
    if proof and os.getenv("CHECKS_VM") == "1":
        wanted = {
            "pair": {
                "baseline",
                "partial",
                "partial-reply",
                "dead-candidate",
                "new-output",
                "complete",
            },
            "reading-media": {
                "search-before-occurrence",
                "search-after-occurrence",
                "search-later-occurrence",
            },
            "selectors": {
                "picker-drill-before",
                "picker-drill-after",
                "cards-filter-before",
                "cards-filter-after",
                "selected-card",
            },
            "projects": {
                "project-before",
                "project-after",
                "workspace-filter-before",
                "workspace-filter-after",
            },
            "command-view": {"nested-search-before", "nested-search-after"},
            "pinyin": {"unmarked", "marked-opened"},
            "pinyin-display": {"unmarked", "marked-opened", "choosing", "confirmed", "literal-after-swap", "literal-direct", "preedit-direct"},
            "pane-shader": {"reference", "filtered", "disabled"},
            "lantern": {"lantern-idle-before", "lantern-idle-after"},
            "background-lua": {"start", "result2"},
            "background-control": {"start", "control2"},
            "background-cursor": {"start", "result2"},
            "late-attach": {"typed-x", "retained-x", "typed-xy"},
            "native-lua": {"start", "result2"},
            "desktop": {"start", "result2"},
            "output": {"streaming", "result1", "result2", "advancing1", "advancing2"},
        }
        if label in wanted.get(proof, set()):
            folder = Path(os.environ["CHECK_OBSERVATIONS"])
            with (folder / "captures.jsonl").open("a") as index:
                for number, file in files.items():
                    dst = folder / file.name
                    if dst.exists():
                        continue
                    shutil.copyfile(file, dst)
                    print(
                        json.dumps(
                            {
                                "pid": pid,
                                "number": int(number),
                                "name": dst.name,
                                "frame": state["windows"][number],
                                "active_space": state["active"],
                                "front": state["front"],
                                "captured": file.stat().st_mtime,
                            }
                        ),
                        file=index,
                    )
    check(files, "no visible fixture window")
    return state, files


def keys(pid, *events):
    subprocess.run(
        ["/usr/bin/osascript", "-l", "JavaScript", HERE / "keys.js", str(pid), *events],
        check=True,
        timeout=12,
    )


def worker_children(parent, gui):
    values = subprocess.run(
        ["/usr/bin/pgrep", "-P", str(parent)],
        check=False,
        capture_output=True,
        text=True,
        timeout=4,
    )
    check(values.returncode in (0, 1), "cannot enumerate child processes")
    children = []
    for raw in values.stdout.split():
        pid = int(raw)
        # Only this test's direct children, at this trial's unique executable.
        result = subprocess.run(
            ["/bin/ps", "-o", "ppid=,command=", "-p", str(pid)],
            text=True,
            check=False,
            capture_output=True,
            timeout=4,
        )
        if result.returncode:
            continue
        fields = result.stdout.strip().split(None, 1)
        if len(fields) != 2 or fields[0] != str(parent):
            continue
        binary, sep, mode = fields[1].rpartition(" ")
        if sep and mode == "--gui-engine":
            same = Path(binary).resolve() == gui.resolve()
            if binary != str(gui):
                print("worker path comparison", {"literal": False, "resolved": same})
            check(same, "unexpected renderer executable")
            children.append(pid)
    return children


def death_case(root, app, gui, first, observe, pictures, clients):
    pid = app.pid

    keys(pid, "7/1")
    try:
        wait_for(
            lambda: any(f.read_bytes() == b"x" for f in root.glob("input.*")),
            "test input did not start",
        )
        start = endpoint(pid, "update", **request_for(first))
        check(start["status"] == "waiting", "candidate launch")

        def blocked():
            current = endpoint(
                pid, "query", instance=start["instance"], request=start["request"]
            )
            if current["reason"] == "waiting for a key release":
                return worker_children(pid, gui)

        kids = wait_for(blocked, "failed to identify held candidate", 14)
        check(len(kids) == 1, "extra candidate")
        check(kids == worker_children(pid, gui), "candidate changed")
        os.kill(kids[0], signal.SIGKILL)
        expired = wait_for(
            lambda: final_answer(pid, start), "candidate death not observed", 10
        )
        report(expired)
        check(
            expired["status"] == "aborted_old_retained" and not expired["renderer_pid"],
            "candidate death affected the old owner",
        )
    finally:
        keys(pid, "7/0")
    request = request_for(expired)
    start = endpoint(pid, "update", **request)
    done = wait_for(lambda: final_answer(pid, start), "no retry after candidate death")
    check(done["status"] == "committed", "fresh attempt did not commit")
    current = done["renderer_pid"]
    previous, installed = capture(root, observe, pid, "installed")
    check(worker_children(pid, gui) == [current], "unexpected worker identity")
    os.kill(current, signal.SIGKILL)

    def recovered():
        state = endpoint(pid, "inspect")
        return (
            state["instance"] == done["instance"]
            and state["generation"] == 0
            and state["renderer_pid"] is None
            and state["engine_build"] == first["host_build"]
            and state["next_request"] == done["next_request"]
        )

    wait_for(recovered, "active renderer did not return to the embedded engine", 10)
    check(final_answer(pid, request) == done, "recovery rewrote the completed request")
    check(
        endpoint(pid, "update", **request) == done,
        "duplicate request lost the original decision",
    )
    check(recovered() and not worker_children(pid, gui), "a retry started a new worker")
    keys(pid, "16/1", "16/0")

    def live():
        state, updated = capture(root, observe, pid, "recovered")
        check(state == previous, "recovery replaced the native window")
        return any(
            observe(installed[wid], pic)["changed"] for wid, pic in updated.items()
        )

    wait_for(live, "embedded renderer not painting after active worker exit", 7)
    check(clients() == [pid], "changed attachment during recovery")
    check(
        b"".join(f.read_bytes() for f in root.glob("input.*")) == b"xy",
        "input replayed",
    )
    print(
        "PASS candidate death, active renderer death, original windows kept typing and painting"
    )


def owner_death(root, app, gui, first, clients, panes, launch, env, events):
    """The window guarantee ends with the owner. The remote programs do not."""

    def programs():
        return sorted(f.name for f in root.glob("input.*"))

    start = programs()
    layout = sorted(p["pane_id"] for p in panes())
    check(len(start) == len(layout) == 2, "missing test programs")
    req = request_for(first)
    endpoint(app.pid, "update", **req)
    current = wait_for(lambda: final_answer(app.pid, req), "no active renderer")
    check(current["status"] == "committed", "could not start renderer")
    keys(app.pid, "7/1")

    def received():
        return b"".join(sorted(f.read_bytes() for f in root.glob("input.*")))

    wait_for(lambda: received() == b"x", "synthetic held key not delivered", 8)
    ticket = request_for(current)
    endpoint(app.pid, "update", **ticket)

    def waiting():
        decision = endpoint(
            app.pid, "query", request=ticket["request"], instance=ticket["instance"]
        )
        if decision.get("reason") != "waiting for a key release":
            return None
        workers = worker_children(app.pid, gui)
        return (
            workers
            if len(workers) == 2 and current["renderer_pid"] in workers
            else None
        )

    children = wait_for(waiting, "no separate pending worker", 12)
    directory = Path.home() / ".local/share/wezterm"
    files = {}
    for role in ("engine-control", "gui-sock"):
        addr = directory / f"{role}-{app.pid}"
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(3)
            sock.connect(str(addr))
            check(
                sock.getsockopt(0, 2) == app.pid, "endpoint not owned by this fixture"
            )
            files[addr] = addr.lstat()
    check(app.poll() is None and waiting() == children, "owner identity changed")
    app.kill()
    app.wait(6)
    for f, inode in files.items():
        if f.exists() and os.path.samestat(f.lstat(), inode):
            f.unlink()

    def exited():
        for child in children:
            try:
                os.kill(child, 0)
            except ProcessLookupError:
                continue
            return False
        return True

    wait_for(exited, "renderer survived loss of the private connection", 12)
    wait_for(lambda: not clients(), "dead attachment left a mux client", 10)
    check(
        layout == sorted(p["pane_id"] for p in panes())
        and start == programs()
        and received() == b"x",
        "lost programs or replayed input",
    )
    replacement = subprocess.Popen(
        launch,
        env=env,
        cwd=root,
        stdin=subprocess.DEVNULL,
        stdout=events,
        stderr=events,
    )
    try:

        def ready():
            check(replacement.poll() is None, "replacement owner exited")
            try:
                r = endpoint(replacement.pid, "inspect")
                return r if r["views"] == 2 and r["epoch"] else None
            except (OSError, ValueError):
                return None

        fresh = wait_for(ready, "fresh launch not attached")
        check(
            fresh["instance"] != current["instance"] and fresh["generation"] == 0,
            "reused old owner or generation",
        )
        result = endpoint(replacement.pid, "update", **ticket)
        check(
            result["status"] == "outcome_unknown"
            and result["generation"] == 0
            and result["next_request"] == fresh["next_request"],
            "old launch authorized an update",
        )
        check(not worker_children(replacement.pid, gui), "old intent started a child")
        check(clients() == [replacement.pid], "expected one fresh owner")
        keys(replacement.pid, "16/1", "16/0")
        wait_for(
            lambda: received() == b"xy" and programs() == start,
            "fresh owner did not reach the original programs",
            8,
        )
        print(
            "PASS active and pending workers exited with the owner, fresh connection retained programs and refused old intent"
        )
    finally:
        stop(replacement)


def request_for(state, timeout=30000):
    return {
        "instance": state["instance"],
        "request": state["next_request"],
        "epoch": state["epoch"],
        "timeout_ms": timeout,
    }


def final_answer(pid, request):
    result = endpoint(
        pid, "query", instance=request["instance"], request=request["request"]
    )
    report_state = result["status"]
    return (
        result
        if report_state not in ("waiting", "staging", "submitted", "outcome_unknown")
        else None
    )


def identity_case(root, app, gui, first, observe, initial):
    pid = app.pid
    stale = request_for(first)
    stale["epoch"] += 1
    bad = endpoint(pid, "update", **stale)
    check(
        bad["status"] == "aborted_old_retained" and not worker_children(pid, gui),
        "stale attachment was accepted",
    )
    auth = request_for(bad)
    # Move the complete test bundle aside. Leaving its old resource seal
    # beside an unrelated signed executable invalidates the negative control.
    original = root / "WezTerm.app" if gui.parent.name == "MacOS" else gui
    check(
        original.parent == root and gui.is_relative_to(root), "unexpected installation"
    )
    saved = root / "rollback" / original.name
    saved.parent.mkdir()
    original.rename(saved)
    try:
        gui.parent.mkdir(exist_ok=True, parents=True)
        shutil.copyfile("/usr/bin/true", gui)
        gui.chmod(0o700)
        subprocess.run(
            ["/usr/bin/codesign", "--verify", "--strict", gui], check=True, timeout=10
        )
        endpoint(pid, "update", **auth)
        rejected = wait_for(
            lambda: final_answer(pid, auth), "missing refusal for foreign executable"
        )
        report(rejected)
        check(
            rejected["status"] == "reopen_required" and rejected["generation"] == 0,
            "different signing requirement allowed",
        )
    finally:
        if original.exists():
            original.rename(root / "rejected")
        saved.rename(original)
    check(
        observe(pid) == initial and not worker_children(pid, gui),
        "incompatible trial changed GUI",
    )
    args = request_for(rejected)
    # Drop the response at the client and rejoin by the original request.
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.connect(
            str(Path.home() / ".local/share/wezterm" / ("engine-control-" + str(pid)))
        )
        s.sendall(json.dumps(dict(op="update", **args)).encode() + b"\n")
    previous = []

    def rejoin():
        current = endpoint(
            pid, "query", instance=args["instance"], request=args["request"]
        )
        state = (
            current["status"],
            current["reason"],
            current["next_request"] - args["request"],
        )
        if not previous or state != previous[-1]:
            print("rejoin", state, flush=True)
            previous.append(state)
        return (
            current
            if current["status"]
            not in ("waiting", "staging", "submitted", "outcome_unknown")
            else None
        )

    joined = wait_for(rejoin, "owner did not retain a lost reply")
    report(joined)
    check(
        joined["status"] == "committed" and endpoint(pid, "update", **args) == joined,
        "lost commit acknowledgement repeated the transition",
    )
    check(
        worker_children(pid, gui) == [joined["renderer_pid"]],
        "worker leak after lost reply",
    )
    check(observe(pid) == initial, "identity checks changed the GUI")
    print(
        "PASS stale attachment refused, foreign signature refused, lost reply recovered"
    )


def topology_case(root, app, first, cli, clients):
    pid = app.pid
    keys(pid, "7/1")
    try:
        wait_for(
            lambda: any(f.read_bytes() == b"x" for f in root.glob("input.*")),
            "initial key",
        )
        request = request_for(first)
        endpoint(pid, "update", **request)

        def blocked():
            current = endpoint(
                pid, "query", instance=first["instance"], request=request["request"]
            )
            return current if current["reason"] == "waiting for a key release" else None

        ready = wait_for(blocked, "group was not blocked by its active window")
        competing = endpoint(pid, "update", **request_for(ready))
        check(competing["status"] == "busy", "host let competing attempts start")
        cli("spawn", "--new-window", "--", *PANE)
        wait_for(lambda: endpoint(pid, "inspect")["views"] == 3, "third window missing")
        check(blocked() and clients() == [pid], "connection changed while waiting")
    finally:
        keys(pid, "7/0")
    committed = wait_for(lambda: final_answer(pid, request), "view set remained stale")
    report(committed)
    check(
        committed["status"] == "committed" and committed["views"] == 3,
        "did not commit the actual set of windows",
    )
    check(len(observer_for_pid(root, pid)["windows"]) == 3, "native window count")
    print("PASS new window required its own frame, competing request refused")


def inputs_by_pane(root):
    return {p: data for p in root.glob("input.*") if (data := p.read_bytes())}


def recipient(root, expected):
    received = inputs_by_pane(root)
    if list(received.values()) == [expected]:
        return next(iter(received))
    return None


def connecting_window(app, observe):
    check(app.poll() is None, "GUI exited while connecting")
    try:
        state = endpoint(app.pid, "inspect")
    except OSError:
        return None
    if state["views"] != 1:
        return None
    check(state["epoch"] is None, "connection completed before window registration")
    windows = observe(app.pid)["windows"]
    if len(windows) == 1 and next(iter(windows.values()))["visible"]:
        return state, windows
    return None


def late_attach(root, app, observe, clients, first, windows):
    wid, = windows

    def frame(expected, label="connecting"):
        native, pictures = capture(root, observe, app.pid, label)
        if not native["front"] or native["windows"].keys() != windows.keys():
            return None
        picture = pictures[wid]
        boxes = observe("fills", picture)["boxes"]
        echo = "".join(key for key, box in zip("xy", boxes[4:]) if box[-1])
        return picture if boxes[1][-1] and echo == expected else None

    wait_for(lambda: clients() == [app.pid], "GUI never joined the server")
    # Give the disposable window keyboard focus before testing its first key.
    activate = (
        "ObjC.import('AppKit');"
        f"$.NSRunningApplication.runningApplicationWithProcessIdentifier({app.pid})"
        ".activateWithOptions(3)"
    )
    subprocess.run(
        ["osascript", "-l", "JavaScript", "-e", activate],
        check=True, capture_output=True, timeout=12,
    )
    wait_for(lambda: frame(""), "attached terminal content did not appear in the connection window")
    keys(app.pid, "7/1", "7/0")
    pane = wait_for(lambda: recipient(root, b"x"), "no input before the first update")
    wait_for(lambda: frame("x"), "first key did not paint")
    before = frame("x", "typed-x")
    check(before, "first key disappeared")
    live = endpoint(app.pid, "inspect")
    check(live["instance"] == first["instance"], "window host changed on attach")
    check(live["epoch"], "window accepts input but still reports no connection")
    request = request_for(live)
    endpoint(app.pid, "update", **request)
    done = wait_for(lambda: final_answer(app.pid, request), "first update stalled")
    check(
        done["status"] == "committed" and done["epoch"] == live["epoch"],
        "first update failed",
    )
    retained = frame("x", "retained-x")
    check(retained and not observe(before, retained)["changed"], "first update changed pixels")
    keys(app.pid, "16/1", "16/0")
    wait_for(lambda: recipient(root, b"xy") == pane, "input changed destination")
    wait_for(lambda: frame("xy"), "second key did not paint")
    check(frame("xy", "typed-xy"), "updated terminal did not retain both keys")
    check(clients() == [app.pid], "connection replaced")
    current = endpoint(app.pid, "inspect")
    check(
        current["epoch"] == live["epoch"]
        and current["renderer_pid"] == done["renderer_pid"]
        and current["renderer_pid"] is not None,
        "lost renderer or connection after update",
    )
    print(
        "PASS window registered before connection, first update kept window, pixels and PTY",
        wid, pane.name,
    )


def stream_counter(boxes):
    blue, *digits = boxes[3:]
    x, top, edge, bottom, count = blue
    if not count:
        return None
    cell, height = edge - x + 1, bottom - top + 1
    high, remainder = divmod(digits[0][0] - x, cell)
    if remainder or not 0 <= high <= 31 or digits[1][0] != x:
        return None
    value = high << 10
    for n, (left, first, right, last, area) in enumerate(digits):
        width, remainder = divmod(right - left + 1, cell)
        if (
            remainder or not 1 <= width <= 32 or area != count * width
            or first != bottom + n * height + 1
            or last != first + height - 1
        ):
            return None
        value += (width - 1) << (5 * n)
    return value


def stream_frames(pictures, observe, previous):
    values = {wid: stream_counter(observe("fills", pic)["boxes"]) for wid, pic in pictures.items()}
    check(
        values.keys() == previous.keys() and len(values) == 2
        and all(n and n > previous[wid] for wid, n in values.items()),
        "missing, invalid or frozen output marker in a terminal window",
    )
    return values


def input_case(root, app, first):
    pid = app.pid

    def marker():
        return sum(f.stat().st_size for f in root.glob("resize.*"))

    before = marker()
    keys(pid, "7/1")
    try:
        target = wait_for(lambda: recipient(root, b"x"), "first key unavailable", 6)
        req = {"instance": first["instance"], "request": first["next_request"]}
        start = endpoint(pid, "update", epoch=first["epoch"], timeout_ms=12000, **req)
        check(start["status"] == "waiting", "request did not enter its input wait")

        def waiting():
            r = endpoint(pid, "query", **req)
            if r["status"] not in ("waiting", "staging"):
                report(r)
                raise RuntimeError("update passed held key")
            return r["reason"] == "waiting for a key release"

        wait_for(waiting, "did not reach input wait", 10)
        check(recipient(root, b"x") == target, "held key was duplicated or moved")
    finally:
        keys(pid, "7/0")

    def committed():
        r = endpoint(pid, "query", **req)
        if r["status"] == "committed":
            return r
        check(
            r["status"] in ("waiting", "staging", "submitted"), "aborted after release"
        )

    done = wait_for(committed, "no commit on key release", 18)
    report(done)
    keys(pid, "16/1")
    try:
        wait_for(lambda: recipient(root, b"xy") == target, "second key unavailable in original pane", 6)
        req["request"] = done["next_request"]
        budget_ms = 1500
        started = time.monotonic()
        pending = endpoint(pid, "update", epoch=first["epoch"], timeout_ms=budget_ms, **req)
        # The host starts its deadline between sending and receiving the
        # request. Allow one poll for the next frame tick and one to observe it.
        latest = time.monotonic() + budget_ms / 1000 + 2 * POLL_INTERVAL
        check(pending["status"] == "waiting", "held-key update did not start")
        wait_for(waiting, "second request never waited for key release", 5)
        aborted = wait_for(
            lambda: final_answer(pid, req), "operation failed to time out", 7
        )
        check(
            aborted["status"] == "aborted_old_retained"
            and aborted["reason"] == "waiting for a key release"
            and started + budget_ms / 1000 <= time.monotonic() <= latest
            and aborted["generation"] == done["generation"],
            "held key did not retain the original generation through its deadline",
        )
        report(aborted)
        check(aborted["renderer_pid"] == done["renderer_pid"], "old renderer lost")
    finally:
        keys(pid, "16/0")
    keys(pid, "6/1", "6/0")
    wait_for(lambda: recipient(root, b"xyz") == target, "lost, duplicated or redirected input", 6)
    check(marker() == before, "spurious resize")
    print(
        "PASS held key prevented commit, release allowed it, timeout retained owner, delivered xyz once"
    )


def covers_display(state, window):
    return (
        window["visible"]
        and (window["x"], window["y"]) == (0, 0)
        and [window["width"], window["height"]] == state["screen"]
        and window["space"] == state["active"]
    )


def fullscreen_content(state, pictures, observe):
    large = [wid for wid, win in state["windows"].items() if covers_display(state, win)]
    if len(large) != 1 or large[0] not in pictures:
        return False
    return terminal_marker(observe, pictures[large[0]])


def terminal_marker(observe, picture):
    # Require the two fixture colors in order on a common scan line.
    # This checks their bounds, without recognizing individual glyphs.
    colors = observe("fills", picture)["boxes"]
    left, right = colors[1], colors[4]
    return (
        left[-1] > 0
        and right[-1] > 0
        and left[2] < right[0]
        and max(left[1], right[1]) <= min(left[3], right[3])
    )


def painted_cell(boxes, size):
    """Locate the blue cursor relative to the first character of the green prompt."""
    left, top, _, bottom, ink = boxes[1]
    x0, y0, x1, y1, blue = boxes[3]
    dx, dy = size["pixel_width"] / size["cols"], size["pixel_height"] / size["rows"]
    check(ink and blue and dx and dy, "missing cursor, prompt or cell dimensions")
    check(x1 - x0 < dx and y1 - y0 < dy, "cursor covers multiple cells")
    return int(((x0 + x1) / 2 - left) // dx), round((y0 + y1 - top - bottom) / (2 * dy))


def check_cursor(root, label, state, pictures, observe, panes):
    # Both clients and the screenshot must independently agree on the cell.
    (root / "cursor-pending").write_text(label)
    (root / "cursor-pending").rename(root / "cursor-request")

    def recorded():
        p = root / "cursor.json"
        if p.exists():
            sample = json.loads(p.read_bytes())
            if sample["id"] == label:
                return sample

    sample = wait_for(recorded, "no cursor sample from the fullscreen GUI", 6)
    active = [
        pane
        for pane in panes()
        if pane["size"]["cols"] == sample["cols"]
        and pane["size"]["rows"] == sample["rows"]
    ]
    check(len(active) == 1, "ambiguous fullscreen pane")
    remote = active[0]
    if "window" in sample:
        check(sample["window"] == remote["window_id"], "wrong remote window")
    check(
        sample["width"] == remote["size"]["pixel_width"]
        and sample["height"] == remote["size"]["pixel_height"],
        "GUI and terminal dimensions differ",
    )
    view = [wid for wid, w in state["windows"].items() if covers_display(state, w)]
    check(len(view) == 1, "cursor needs the original fullscreen image")
    fills = observe("fills", pictures[view[0]])
    mux_cell = remote["cursor_x"], remote["cursor_y"]
    gui_cell = sample["x"], sample["y"]
    image_cell = painted_cell(fills["boxes"], remote["size"])
    print(
        "witness cursor", label, "mux", mux_cell, "gui", sample,
        "painted", image_cell, "bounds", fills["boxes"][3], flush=True,
    )
    check(image_cell == gui_cell == mux_cell, "caret does not match the terminal cursor")


def checked_refusal(code, stderr, first):
    """A normal command error must carry the PTY or writer failure."""
    check(code == 1, "the client did not return its normal failure status")
    diagnostic = stderr.lower()
    io_error = b"(os error 5)" in diagnostic
    closed = b"broken pipe" in diagnostic or b"terminal writer stopped" in diagnostic
    check(io_error or (not first and closed), "the PTY error did not reach the caller")


def closed_input(root, cfg, env, app=None):
    # The same invocation must get the actual PTY result whether the
    # connected GUI relays it or the server answers it directly.
    address = Path(env["WEZTERM_UNIX_SOCKET"])
    if app:
        gui = Path.home() / ".local/share/wezterm" / f"gui-sock-{app.pid}"
        wait_for(gui.is_socket, "missing isolated GUI socket")
        check(not address.samefile(gui), "not a separate GUI endpoint")
        address = gui
    identity = address.stat()

    def command(*args):
        check((not app or app.poll() is None) and os.path.samestat(address.stat(), identity),
              "input endpoint changed")
        return subprocess.run(
            [root / "wezterm", "--skip-config", "cli", "--no-auto-start", *args],
            env=dict(env, WEZTERM_UNIX_SOCKET=str(address)), stdin=subprocess.DEVNULL,
            check=False, capture_output=True, timeout=8,
        )

    def matching():
        listing = command("list", "--format", "json")
        check(listing.returncode == 0, "pane listing failed")
        return [p["pane_id"] for p in json.loads(listing.stdout) if p["title"] == "Closed-input-check"]

    try:
        wait_for((root / "input-ready").is_file, "missing live input sentinel")
        pane, = wait_for(matching, "the test pane was not attached")
        send = ["send-text", "--no-paste", "--pane-id", str(pane)]
        check(command(*send, "a").returncode == 0, "live input failed")
        wait_for((root / "input-closed").is_file, "the live PTY did not receive a")
        for value in ("b", "c"):
            check(matching() == [pane], "lost the test pane")
            result = command(*send, value)
            print("operation raw input refusal", value, result.returncode, flush=True)
            checked_refusal(result.returncode, result.stderr, value == "b")
        check(matching() == [pane], "lost the original pane")
        check(not (root / "done").is_file(), "the program already exited")
        print("PASS both raw writes reported failure on the retained pane", "gui" if app else "server")
    finally:
        (root / "finish").touch()
        wait_for((root / "done").is_file, "the input sentinel did not finish")


def group(root, gui, original, case):
    direct_fullscreen = case == "desktop-origin"
    if direct_fullscreen:
        case = "desktop"
    leave = case in ("leave-native", "leave-desktop")
    if leave:
        case = "native-lua" if case == "leave-native" else "desktop"
    control_only = case == "background-control"
    move_cursor = case == "background-cursor"
    if control_only or move_cursor:
        case = "background-lua"
    observe = observer(root)
    for name in ("wezterm", "wezterm-mux-server"):
        shutil.copy2(Path(original).parent / name, root / name)
    sock = root / "isolated.sock"
    domain = "presentation-check"
    cfg = HERE / "config" / "probe.lua"
    env = {
        **os.environ,
        "CHECK_MUX": str(sock),
        "CHECK_ROOT": str(root),
        "CHECK_PANE": str(HERE / "pane.py"),
        "CHECK_DOMAIN": domain,
    }
    if case in ("closed-input", "closed-input-gui"):
        env["CHECK_CLOSED_INPUT"] = "1"
    if case in ("background", "background-lua"):
        env["CHECK_CARET"] = "1"
        if move_cursor:
            env["CHECK_MOVE_CURSOR"] = "1"
    if case in DIALOGS:
        env["CHECK_DIALOG"] = "1"
    if case in PANELS:
        env["CHECK_PANELS"] = "1"
        env["RUST_BACKTRACE"] = "1"
    if case in REGISTRIES:
        env["CHECK_REGISTRY"] = case
    if case in DEFERRED_INPUT:
        env["CHECK_ORDERED_INPUT"] = case
        if case in LATER_KEYS:
            env["CHECK_OVERLAY_KEYS"] = LATER_KEYS[case]
        elif case in MODE_KEYS or case in SIBLING_MODES or case == "deferred-overlay-resized":
            env["CHECK_OVERLAY_KEYS"] = MODE_KEYS.get(case, "copy")
        env["WEZTERM_LOG"] = "warn,window::input_timing=trace,codec=debug"
    if case == "character-silent":
        env["CHECK_SILENT_FONTS"] = "1"
        env["CHECK_PANELS"] = "1"
        case = "character"
    if case in SELECTORS:
        env["CHECK_SELECTORS"] = "1"
    if case in ("projects", "projects-peer"):
        env["CHECK_PROJECTS"] = "slate alpha" if case == "projects" else "slate beta"
    if case in COMMANDS:
        env["CHECK_COMMAND_VIEW"] = case
    if case == "wrapped-process":
        (root / "process-directed").touch()
        case = "wrapped-target"
    if case in TARGETS:
        env["WEZTERM_LOG"] = "warn,window::input_timing=trace"
        env["CHECK_TEXT_TARGET"] = case
    if case in SHADERS:
        env["CHECK_SHADER"] = case
        if case == "lantern":
            env["WEZTERM_LOG"] = "warn,window::input_timing=trace"
        if case in ("shader", "animated"):
            source = (HERE / "config/postprocess.wgsl").read_text()
            if case == "animated":
                source = source.replace(
                    "let shade = 0.35;",
                    "let shade = 0.20 + 0.16 * sin(uniforms.age * 3.);",
                )
            (root / "shader.wgsl").write_text(source)
        if case == "pane-shader":
            (root / "shader.glsl").write_text("""
void mainImage(out vec4 result, in vec2 point) {
    vec4 cell = texture(iChannel0, point / iResolution.xy);
    float prev = abs(iCurrentCursor.x - iPreviousCursor.x) > 0.1 ? 1.0 : 0.0;
    vec3 tint = iFocus == 1 ? vec3(0.16, 0.1*prev, 0.15) : vec3(0., 0., 0.27);
    result = vec4(cell.rgb*0.70 + tint * cell.a, cell.a);
}
""")
    if case == "attach-many":
        env["CHECK_MANY"] = "1"
    if case == "late-attach":
        env["CHECK_INPUT_MARKERS"] = "1"
    old_keyboard = None
    if case in NATIVE_INPUT:
        env["CHECK_NATIVE_INPUT"] = case
        env["WEZTERM_LOG"] = "warn,window::input_timing=trace"
    if case == "hover":
        env["WEZTERM_LOG"] += (
            ",wezterm_gui::termwindow::mouseevent=trace,wezterm_gui::termwindow::hover=debug"
        )
    if case == "busy-host":
        env["CHECK_BUSY_OWNER"] = "1"
    if case in GROUPS:
        env["CHECK_GROUPS"] = case
    if case.startswith("keys-"):
        env["CHECK_KEYS"] = case
        env["WEZTERM_LOG"] = "warn,window::input_timing=trace"
    if case.startswith("measure-"):
        env["CHECK_MEASURE"] = case[8:]
        env["WEZTERM_LOG"] = "warn,window::input_timing=trace"
    if case == "reading-media":
        env["CHECK_MEDIA"] = "1"
    if case == "pair":
        env["CHECK_PAIR"] = "1"
        env["CHECK_PACKING"] = "1"
    if case == "packing":
        env["CHECK_PACKING"] = "1"
        env["CHECK_READING"] = "1"
    if case.startswith("tab-fit"):
        env["CHECK_TAB_FIT"] = case
        env["WEZTERM_LOG"] = "warn,window::input_timing=trace"
    if case == "minimized":
        env["CHECK_MINIMIZE"] = "1"
    if case == "output":
        env["CHECK_STREAM"] = "1"
    if case in HISTORY:
        env["CHECK_HISTORY"] = case
    if case in READING:
        env["CHECK_READING"] = "1"
        env["RUST_BACKTRACE"] = "1"
    if case in ("native-lua", "background-lua") or leave:
        env["CHECK_LUA_FULLSCREEN"] = "1"
    if case in FULLSCREEN:
        env["CHECK_FULLSCREEN"] = "native" if case != "desktop" else "desktop"
    mux_env = {**env, "WEZTERM_UNIX_SOCKET": str(sock)}
    log = root / "events"
    event_log = log.open("wb")

    def cli(*args):
        p = subprocess.run(
            [root / "wezterm", "--config-file", cfg, "cli", "--no-auto-start", *args],
            env=mux_env,
            stdin=subprocess.DEVNULL,
            check=False,
            capture_output=True,
            timeout=28,
            text=True,
        )
        check(p.returncode == 0, f"isolated CLI failed ({p.returncode})")
        return p.stdout.strip()

    def panes():
        return json.loads(cli("list", "--format", "json"))

    def clients():
        return [
            c["pid"] for c in json.loads(cli("list-clients", "--format", "json"))
        ]

    # A server and a GUI can print table cells concurrently. Keep each
    # process's cumulative counters and the activation lines on its own fd.
    with (root / "server-events").open("wb") as server_log:
        server = subprocess.Popen(
            [root / "wezterm-mux-server", "--config-file", cfg],
            env=mux_env,
            stdin=subprocess.DEVNULL,
            stdout=server_log,
            stderr=server_log,
        )
    app = other = None
    try:
        wait_for(lambda: sock.is_socket(), "isolated server unavailable")
        if case == "closed-input":
            cli("spawn", "--new-window", "--", *PANE, "close-input")
            closed_input(root, cfg, mux_env)
            return
        initial = panes()
        if not initial:
            cli("spawn", "--new-window", "--", *PANE)
        other_marker = ["cyan"] if case in ("pinyin", "pinyin-display", "dead-key") else []
        if case == "closed-input-gui":
            other_marker = ["close-input"]
        if case != "late-attach":
            cli("spawn", "--new-window", "--", *PANE, *other_marker)
        if "CHECK_TAB_FIT" in env or case == "packing":
            targets = [panes()[0]["window_id"]]
        elif "CHECK_GROUPS" in env or case in ("attach-many", "pair"):
            targets = sorted({p["window_id"] for p in panes()})
        else:
            targets = []
        for target in targets:
            for _ in range(
                {
                    "tab-fit": 6,
                    "tab-fit-one": 6,
                    "tab-fit-seven": 6,
                    "packing": 6,
                    "pair": 6,
                    "group-grid": 10,
                    "attach-many": 10,
                }.get(case, 4)
            ):
                cli("spawn", "--window-id", str(target), "--", *PANE)
        before = panes()
        expected = 1 if case == "late-attach" else 2
        check(
            len({p["window_id"] for p in before}) == expected,
            "wrong initial mux window count",
        )
        if "CHECK_PROJECTS" in env:
            right_panes = {}
            if case == "projects":
                for row in before:
                    wid, left = row["window_id"], row["pane_id"]
                    right = int(cli("split-pane", "--right", "--pane-id", str(left), "--", *PANE))
                    right_panes[wid] = right
                    (root / f"project-{wid}.json").write_text(json.dumps([left, right]))
            parked = {}
            for name in ("slate alpha", "slate beta"):
                remote = int(cli("spawn", "--new-window", "--workspace", "slate", "--", *PANE))
                cli("set-window-title", "--pane-id", str(remote), name)
                parked[name] = remote
            check(len({p["window_id"] for p in panes()}) == 4, "missing parked window")
        # Isolate the input source from other guest trials. Choose it
        # before AppKit starts and restore it after the GUI exits.
        from native import select_keyboard

        old_keyboard = select_keyboard(root / "observe")
        check(
            old_keyboard in ("us", "abc", "pinyin"), "fixture source cannot be restored"
        )
        wanted = "pinyin" if case in ("pinyin", "pinyin-display") else "us"
        select_keyboard(root / "observe", wanted)
        check(select_keyboard(root / "observe") == wanted, "incorrect input source")
        pref = root / "home"
        pref.mkdir()
        env["CFFIXED_USER_HOME"] = str(pref)
        if case == "pinyin-display":
            # Exercise the ordinary input test separately. A missing glyph
            # cannot serve as evidence of a correctly displayed selection.
            fonts = subprocess.run(
                [gui, "--config-file", cfg, "ls-fonts", "--text", "你好"],
                env=env,
                cwd=root,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=30,
                check=True,
            )
            glyphs = re.findall(r"\bglyph=(?:[^,\s]+,)?(\d+)\s+wezterm\.font\(", fonts.stdout)
            check(
                len(glyphs) == 2 and all(int(glyph) for glyph in glyphs),
                "the selected font cannot render both characters",
            )
        launch = [gui, "--config-file", cfg, "connect", domain]
        if case == "packing":
            from verify_build import info

            # Preserve the launcher's PID, build and timestamp before exec.
            build = info(gui)["build"]
            launch = [
                "/bin/sh",
                "-c",
                """echo "=== $(date '+%Y-%m-%d %H:%M:%S') launch, pid $$, fixture, engine $1" >&2
shift
exec "$@"
""",
                "fixture",
                build,
                *launch,
            ]
        if case == "stale-socket":
            # Model a previous host killed before its socket was removed.
            launch = [
                sys.executable,
                "-B",
                "-c",
                """import os,socket,sys
from pathlib import Path
assert os.environ.get("CHECKS_VM")=="1"
address=Path.home()/".local/share/wezterm"/f"engine-control-{os.getpid()}"
s=socket.socket(socket.AF_UNIX)
s.bind(str(address))
address.chmod(0o600)
s.close()
os.execv(sys.argv[1],sys.argv[1:])
""",
                *launch,
            ]
        delay = case == "late-attach"
        try:
            if delay:
                server.send_signal(signal.SIGSTOP)
            app = subprocess.Popen(
                launch,
                cwd=root,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=event_log,
                stderr=event_log,
            )
            if delay:
                first, windows = wait_for(
                    lambda: connecting_window(app, observe),
                    "no window while the server was paused",
                )
        finally:
            if delay:
                server.send_signal(signal.SIGCONT)
        if delay:
            late_attach(root, app, observe, clients, first, windows)
            return

        def ready():
            check(app.poll() is None, "GUI exited")
            try:
                value = endpoint(app.pid, "inspect")
            except (OSError, ValueError):
                return False
            return value if value["views"] == 2 else False

        # Exercise the separate action and search patches without a renderer.
        if direct_fullscreen or case in (
            "callbacks",
            "command-search",
            "attach-many",
            "keys-legacy",
        ):
            wait_for(
                lambda: len(observe(app.pid)["windows"]) == 2 and app.poll() is None,
                "no direct test windows",
            )
            first = None
        else:
            first = wait_for(ready, "two retained GUI windows did not appear")
            report(first)
            check(first["domain"] == domain and first["epoch"], "unexpected attachment")
            wrong = endpoint(
                app.pid,
                "query",
                instance=first["instance"] ^ 1,
                request=first["next_request"],
            )
            check(wrong["status"] == "outcome_unknown", "incorrect host accepted")

        check(clients() == [app.pid], "expected one terminal client")
        if case == "closed-input-gui":
            closed_input(root, cfg, mux_env, app)
            return
        saved_pid = None
        wait_for(
            lambda: len(observe(app.pid)["windows"]) == 2, "expected two native windows"
        )

        def initial_windows():
            state = observe(app.pid)
            if len(state["windows"]) != 2:
                return None
            if case in READING + HISTORY + FULLSCREEN + (
                "pinyin", "pinyin-display", "dead-key", "focus-loss", "projects", "projects-peer"
            ) and not state["front"]:
                return None
            if (
                case in PANELS + SELECTORS + DIALOGS + COMMANDS + TARGETS + FULLSCREEN
                or "CHECK_TAB_FIT" in env
                or case in ("group", "projects", "projects-peer", "minimized", "stale-socket", "input")
            ):
                state, views = capture(root, observe, app.pid, "initial-rows")
                if len(views) != 2:
                    return None
                for pic in views.values():
                    ready = (
                        terminal_marker(observe, pic)
                        if case in FULLSCREEN
                        else observe("fills", pic)["boxes"][1][-1]
                    )
                    if not ready:
                        return None
                # The window can still be animating while its first rows
                # are visible. Measure the actual frame at entry and keep
                # requiring an exact restoration of that frame on exit.
                if case in FULLSCREEN and observe(app.pid) != state:
                    return None
            return state

        initial_state = wait_for(
            initial_windows, "missing initial terminal windows", 20
        )
        # Track only the original terminal windows throughout the transition.
        observe.identities.update(initial_state["windows"])
        check(len(observe.identities) == 2, "missing initial native window")
        if case == "minimized":
            keys(app.pid, "46/1/393216", "46/0/393216", "56/0", "59/0")
            wait_for(
                lambda: (
                    sum(
                        bool(w["visible"]) for w in observe(app.pid)["windows"].values()
                    )
                    == 1
                ),
                "window did not minimize",
            )
        if env.get("CHECK_FULLSCREEN"):
            if env.get("CHECK_LUA_FULLSCREEN"):
                (root / "enter").touch()
            elif case in ("native-held", "background"):
                keys(app.pid, "3/1/393216")
            else:
                keys(app.pid, "3/1/393216", "3/0/393216", "56/0", "59/0")
            last = {}

            def full():
                state = observe(app.pid)
                if state != last.get("state"):
                    print("fullscreen transition", state, flush=True)
                    last["state"] = state
                big = [v for v in state["windows"].values() if covers_display(state, v)]
                if len(state["windows"]) != 2 or len(big) != 1:
                    return False
                if case == "desktop":
                    return len({w["space"] for w in state["windows"].values()}) == 1
                return len({w["space"] for w in state["windows"].values()}) == 2

            wait_for(full, "fullscreen did not cover the active display")
            wait_for(
                lambda: fullscreen_content(
                    *capture(root, observe, app.pid, "expanded"), observe
                ),
                "no terminal label in the expanded window",
                18,
            )
        if "CHECK_MEASURE" in env:
            # The designated inactive fixture resizes when its DPI is applied.
            # Take neither baseline image until both native scales have landed.
            pair = root / "pair.json"

            def scaled():
                if not pair.exists():
                    return False
                settings = json.loads(pair.read_bytes())
                return len({d["dpi"] for d in settings}) == 2 and any(
                    d["dpi"] == 120 and not d["focused"] for d in settings
                )

            wait_for(scaled, "distinct scales never took effect", 15)
        time.sleep(0.8)
        if case in ("native-held", "background"):
            keys(app.pid, "3/0/393216", "56/0", "59/0")
        earlier_state, earlier_pictures = capture(root, observe, app.pid, "preflight")
        time.sleep(0.2)
        original_state, original_pictures = capture(root, observe, app.pid, "start")
        print("initial windows", original_state, flush=True)
        check(earlier_state == original_state, "window changing before update")
        if case in FULLSCREEN:
            check(
                fullscreen_content(original_state, original_pictures, observe),
                "no fullscreen terminal",
            )
        if direct_fullscreen:
            keys(app.pid, "3/1/393216", "3/0/393216", "56/0", "59/0")
            wait_for(
                lambda: observe(app.pid) == initial_state,
                "desktop exit changed the original bounds",
                8,
            )
            print(
                "PASS desktop fullscreen covers the display and restores both original frames"
            )
            return
        for wid, pic in original_pictures.items():
            print("baseline", wid, observe(earlier_pictures[wid], pic), flush=True)
        if "CHECK_KEYS" in env:
            from native import key_series

            key_series(root, app, observe, first, case)
            return
        if "CHECK_MEASURE" in env:
            from measure import measure

            measure(root, app, gui, observe, first, clients, env["CHECK_MEASURE"])
            return
        if case == "pair":
            from packing import paired_windows

            paired_windows(root, app, gui, observe, first, clients, sys.argv[3])
            return
        if case == "packing":
            from packing import change_layout

            change_layout(root, app, observe, gui, first, clients, panes, sys.argv[3:])
            return
        if case == "replay":
            from replay import record

            record(root, app, gui, observe, first, clients)
            return
        if "CHECK_NATIVE_INPUT" in env:
            from native import input_sequence

            input_sequence(root, app, observe, first, case)
            return
        if leave:
            start = endpoint(
                app.pid, "update", leave_fullscreen=True, **request_for(first)
            )
            check(start["status"] == "waiting", "explicit exit did not start")

            def finished():
                r = final_answer(app.pid, start)
                return r if r and r.get("fullscreen") != "pending" else None

            done = wait_for(finished, "exit not acknowledged")
            report(done)
            print("separate display outcome", done.get("fullscreen"), flush=True)
            check(
                done["status"] == "committed" and done.get("fullscreen") == "exited",
                "could not leave fullscreen",
            )
            check(done.get("activated_at_ms", 0) > 0, "missing real activation time")

            def restored():
                state = observe(app.pid)
                return (
                    state
                    if len(state["windows"]) == 2
                    and all(
                        [w["width"], w["height"]] != state["screen"]
                        for w in state["windows"].values()
                    )
                    else None
                )

            displayed = wait_for(restored, "window still fullscreen")
            check(
                set(displayed["windows"]) == set(original_state["windows"]),
                "changed native windows",
            )
            if case == "desktop":
                def same_frames():
                    return observe(app.pid)["windows"] == initial_state["windows"]

                try:
                    wait_for(same_frames, "desktop exit did not restore both frames", 8)
                except RuntimeError:
                    print("witness entry", initial_state, flush=True)
                    print("witness exit", observe(app.pid), flush=True)
                    raise
            check(clients() == [app.pid], "changed client")
            again = endpoint(
                app.pid, "update", leave_fullscreen=True, **request_for(done)
            )
            next_result = wait_for(
                lambda: final_answer(app.pid, again), "second display request"
            )
            check(
                next_result["status"] == "committed"
                and next_result.get("fullscreen") == "unchanged",
                "repeated exit entered fullscreen",
            )
            check(
                next_result["activated_at_ms"] > done["activated_at_ms"] and restored(),
                "activation ordering or display mode",
            )
            print(
                "PASS explicit fullscreen exit and repeated request on original views",
                case,
            )
            return
        if case in HISTORY:
            from reading import history_case

            history_case(root, app, first, observe, case)
            return
        if case in READING:
            from reading import reading_case

            reading_case(root, app, first, observe, case)
            return
        if case == "attach-many":
            check(len(before) == 22, "expected twenty-two active tabs")
            wait_for(
                lambda: len(list(root.glob("received.*"))) == 2,
                "visible rows not received by both windows",
                30,
            )
            keys(app.pid, "7/1", "7/0")
            wait_for(
                lambda: sum(f.stat().st_size for f in root.glob("input.*")) == 1,
                "first key did not reach the mux",
                6,
            )
            check(
                b"".join(f.read_bytes() for f in root.glob("input.*")) == b"x",
                "incorrect first key",
            )
            print(
                "PASS attached many tabs, both views have actual rows and first key arrived"
            )
            return
        if case in DIALOGS:
            from interactions import dialogs

            dialogs(root, app, observe, case, first)
            return
        if case in PANELS:
            from interactions import panels

            panels(root, app, observe, case, first, cli, panes)
            return
        if case in SELECTORS:
            from interactions import custom_selectors

            custom_selectors(root, app, observe, case, first)
            return
        if "CHECK_PROJECTS" in env:
            from interactions import product_selectors

            product_selectors(
                root, app, observe, first, case, parked[env["CHECK_PROJECTS"]], right_panes
            )
            check(len({p["window_id"] for p in panes()}) == 4, "selection changed the mux window count")
            check(clients() == [app.pid], "window selection changed the client")
            return
        if case in COMMANDS:
            from interactions import command_view

            command_view(root, app, observe, first, clients, case)
            return
        if "CHECK_SHADER" in env:
            from interactions import shader

            shader(root, app, observe, first, case, gui)
            return
        if "CHECK_TEXT_TARGET" in env:
            from interactions import text_target

            text_target(root, app, observe, first, case)
            return
        if "CHECK_GROUPS" in env:
            from interactions import tab_groups

            tab_groups(root, app, observe, case, first)
            return
        if "CHECK_TAB_FIT" in env:
            from interactions import tab_fit

            tab_fit(root, app, observe, first, case)
            return
        if case == "busy-host":
            args = request_for(first)
            endpoint(app.pid, "update", **args)
            done = wait_for(lambda: final_answer(app.pid, args), "no initial result")
            check(done["status"] == "committed", "missing baseline decision")
            keys(app.pid, "11/1/393216", "11/0/393216", "56/0", "59/0")
            wait_for(lambda: (root / "busy").exists(), "owner operation did not start")
            check(not (root / "resumed").exists(), "owner operation ended too early")
            result = endpoint(
                app.pid, "query", request=args["request"], instance=args["instance"]
            )
            check(result == done, "different result from busy owner")
            check(
                not (root / "resumed").exists(), "control reply blocked on main thread"
            )
            wait_for(lambda: (root / "resumed").exists(), "owner stayed blocked")
            print("PASS owner decision available during a blocking Lua callback")
            return
        if case == "identity":
            identity_case(root, app, gui, first, observe, original_state)
            return
        if case == "topology":
            topology_case(root, app, first, cli, clients)
            return
        if case == "input":
            input_case(root, app, first)
            return
        if case == "owner-death":
            owner_death(root, app, gui, first, clients, panes, launch, env, event_log)
            return
        if case == "death":
            death_case(root, app, gui, first, observe, original_pictures, clients)
            return
        if case == "output":
            (root / "stream").touch()

            def progress():
                values = [int(f.read_text() or "0") for f in root.glob("streamed.*")]
                return min(values, default=0) if len(values) == 2 else 0

            wait_for(progress, "continuous output did not start")
            started = progress()
            _, running = capture(root, observe, app.pid, "streaming")
            counters = stream_frames(running, observe, dict.fromkeys(original_pictures, 0))
        if case in ("background", "background-lua"):
            check_cursor(
                root, "start", original_state, original_pictures, observe, panes
            )
            other = subprocess.Popen(
                [root / "observe", "hold", str(app.pid)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=event_log,
            )
            import select

            check(
                select.select([other.stdout], [], [], 12)[0]
                and other.stdout.readline() == b"ready\n",
                "test foreground window unavailable",
            )

            def away():
                companion = observer_for_pid(root, other.pid)
                state = observe(app.pid)
                return (
                    (state, companion)
                    if (
                        companion["front"]
                        and not state["front"]
                        and any(
                            covers_display(companion, w)
                            for w in companion["windows"].values()
                        )
                        and state["active"] != original_state["active"]
                        and len(state["windows"]) == len(original_state["windows"])
                    )
                    else None
                )

            away_state = wait_for(
                away, "other fullscreen app did not become active", 10
            )
            print("background", away_state, flush=True)
            if os.getenv("CHECK_CAPTURE_EVIDENCE"):
                (Path(os.environ["CHECK_OBSERVATIONS"]) / "inactive.json").write_text(
                    json.dumps(away_state)
                )
        if control_only:
            time.sleep(2)
            check(away() == away_state, "background changed without an update")
            other.stdin.write(b"x")
            other.stdin.close()
            check(other.wait(timeout=8) == 0, "companion exit")
            try:
                wait_for(
                    lambda: observe(app.pid) == original_state,
                    "original window inaccessible",
                    10,
                )
            finally:
                print("witness returned", observe(app.pid), flush=True)
            for n in range(3):
                time.sleep(0.4)
                state, pictures = capture(root, observe, app.pid, "control" + str(n))
                check_cursor(
                    root, "control" + str(n), state, pictures, observe, panes
                )
                for wid, picture in pictures.items():
                    print(
                        "window",
                        wid,
                        "direct control",
                        observe(original_pictures[wid], picture),
                    )
            print("PASS foreground round trip, embedded renderer")
            return
        for i in (1, 2):
            state = endpoint(app.pid, "inspect")
            args = {"instance": first["instance"], "request": state["next_request"]}
            if i == 1:
                old = args.copy()
            start = endpoint(
                app.pid, "update", epoch=first["epoch"], timeout_ms=30000, **args
            )
            report(start)
            last_reason = [None]

            def finished(args=args, last_reason=last_reason):
                reply = endpoint(app.pid, "query", **args)
                if reply["reason"] != last_reason[0]:
                    last_reason[0] = reply["reason"]
                    report(reply)
                if reply["status"] not in ("staging", "waiting", "submitted"):
                    return reply
                return None

            reply = wait_for(finished, "no final receipt")
            report(reply)
            check(
                reply["status"] == "committed" and reply["generation"] == i,
                "no replacement",
            )
            check(
                reply["renderer_pid"] not in (None, saved_pid, app.pid), "same renderer"
            )
            saved_pid = reply["renderer_pid"]
            time.sleep(0.4)
            if case in ("background", "background-lua"):
                check(
                    away() == away_state,
                    "update changed a background window or foreground app",
                )
                if i == 1:
                    if move_cursor:
                        (root / "move-cursor").touch()
                        wait_for(
                            lambda: [
                                (p["cursor_x"], p["cursor_y"]) for p in panes()
                            ] == [(6, 3), (6, 3)],
                            "terminal did not move the cursor in the background",
                        )
                    continue
                other.stdin.write(b"x")
                other.stdin.close()
                check(other.wait(timeout=8) == 0, "companion exit")
                wait_for(
                    lambda: observe(app.pid) == original_state,
                    "failed to return to original space",
                    10,
                )
                time.sleep(0.4)
            state, pictures = capture(root, observe, app.pid, "result" + str(i))
            if case in ("background", "background-lua"):
                check_cursor(root, "returned", state, pictures, observe, panes)
            check(
                state == original_state,
                "window number, space, size or foreground changed",
            )
            if case in FULLSCREEN:
                check(
                    fullscreen_content(state, pictures, observe),
                    "fullscreen terminal lost after update",
                )
            for wid, picture in pictures.items():
                diff = observe(original_pictures[wid], picture)
                print("window", wid, "pixels", diff, flush=True)
                check(diff["ink"] > 0, "empty image")
            if case == "output":
                counters = stream_frames(pictures, observe, counters)
                print("operation", "visible output", i, counters, flush=True)
                # A fresh attachment picture alone cannot demonstrate that
                # either view is still receiving output on this worker.
                wait_for(lambda counts=counters: progress() > max(counts.values()), "terminal output stopped")
                again, advancing = capture(root, observe, app.pid, "advancing" + str(i))
                live = endpoint(app.pid, "inspect")
                check(
                    again == original_state and live["renderer_pid"] == saved_pid
                    and live["generation"] == i,
                    "window or renderer changed during the output check",
                )
                counters = stream_frames(advancing, observe, counters)
                print("operation", "continued output", i, counters, flush=True)
            repeat = endpoint(
                app.pid, "update", epoch=first["epoch"], timeout_ms=30000, **args
            )
            check(repeat == reply, "retry repeated an update")
            check(clients() == [app.pid], "extra client after update")
            if i == 2:
                stale = endpoint(
                    app.pid, "update", epoch=first["epoch"], timeout_ms=1500, **old
                )
                check(
                    stale["status"] == "outcome_unknown" and stale["generation"] == 2,
                    "stale request launched another engine",
                )
        if case == "output":
            check(
                progress() > started and min(counters.values()) > started,
                "updates never overlapped ongoing terminal activity",
            )
            print("PASS streaming during updates", started, progress())
        if case in ("group", "stale-socket"):
            keys(app.pid, "7/1", "7/0")

            def new_pixels():
                _, current = capture(root, observe, app.pid, "typed")
                return any(
                    observe(pictures[wid], pic)["changed"]
                    for wid, pic in current.items()
                )

            wait_for(new_pixels, "typing failed to update the visible view", 7)
            check(
                b"".join(f.read_bytes() for f in root.glob("input.*")) == b"x",
                "typed data",
            )
        check(
            {p["pane_id"] for p in before} == {p["pane_id"] for p in panes()},
            "pane identity changed",
        )
        check(
            app.poll() is None and server.poll() is None, "owner or server terminated"
        )
        print("PASS two windows, two renderer generations, one mux client")
    except BaseException:
        if app:
            print(
                "owner exit code",
                app.poll(),
                "selection observers",
                len(list(root.glob("selection.[0-9]*"))),
            )
        text = (
            log.read_text(errors="replace")
            + "\n"
            + (root / "server-events").read_text(errors="replace")
        )
        hints = [
            "No fonts contain glyphs",
            "Placeholder glyphs",
            "font problem",
            "assertion",
            "panic",
            "borrow",
            "channel",
            "NSException",
            "bundleIdentifier",
            "out of bounds",
            "not valid",
            "nil value",
            "status event",
            "No such file",
            "window-config-reloaded",
        ]
        print("failure classes", [s for s in hints if s in text])
        print(
            "locations",
            re.findall(
                r"probe\.lua:[0-9]+|NS[A-Za-z]+Exception|UNUserNotification[A-Za-z]+",
                text,
            )[-14:],
        )
        print(
            "selection witness",
            [
                (f.suffix == ".writing", f.stat().st_size)
                for f in root.glob("selection.*")
            ],
        )
        if root.joinpath("observer-errors").exists():
            print(
                "observer error codes",
                re.findall(
                    r"[A-Z_]+_[0-9]+", root.joinpath("observer-errors").read_text()
                )[-8:],
            )

        def frames(words):
            return re.findall(
                r"(?:wezterm_gui|wezterm_client|wezterm_term|wezterm_font|mux|window|config|luahelper|core::cell|core::panicking|alloc::vec|std::panicking)(?:::[a-zA-Z0-9_]+)+|[a-zA-Z0-9_.-]+\.rs:\d+(?::\d+)?",
                words,
            )

        print("fixture diagnostics", frames(text)[-70:])
        for error in [line for line in text.splitlines() if "ERROR" in line][-6:]:
            print("error category", frames(error)[:6], [s for s in hints if s in error])
        print(
            "isolated events",
            {
                word: text.count(word)
                for word in [
                    "CHECK_IN_FULLSCREEN",
                    "ERROR",
                    "panicked",
                    "failed",
                    "unavailable",
                    "WebGpu",
                    "server disconnected",
                    "No such file",
                    "window host",
                    "Address already in use",
                    "permission denied",
                ]
            },
        )
        raise
    finally:
        if "CHECK_NATIVE_INPUT" in env:
            events = log.read_text(errors="replace")
            kinds = re.findall(
                r"native-input \d+ (repeat|down|up|press|drag|release|scroll|modifiers) \d+",
                events,
            )
            if case == "hover":
                print(
                    "pointer",
                    re.findall(
                        r"MouseEvent \{ kind: Move, x: (-?\d+), y: (-?\d+)", events
                    )[-8:],
                    "active modifiers",
                    events.count("ALT"),
                    "starts",
                    len(list(root.glob("started.*"))),
                    "helper errors",
                    events.count("hover preview:"),
                )
            print("input events", kinds[:32], "frames", events.count("accepted-frame "))
            print(
                "per pane",
                sorted(
                    (f.stat().st_size, f.read_bytes().count(b"x"))
                    for f in root.glob("input.*")
                ),
            )
        if other:
            stop(other)
        if app:
            stop(app)
        stop(server)
        event_log.close()
        if old_keyboard in ("us", "abc", "pinyin"):
            select_keyboard(root / "observe", old_keyboard)
            check(
                select_keyboard(root / "observe") == old_keyboard,
                "failed to restore input source",
            )


def main():
    check(os.getenv("CHECKS_VM") == "1", "use checks-vm")
    name, original, *_args = sys.argv[1:]
    with tempfile.TemporaryDirectory(prefix="window-engine-", dir="/tmp") as tmp:
        root = Path(tmp)
        if name in ("projects", "projects-peer"):
            check(
                len(_args) == 1,
                "projects requires the launcher configuration directory",
            )
            source = Path(_args[0])
            for model in [
                "project_switcher.lua",
                "space_launcher.lua",
                "tab_themes.lua",
            ]:
                shutil.copyfile(source / model, root / model)
        if name == "lantern" or name.startswith("measure-"):
            shutil.copyfile(
                Path(sys.argv[3]) / "lantern-cursor.glsl", root / "shader.glsl"
            )
        original = Path(original)
        bundle = original.parents[2]
        if bundle.suffix == ".app" and original.parent.name == "MacOS":
            local = root / "WezTerm.app"
            shutil.copytree(bundle, local, symlinks=True)
            subprocess.run(
                ["/usr/bin/codesign", "--verify", "--strict", "--deep", local],
                check=True,
                timeout=20,
            )
            gui = local / "Contents" / "MacOS" / "wezterm-gui"
        else:
            gui = root / "wezterm-gui"
            shutil.copy2(original, gui)
        if name == "transport":
            transport(root, gui)
        elif name == "scene":
            scene(root, gui)
        elif name in WINDOW_CASES:
            group(root, gui, original, name)
        else:
            raise SystemExit("unknown probe case")


if __name__ == "__main__":
    main()
