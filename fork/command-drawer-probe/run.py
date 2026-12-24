#!/usr/bin/env python3
"""run.py <folder with the binaries> <out-dir>

Proves ToggleCommandDrawer in a GUI attached to a mux server of its own: two
tabs, the second split. Each step waits until the window has done it. Pictures
go to <out-dir>, then each check prints PASS or FAIL. Run it in the checks VM,
from inside ~/Development, with the binaries copied to a new folder each time:

  b=target/vm-bin-$(date +%s); mkdir -p $b
  cp -c target/debug/{wezterm-gui,wezterm,wezterm-mux-server} $b/
  checks-vm run --timeout 1200 -- fork/command-drawer-probe/run.py $PWD/$b $PWD/target/drawer-probe
"""
import contextlib, json, os, re, shutil, subprocess, sys, tempfile, time
B, OUT = sys.argv[1], sys.argv[2]
HERE = os.path.dirname(os.path.abspath(__file__))
shutil.rmtree(OUT, ignore_errors=True)
os.makedirs(OUT)
run = tempfile.mkdtemp(prefix="drawer-probe.", dir="/tmp")
SOCK = run + "/sock"
# What the steps and programs write: a file in the shared folder can fail under a program that appends to it.
WORK = run + "/out"
os.mkdir(WORK)
env = {k: v for k, v in os.environ.items() if k not in ("WEZTERM_UNIX_SOCKET", "WEZTERM_PANE", "WEZTERM_CONFIG_FILE")}
env.setdefault("WEZTERM_LOG", "info,wezterm_gui::termwindow::mouseevent=trace")
env.update(PROBE_HERE=HERE, PROBE_OUT=WORK, PROBE_SOCK=SOCK)
CONFIG, bad, count, started = HERE + "/probe.lua", [], 0, []


def out(*cmd, **kw):
    return subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=150, env=dict(env, **kw)).stdout.decode().strip()


def cli(*a, sock=SOCK):
    return out(B + "/wezterm", "--config-file", CONFIG, "cli", "--no-auto-start", *a, WEZTERM_UNIX_SOCKET=sock)


def until(test, seconds=60):
    end = time.time() + seconds
    while time.time() < end:
        got = test()
        if got:
            return got
        time.sleep(0.1)
    return test()


def state():
    """What the window last wrote. A read can meet the file while the shared folder replaces it."""
    return until(read_state, 5)


def read_state():
    try:
        done, shown, domain, pane, overlay = open(WORK + "/state.txt").read().split()
        return {"done": done, "shown": shown == "true", "domain": domain, "pane": pane, "overlay": overlay == "true"}
    except (OSError, ValueError):
        return {}


def step(name):
    global count
    count += 1
    mark("step " + name)
    with open(WORK + "/step.new", "w") as f:
        f.write("%d %s\n" % (count, name))
    os.rename(WORK + "/step.new", WORK + "/step.txt")
    if not until(lambda: state().get("done") == str(count)):
        sys.exit("the window did not take step " + name)
    time.sleep(1)


def log(who, kind):
    try:
        return [l.split(" ", 2)[2].strip() for l in open(WORK + "/log.txt") if l.startswith(who + " " + kind)]
    except OSError:
        return []


def mark(what):
    with open(WORK + "/times.txt", "a") as f:
        print("%.2f" % time.time(), "--", what, file=f)


def check(what, got, want=True):
    print("PASS" if got == want else "FAIL", what, "" if got == want else "- got %r, want %r" % (got, want), flush=True)
    if got != want:
        bad.append(what)


def shot(name):
    # A frame can take 2 s to draw in a VM on a busy Mac.
    time.sleep(6)
    subprocess.run(["screencapture", "-x", "-o", "-l" + win, "%s/%s.png" % (OUT, name)])


def click(cols, rows):
    """A click `cols` cells from the left edge and `rows` from the top."""
    x, y, w, h = map(float, out("osascript", "-l", "JavaScript", HERE + "/bounds.js", str(gui.pid)).split())
    # 100 columns and 30 rows fill the window, less padding, title and tab bar.
    out("osascript", "-l", "JavaScript", HERE + "/click.js", str(x + 5 + cols * (w - 10) / 100), str(y + 28 + rows * (h - 60) / 30))
    mark("clicked %d %d" % (cols, rows))
    time.sleep(1.5)


def focused():
    """The pane the GUI says is focused, asked on its own socket."""
    c = json.loads(cli("list-clients", "--format", "json", sock=gui_sock) or "[]")
    return str(c[0]["focused_pane_id"]) if c else None


def why_no_window():
    """What the GUI is doing instead, into <out-dir>/stuck.*"""
    print(out("ps", "-o", "pid,stat,etime,time,%cpu,command", "-p", str(gui.pid)), "\n", out("uptime"), flush=True)
    out("sample", str(gui.pid), "3", "-file", OUT + "/stuck.sample.txt")
    out("screencapture", "-x", OUT + "/stuck.png")
    with contextlib.suppress(OSError):
        shutil.copy(os.path.expanduser("~/.local/share/wezterm/wezterm-gui-log-%d.txt" % gui.pid), OUT + "/stuck.log")


