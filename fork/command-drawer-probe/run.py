#!/usr/bin/env python3
"""run.py <folder with the binaries> <out-dir> [strip]

Proves ToggleCommandDrawer in a GUI attached to a mux server of its own: two
tabs, the second split. Each step waits until the window has done it. Pictures
go to <out-dir>, then each check prints PASS or FAIL. Run it in the checks VM,
from inside ~/Development, with the binaries copied to a new folder each time:

  b=target/vm-bin-$(date +%s); mkdir -p $b
  cp -c target/debug/{wezterm-gui,wezterm,wezterm-mux-server} $b/
  checks-vm run --timeout 1200 -- fork/command-drawer-probe/run.py $PWD/$b $PWD/target/drawer-probe

With `strip`, the same window has command_drawer_strip set, and the checks are
those of the strip. PROBE_SLIDE=500 in the environment has its drawer slide
in that many milliseconds; the checks are the same.
"""
import contextlib, json, os, re, shutil, struct, subprocess, sys, tempfile, time
B, OUT, STRIP = sys.argv[1], sys.argv[2], sys.argv[3:] == ["strip"]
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
env.update(PROBE_HERE=HERE, PROBE_OUT=WORK, PROBE_SOCK=SOCK, **({"PROBE_STRIP": "5"} if STRIP else {}))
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
    """Picture the window, and return whether its image is alive.

    In a VM the image of an unfocused window can stand still for a minute while the window goes on. The status
    bar has a clock, so two pictures of a live one differ."""
    # A frame can take 2 s to draw in a VM on a busy Mac.
    time.sleep(6)
    # On the VM's own disk: a file made in the shared folder can be missing for a moment.
    path, before = "%s/%s.png" % (WORK, name), None
    for _ in range(20):
        subprocess.run(["screencapture", "-x", "-o", "-l" + win, path])
        if os.path.exists(path):
            with open(path, "rb") as f:
                now = f.read()
            if before not in (None, now):
                return True
            before = now
        time.sleep(1)
    print("the image of the window stands still:", name, flush=True)
    return False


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


def drawer_checks():
    global tab_pane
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

def cells():
    w, h, cols, rows, tw, th, full, window = until(lambda: open(WORK + "/cells.txt").read().split(), 5)
    return int(w), int(h), int(cols), int(rows), int(tw), int(th), full == "true", window


cell = []


def cell_at(col, row, where):
    """The middle of a cell of the strip, the drawer or the tab, counted from 1, on the screen."""
    x, y, w, h = map(float, out("osascript", "-l", "JavaScript", HERE + "/bounds.js", str(gui.pid)).split())
    pw, ph, cols, rows, tw, th, full, _ = cells()
    # A tab that was never in view has yet to hear the size of a cell.
    cell[:] = cell or (tw / cols, th / rows)
    scale, (cw, ch) = pw / w, cell
    # 10 pixels of padding left of the strip, and 10 more between it and the tab.
    left = 10 + (5 * cw + 10 if where == "tab" else 0) + (col - 0.5) * cw
    title = h - ph / scale
    return str(x + left / scale), str(y + title + (row - 0.5) * ch / scale)


def click_cell(col, row, where):
    out("osascript", "-l", "JavaScript", HERE + "/click.js", *cell_at(col, row, where))
    mark("clicked %s %d %d" % (where, col, row))
    time.sleep(1.5)


def press_a(flags=0):
    out("osascript", "-l", "JavaScript", HERE + "/../gui-update-probe/keys.js", str(gui.pid), "0/1/%d" % flags, "0/0/%d" % flags)


def leader_cells(name):
    """Picture the window, and count the leader's color in the strip's columns and right of them."""
    if not shot(name):
        return "an old image", 0
    subprocess.run(["sips", "-s", "format", "bmp", "%s/%s.png" % (WORK, name), "--out", WORK + "/shot.bmp"], stdout=subprocess.DEVNULL)
    data = open(WORK + "/shot.bmp", "rb").read()
    start, _, w, h, _, bits = struct.unpack("<IIiiHH", data[10:30])
    size, line = bits // 8, (w * bits // 8 + 3) // 4 * 4
    pw = cells()[0]
    edge = int((10 + 5 * cell[0] + 5) * w / pw)
    found = [0, 0]
    for y in range(abs(h)):
        for x in range(w):
            at = start + y * line + x * size
            b, g, r = data[at:at + 3]
            # A display's color profile shifts it a little.
            if r > 200 and b > 200 and g < 90:
                found[x >= edge] += 1
    os.remove(WORK + "/shot.bmp")
    return found


