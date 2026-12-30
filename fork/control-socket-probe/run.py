#!/usr/bin/env python3
"""One throwaway server with `separate_control_socket`: what each of its two sockets answers.

    run.py --cli PATH --server PATH [--stock PATH]

--stock is another `wezterm` that asks the look-only socket the same things. Every
command names this run's own socket, and HOME is this run's own folder.
"""
import argparse, json, os, pathlib, shutil, subprocess, sys, tempfile, time

parser = argparse.ArgumentParser()
parser.add_argument("--cli", required=True)
parser.add_argument("--server", required=True)
parser.add_argument("--stock")
opt = parser.parse_args()
root = pathlib.Path(tempfile.mkdtemp(prefix="ctl.", dir="/private/tmp"))
sock = root / "m.sock"
control = pathlib.Path(str(sock) + ".control")
cfg = root / "c.lua"
cfg.write_text("return { unix_domains = { { name = 'probe', socket_path = '%s', separate_control_socket = true } } }\n" % sock)
bad = []


def step(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else f"\n     {detail}"))
    ok or bad.append(name)


def run(path, *args, cli=opt.cli, flags=("--skip-config",)):
    keep = {k: os.environ[k] for k in ("LANG", "USER", "LOGNAME") if k in os.environ}
    env = {**keep, "HOME": str(root), "PATH": "/usr/bin:/bin", "TERM": "xterm-256color"}
    if path is not None:
        assert pathlib.Path(path).is_relative_to(root)
        env["WEZTERM_UNIX_SOCKET"] = str(path)
    return subprocess.run([cli, *flags, "cli", "--no-auto-start", "--prefer-mux", *map(str, args)],
                          env=env, capture_output=True, text=True, timeout=20)


def rows(path=control):
    out = run(path, "list", "--format", "json")
    assert out.returncode == 0, out.stderr[-300:]
    return json.loads(out.stdout)


def picture():
    """Everything a change would show in, the terminal's own text included."""
    skip = {"cursor_x", "cursor_y"}
    state = [{k: v for k, v in r.items() if k not in skip} for r in rows()]
    return json.dumps([state, [run(control, "get-text", "--pane-id", r["pane_id"]).stdout for r in rows()]], sort_keys=True)


keep = {k: os.environ[k] for k in ("LANG", "USER", "LOGNAME") if k in os.environ}


def serve():
    return subprocess.Popen([opt.server, "--config-file", str(cfg), "--", "/bin/cat"], cwd=root, stdin=subprocess.DEVNULL,
                            stdout=open(root / "log", "w"), stderr=subprocess.STDOUT,
                            env={**keep, "HOME": str(root), "PATH": "/usr/bin:/bin", "TERM": "xterm-256color"})


def end_server():
    if server.poll() is None:
        server.terminate()
        try:
            server.wait(8)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait()