try:
    started.append(subprocess.Popen([B + "/wezterm-mux-server", "--config-file", CONFIG], stdout=open(WORK + "/server.log", "w"), stderr=subprocess.STDOUT, env=env))
    if not until(lambda: os.path.exists(SOCK)):
        sys.exit("no mux socket")
    # The server opens the first window, with pane 0, by itself.
    if not until(lambda: json.loads(cli("list", "--format", "json") or "[]")):
        sys.exit("no first pane")
    second = cli("spawn", "--pane-id", "0")
    cli("split-pane", "--pane-id", second, "--right")
    begun = time.time()
    gui = subprocess.Popen([B + "/wezterm-gui", "--config-file", CONFIG, "connect", "probe"], stdout=open(WORK + "/gui.log", "w"), stderr=subprocess.STDOUT, env=env)
    started.append(gui)
    gui_sock = os.path.expanduser("~/.local/share/wezterm/gui-sock-%d" % gui.pid)
    win = until(lambda: out("osascript", "-l", "JavaScript", HERE + "/../vm-gui/window-id.js", str(gui.pid)), 300)
    if not win or not until(lambda: state().get("done"), 90):
        why_no_window()
        sys.exit("no window" if not win else "a window, and no update-status from it")
    print("window after %d s" % (time.time() - begun), flush=True)
    time.sleep(3)
    step("tab1")
    # The first click only gives the window the keyboard.
    click(50, 10)
    if not until(lambda: focused() == state()["pane"], 30):
        sys.exit("the window did not get the keyboard")
    sizes = {k: log("tab" + k, "size") for k in ("0", "1", "2")}
    shot("1-closed")
    tab_pane = state()["pane"]

    step("toggle")
    until(lambda: state()["shown"] and log("drawer", "size"))
    check("a toggle shows it with the keyboard, in the local domain", (state()["shown"], state()["domain"]), (True, "local"))
    check("its program is as wide as asked", log("drawer", "size")[-1].split()[0], "30")
    shot("2-shown")
    step("key-x")
    until(lambda: "b'x'" in log("drawer", "read"), 15)
    check("a key reaches its program and not the tab's", ("b'x'" in log("drawer", "read"), "b'x'" in log("tab0", "read")), (True, False))
    check("the window still reports the tab's pane as focused", focused(), tab_pane)

    for n in (1, 2, 3):
        click(5, 10)
        check("click %d on it reaches its program" % n, bool(until(lambda: sum(l.count("M") for l in log("drawer", "read") if "[<0;" in l) == n, 20)))
    # A window hidden by the click would say so by its next status.
    step("none")
    check("... and leaves it shown", state()["shown"])

    step("tab2")
    until(lambda: state()["pane"] != tab_pane)
    shot("3-other-tab")
    check("it stays shown on another tab", state()["shown"])
    check("... whose pane is then the focused one", focused(), state()["pane"])
    click(75, 10)
    until(lambda: not state()["shown"], 20)
    check("a click beside it hides it", state()["shown"], False)
    check("... and goes no further", [l for w in "12" for l in log("tab" + w, "read") if "[<0;" in l], [])
    click(75, 10)
    check("the next click reaches the pane", bool(until(lambda: [l for w in "12" for l in log("tab" + w, "read") if "[<0;" in l], 15)))
    shot("4-hidden")

    step("toggle")
    check("a toggle shows the same program again", (state()["shown"], len([l for l in log("drawer", "size")])), (True, 1))
    step("key-h")
    until(lambda: not state()["shown"], 20)
    check("its program can ask to be hidden", state()["shown"], False)
    check("no pane of a tab changed size", {k: log("tab" + k, "size") for k in ("0", "1", "2")}, sizes)

    step("toggle")
    step("overlay")
    until(lambda: state()["overlay"], 20)
    check("showing the overlay hides it", (state()["overlay"], state()["shown"]), (True, False))
    step("overlay")
    step("toggle")
    step("smaller")
    until(lambda: int(log("drawer", "size")[-1].split()[1]) < 30, 90)
    rows = log("drawer", "size")[-1].split()
    check("it follows the window's height and keeps its width", (rows[0], int(rows[1]) < 30), ("30", True))
    shot("5-smaller")
    step("close")
    left = len(json.loads(cli("list", "--format", "json")))
    check("closing the current pane closes it alone", (state()["shown"], left), (False, 3))
    step("toggle")
    until(lambda: len([l for l in log("drawer", "read")]) >= 0 and state()["shown"])
    time.sleep(1)
    step("key-q")
    until(lambda: not state()["shown"], 20)
    check("its program ending closes it", state()["shown"], False)
    step("toggle")
    until(lambda: state()["shown"], 30)
    check("the next toggle starts it again", state()["shown"])
    check("no program of a pane failed", log("drawer", "failed") + [l for k in "012" for l in log("tab" + k, "failed")], [])
    errors = [l for l in open(WORK + "/gui.log") if "ERROR" in l]
    check("the GUI logged no error", errors[:3], [])
finally:
    for p in reversed(started):
        p.terminate()
        try:
            p.wait(5)
        except subprocess.TimeoutExpired:
            p.kill()
    for name in os.listdir(WORK):
        shutil.copy(WORK + "/" + name, OUT)
    shutil.rmtree(run, ignore_errors=True)
print("%d failed" % len(bad))
sys.exit(1 if bad else 0)