def strip_program(path):
    with open(WORK + "/strip.new", "w") as f:
        f.write(path + "\n")
    os.rename(WORK + "/strip.new", WORK + "/strip.txt")
    step("reload")


def alive(pid):
    return bool(out("ps", "-o", "pid=", "-p", pid))


def presses(who):
    return [m for l in log(who, "read") for m in re.findall(r"\[<0;(\d+;\d+)M", l)]


def pressed(who, want):
    until(lambda: want in presses(who), 20)
    return want in presses(who)


def tab_sizes():
    """Every size each tab's program was given: a change adds one."""
    return {k: log("tab" + k, "size") for k in "012"}


def size():
    return (log("drawer", "size") or ["none"])[-1].split()


def strip_checks():
    until(lambda: log("drawer", "size"), 60)
    check("its program starts with the window, as wide as the strip", (size()[0], state()["shown"]), ("5", False))
    begun = log("drawer", "start")
    check("... and is told which window that is", begun[0].split()[1], cells()[-1])
    step("tab1")
    # The first click only gives the window the keyboard.
    click_cell(50, 10, "tab")
    if not until(lambda: focused() == state()["pane"], 30):
        sys.exit("the window did not get the keyboard")
    time.sleep(2)
    tabs, first = tab_sizes(), state()["pane"]
    shot("1-start")
    step("key-x")
    until(lambda: "b'x'" in log("tab0", "read"), 15)
    check("a key reaches the tab and not the strip", ("b'x'" in log("tab0", "read"), "b'x'" in log("drawer", "read")), (True, False))
    # Control and A, the leader. A letter then ends it.
    press_a(1 << 18)
    in_strip, in_tab = leader_cells("1b-leader")
    check("holding the leader marks the tab's cursor and nothing in the strip", (in_strip, in_tab > 0), (0, True))
    press_a()
    before = presses("tab0")
    click_cell(3, 7, "strip")
    check("a click on the strip reaches its program, at the cell under it", pressed("drawer", "3;7"))
    check("... and not the tab, which keeps the keyboard", (presses("tab0"), focused(), state()["shown"]), (before, first, False))
    click_cell(1, 5, "tab")
    check("a click on the tab's first column reaches the tab", (pressed("tab0", "1;5"), "1;5" in presses("drawer")), (True, False))

    step("tab2")
    until(lambda: state()["pane"] != first)
    shot("2-other-tab")
    click_cell(2, 9, "strip")
    check("on another tab it is the same strip", (pressed("drawer", "2;9"), log("drawer", "start"), size()[0]), (True, begun, "5"))
    check("... and the split beside it keeps the keyboard", focused(), state()["pane"])

    step("toggle")
    until(lambda: state()["shown"] and size()[0] == "30")
    check("a toggle widens the same program and gives it the keyboard", (state()["shown"], size()[0], state()["domain"], log("drawer", "start")), (True, "30", "local", begun))
    shot("3-shown")
    click_cell(20, 4, "drawer")
    check("a click in it is at the cell under it, over the tab", pressed("drawer", "20;4"))
    # Column 28 of the tab is right of the drawer, and is a column that the drawer has as well.
    check("the pointer is moved beside it", out("osascript", "-l", "JavaScript", HERE + "/wheel.js", *cell_at(28, 6, "tab")).strip(), "")
    turns = lambda who: re.findall(r"\[<6[45];(\d+;\d+)M", " ".join(log(who, "read")))
    until(lambda: any(turns(k) for k in ("tab1", "tab2", "drawer")), 20)
    check("the wheel beside it turns the tab, at the cell under it", (set(turns("tab1")), turns("drawer")), ({"28;6"}, []))
    was = {k: presses("tab" + k) for k in "012"}
    click_cell(40, 4, "tab")
    until(lambda: not state()["shown"], 20)
    until(lambda: size()[0] == "5", 20)
    check("a click beside it returns it to the strip", (state()["shown"], size()[0]), (False, "5"))
    check("... and goes no further", {k: presses("tab" + k) for k in "012"}, was)
    shot("4-closed")
    check("no pane of a tab changed size", tab_sizes(), tabs)

    step("overlay")
    until(lambda: state()["overlay"], 20)
    click_cell(4, 11, "strip")
    check("beside the command overlay it is still there", (pressed("drawer", "4;11"), state()["overlay"]), (True, True))
    shot("5-overlay")
    step("overlay")

    step("smaller")
    until(lambda: cells()[2] < 100, 90)
    time.sleep(3)
    pw, ph, cols, rows, tw, th, full, _ = cells()
    check("in a smaller window it keeps its width and has the tab's height", size(), ["5", str(rows)])
    check("... and the tab has what is left", cols, int((pw - 30 - 5 * tw / cols) // (tw / cols)))
    step("fullscreen")
    until(lambda: cells()[6], 60)
    time.sleep(4)
    check("in full screen too", (size(), cells()[6]), (["5", str(cells()[3])], True))
    click_cell(3, 13, "strip")
    check("... where a click on it still lands", pressed("drawer", "3;13"))
    shot("6-fullscreen")
    step("fullscreen")
    until(lambda: not cells()[6], 60)
    time.sleep(4)

    tabs = tab_sizes()
    step("toggle")
    step("close")
    until(lambda: len(log("drawer", "start")) == 2, 30)
    until(lambda: size()[0] == "5", 20)
    check("closing the pane ends the program, and the strip has a new one", (len(log("drawer", "start")), size()[0], state()["shown"], len(json.loads(cli("list", "--format", "json")))), (2, "5", False, 3))
    os.kill(int(log("drawer", "start")[-1].split()[0]), 9)
    time.sleep(3)
    click_cell(3, 6, "strip")
    step("key-x")
    until(lambda: sum("b'x'" in log("tab" + k, "read") for k in "12"), 15)
    check("after its program is killed the tab still takes keys, at the same size", (bool(sum("b'x'" in log("tab" + k, "read") for k in "12")), tab_sizes()), (True, tabs))
    shot("7-ended")
    step("toggle")
    until(lambda: len(log("drawer", "start")) == 3, 30)
    until(lambda: state()["shown"], 20)
    check("the next toggle starts it again, shown", (len(log("drawer", "start")), state()["shown"], size()[0]), (3, True, "30"))
    step("toggle")
    until(lambda: size()[0] == "5", 20)
    check("... and the one after returns it to the strip", (state()["shown"], size()[0]), (False, "5"))

    pid = log("drawer", "start")[-1].split()[0]
    step("reload")
    time.sleep(2)
    check("a reload leaves its program alone", (alive(pid), len(log("drawer", "start"))), (True, 3))
    other = WORK + "/another.py"
    shutil.copy(HERE + "/program.py", other)
    strip_program(other)
    until(lambda: len(log("drawer", "start")) == 4 and size()[0] == "5", 30)
    check("one that names another program ends it and starts that", (alive(pid), len(log("drawer", "start")), size()[0]), (False, 4, "5"))
    strip_program(WORK + "/missing")
    errors = lambda: [l for l in open(WORK + "/gui.log") if "ERROR" in l]
    until(lambda: any("did not start" in l for l in errors()), 30)
    shot("8-missing")
    check("one that cannot start leaves the strip empty and says so in the log", len([l for l in errors() if "did not start" in l]), 1)
    # The key shows why, and the message does not stay when it is hidden.
    step("toggle")
    check("... which the key shows", until(lambda: state()["shown"], 20))
    # Read, not pictured: an unfocused window can stand still in the VM.
    step("text")
    with open(WORK + "/text.txt") as f:
        said = "".join(f.read().split())
    check("... with the reason", "/missing" in said or said[:300])
    shot("9-why")
    step("toggle")
    strip_program(other)
    until(lambda: len(log("drawer", "start")) == 5, 30)
    check("... and a reload that corrects it starts it", (len(log("drawer", "start")), state()["shown"]), (5, False))
    check("no program of a tab failed", [l for k in "012" for l in log("tab" + k, "failed")], [])
    check("the GUI logged no other error", [l for l in errors() if "missing" not in l][:3], [])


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
    strip_checks() if STRIP else drawer_checks()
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
