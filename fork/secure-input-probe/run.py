#!/usr/bin/python3 -B
"""checks-vm run --timeout 420 -- fork/secure-input-probe/run.py "$PWD/target/release"

Run in a fresh guest directory with copies of the supplied executables.
Only generated input goes to the disposable GUI. No screen capture is needed.
"""

import ctypes
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import termios
import time
from contextlib import ExitStack

if os.getenv("CHECKS_VM") != "1":
    raise SystemExit("checks VM only")

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "gui-update-probe"))
from probe import check, endpoint, final_answer, keys, request_for, stop, wait_for

enabled = ctypes.CDLL("/System/Library/Frameworks/Carbon.framework/Carbon").IsSecureEventInputEnabled
enabled.restype = ctypes.c_ubyte


def prompt(root):
    check(os.isatty(0), "expected a PTY")
    original = termios.tcgetattr(0)
    for n in (1, 2):
        wait_for((root / f"start{n}").exists, "prompt not requested", 180)
        mode = termios.tcgetattr(0)
        mode[3] = (mode[3] | termios.ICANON) & ~termios.ECHO
        termios.tcsetattr(0, termios.TCSANOW, mode)
        try:
            os.write(1, b"Hidden: ")
            check(os.read(0, 32) == b"abc\n", "test word did not reach the prompt")
            check(enabled(), "flag dropped before echo restoration")
            os.write(1, b"\n")
            # The final write precedes the mode change. No output follows it.
            time.sleep(0.5)
        finally:
            original[3] |= termios.ECHO
            termios.tcsetattr(0, termios.TCSANOW, original)
        (root / f"done{n}").touch()


def expect(pid, label):
    wanted = pid is not None
    wait_for(lambda: bool(enabled()) == wanted, f"{label}: flag did not reach {wanted}", 6)
    data = subprocess.check_output(["/usr/sbin/ioreg", "-l", "-w", "0"], timeout=10)
    holders = {int(p) for p in re.findall(rb'"kCGSSessionSecureInputPID"\s*=\s*(\d+)', data)} - {0}
    check(holders == ({pid} if wanted else set()), f"{label}: wrong holder")
    check(bool(enabled()) == wanted, f"{label}: flag changed during observation")


def replace_renderer(pid):
    state = endpoint(pid, "inspect")
    check(state["views"] == 1 and state["epoch"] is not None, "missing attachment")
    for generation in (1, 2):
        ticket = request_for(state)
        endpoint(pid, "update", **ticket)

        def receipt():
            check(enabled(), "lost secure input during renderer change")
            return final_answer(pid, ticket)

        reply = wait_for(receipt, "missing renderer receipt")
        check(reply["status"] == "committed", "renderer did not commit")
        new = endpoint(pid, "inspect")
        check(new["instance"] == state["instance"] and new["epoch"] == state["epoch"], "host changed")
        check(new["generation"] == generation and new["renderer_pid"]
              and new["renderer_pid"] != state["renderer_pid"], "renderer did not change")
        expect(pid, "renderer change")
        state = new


def run(source, mux):
    label = "server" if mux else "local"
    expect(None, "before launch")
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(dir="/tmp", prefix="hidden-")))
        sock = root / "sock"
        keep = ("HOME", "PATH", "LANG", "TMPDIR", "CHECKS_VM")
        env = {k: os.environ[k] for k in keep if k in os.environ}
        env.update(PROMPT_ROOT=str(root), PROMPT_MUX=str(int(mux)), WEZTERM_UNIX_SOCKET=str(sock))

        def launch(name, *args):
            binary = shutil.copy2(source / name, root / name)
            cmd = [binary, "--config-file", HERE / "config.lua", *args]
            if name == "wezterm-gui" and not mux:
                script = 'export WEZTERM_UNIX_SOCKET="$HOME/.local/share/wezterm/gui-sock-$$"'
                cmd = ["/bin/sh", "-c", script + '; exec "$@"', "fixture", *cmd]
            proc = subprocess.Popen(cmd, env=env, cwd=root, stdin=subprocess.DEVNULL,
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            stack.callback(stop, proc)
            return proc

        program = ["/usr/bin/python3", "-IB", Path(__file__).resolve(), "--prompt", root]
        if mux:
            server = launch("wezterm-mux-server", "--", *program)
            wait_for(lambda: sock.is_socket() and (root / "sock.control").is_socket(), "no listeners")
            gui = launch("wezterm-gui", "connect", "--class", root.name, "fixture")
        else:
            gui = launch("wezterm-gui", "start", "--always-new-process",
                         "--class", root.name, "--", *program)
        # A connected window can be visible before the first Lua focus event.
        subprocess.run(["osascript", "-l", "JavaScript", HERE / "focus.js", str(gui.pid)],
                       check=True, timeout=90)

        def press(*codes):
            check(gui.poll() is None, "window process exited")
            keys(gui.pid, *(f"{code}/{down}" for code in codes for down in (1, 0)))

        wait_for((root / "focused").exists, "window never got keyboard focus", 20)
        expect(None, "visible input")
        (root / "start1").touch()
        expect(gui.pid, "hidden prompt")
        # Function keys and Escape, posted to the guest process alone.
        for name, start, end in (
            ("copy", 122, 53), ("search", 120, 53), ("launcher", 99, 53),
            ("drawer", 118, 118), ("overlay", 96, 96), ("show again", 96, 96),
            ("picker", 97, 53), ("split", 98, 100), ("tab", 109, 103),
            ("disable detection", 111, 111),
        ):
            press(start)
            expect(None, name)
            press(end)
            expect(gui.pid, "return from " + name)
        if mux:
            server.send_signal(signal.SIGSTOP)
            try:
                expect(None, "stopped server")
                check(server.poll() is None and gui.poll() is None, "process exited")
            finally:
                server.send_signal(signal.SIGCONT)
            expect(gui.pid, "server resumed")
            replace_renderer(gui.pid)
        press(0, 11, 8, 36)  # abc and Return
        wait_for((root / "done1").exists, "word not received", 8)
        expect(None, "silent echo restoration")
        (root / "start2").touch()
        expect(gui.pid, "second prompt")
        press(101)  # F9
        expect(None, "quit")
        check(gui.wait(12) == 0, "abnormal quit")
        print("PASS", label, flush=True)


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--prompt":
        prompt(Path(sys.argv[2]))
    elif len(sys.argv) == 2:
        for remote in (False, True):
            run(Path(sys.argv[1]).resolve(), remote)
    else:
        raise SystemExit(__doc__)