server = serve()
try:
    end = time.time() + 20
    while not sock.is_socket():
        assert server.poll() is None and time.time() < end, (root / "log").read_text()[-600:]
        time.sleep(0.02)
    step("both sockets are there as soon as the first is found", control.is_socket())
    while not (run(control, "list").returncode == 0 and rows()):
        time.sleep(0.1)

    first = rows()[0]
    window = first["window_id"]
    for _ in range(2):
        out = run(control, "spawn", "--window-id", window, "--", "/bin/sh", "-c", "echo SOCK=$WEZTERM_UNIX_SOCKET; exec cat")
        step("the control socket opens a tab", out.returncode == 0, out.stderr[-300:])
    pane = int(out.stdout)
    out = run(control, "split-pane", "--pane-id", pane, "--", "/bin/cat")
    step("the control socket splits a pane", out.returncode == 0, out.stderr[-300:])
    split = int(out.stdout)
    time.sleep(0.5)
    text = run(sock, "get-text", "--pane-id", pane).stdout.replace("\n", "")
    step("a pane that the control socket opened inherits the look-only socket", f"SOCK={sock}" in text and ".control" not in text, repr(text))

    tab = next(r["tab_id"] for r in rows() if r["pane_id"] == pane)
    asks = {
        "list": ["list", "--format", "json"], "list-clients": ["list-clients", "--format", "json"],
        "get-text": ["get-text", "--pane-id", pane],
        "get-pane-direction": ["get-pane-direction", "--pane-id", pane, "Down"],
    }
    changes = {
        "kill-pane": ["kill-pane", "--pane-id", split],
        "spawn": ["spawn", "--window-id", window, "--", "/bin/cat"],
        "spawn --new-window": ["spawn", "--new-window", "--", "/bin/cat"],
        "split-pane": ["split-pane", "--pane-id", pane, "--", "/bin/cat"],
        "send-text": ["send-text", "--pane-id", pane, "typed"],
        "send-text --no-paste": ["send-text", "--no-paste", "--pane-id", pane, "typed"],
        "adjust-pane-size": ["adjust-pane-size", "--pane-id", pane, "--amount", 3, "Down"],
        "move-pane-to-new-tab": ["move-pane-to-new-tab", "--pane-id", split],
        "set-tab-title": ["set-tab-title", "--tab-id", tab, "renamed"],
        "set-window-title": ["set-window-title", "--window-id", window, "renamed"],
        "set-window-name": ["set-window-name", "--window-id", window, "renamed"],
        "rename-workspace": ["rename-workspace", "--workspace", "default", "renamed"],
        "zoom-pane": ["zoom-pane", "--pane-id", pane, "--zoom"],
        "activate-pane": ["activate-pane", "--pane-id", pane],
        "activate-tab": ["activate-tab", "--tab-id", tab],
        "activate-pane-direction": ["activate-pane-direction", "--pane-id", pane, "Down"],
        "tlscreds": ["tlscreds"],
    }
    clis = {"engine": opt.cli, **({"stock": opt.stock} if opt.stock else {})}
    if "set-window-name" not in run(control, "--help").stdout:
        del changes["set-window-name"]
    for who, cli in clis.items():
        if who == "stock":
            changes.pop("set-window-name", None)
        for name, args in asks.items():
            out = run(sock, *args, cli=cli)
            step(f"{who}: {name} is answered on the look-only socket", out.returncode == 0, out.stderr[-300:])
        for name, args in changes.items():
            before = picture()
            out = run(sock, *args, cli=cli)
            same = picture() == before
            step(f"{who}: {name} is refused and changes nothing",
                 out.returncode != 0 and "is refused" in out.stderr and same,
                 f"exit {out.returncode}, unchanged {same}: {out.stderr[-300:]}")

    out = run(sock, "kill-pane", "--pane-id", split, flags=("--config-file", str(cfg)))
    step("a config file that declares the server does not open the way", out.returncode != 0 and "is refused" in out.stderr, out.stderr[-300:])
    out = run(control, "list", flags=("--config-file", str(cfg)))
    step("a config file admits the control socket of a server that it declares", out.returncode == 0, out.stderr[-300:])
    out = run(None, "kill-pane", "--pane-id", split, flags=("--config-file", str(cfg)))
    step("without the variable a command reaches the look-only socket", out.returncode != 0 and "is refused" in out.stderr, out.stderr[-300:])

    # The same requests change something when the control socket is named.
    for name in ("send-text", "set-tab-title", "zoom-pane", "kill-pane"):
        before = picture()
        out = run(control, *changes[name])
        time.sleep(0.3)
        step(f"{name} works on the control socket", out.returncode == 0 and picture() != before, out.stderr[-300:])

    # The next server on the same path does not have the option.
    end_server()
    step("a server that ended leaves its control socket file behind", control.exists())
    cfg.write_text(cfg.read_text().replace(", separate_control_socket = true", ""))
    server = serve()
    while not (run(sock, "list").returncode == 0 and rows(sock)):
        assert server.poll() is None, (root / "log").read_text()[-600:]
        time.sleep(0.1)
    step("a server without the option removes that file", not control.exists())
    out = run(sock, "spawn", "--window-id", rows(sock)[0]["window_id"], "--", "/bin/cat")
    step("and takes changes on its one socket", out.returncode == 0 and len(rows(sock)) == 2, out.stderr[-300:])
finally:
    end_server()
    shutil.rmtree(root, ignore_errors=True)
print(f"{len(bad)} failed" if bad else "all passed")
sys.exit(1 if bad else 0)
