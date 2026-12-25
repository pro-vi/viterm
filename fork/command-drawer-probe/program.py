#!/usr/bin/env python3
"""program.py <out> <who>: a pane's program. Logs its size at start and on each
SIGWINCH, and every byte it reads, with mouse and focus reporting on. `h` asks
the window to hide the drawer, `q` ends it."""
import os, select, signal, sys, time, tty
out, who = sys.argv[1:3]
name = who + (os.environ.get("WEZTERM_PANE", "?") if who == "tab" else "")
def log(*words):
    with open(out + "/log.txt", "a") as f:
        print(name, *words, file=f)
    with open(out + "/times.txt", "a") as f:
        print("%.2f" % time.time(), name, *words, file=f)
def draw(*_):
    c, r = os.get_terminal_size()
    log("size", c, r)
    text = (name.upper() + " ") * 60
    sys.stdout.write("\x1b[2J\x1b[H" + "\r\n".join((str(i).rjust(3) + " " + text)[:c] for i in range(r)))
    sys.stdout.flush()
def hung_up(*_):
    raise SystemExit("SIGHUP")
log("start", os.getpid(), os.environ.get("WEZTERM_WINDOW"))
signal.signal(signal.SIGWINCH, draw)
signal.signal(signal.SIGHUP, hung_up)
tty.setcbreak(0)
sys.stdout.write("\x1b[?1000h\x1b[?1006h\x1b[?1004h\x1b[?25l")
draw()
def loop():
    while True:
        try:
            got = os.read(0, 4096)
        except InterruptedError:
            continue
        log("read", got)
        if b"h" in got:
            sys.stdout.write("\x1b]1337;SetUserVar=drawer=%s\x07" % ("aGlkZQ==" if time.time_ns() % 2 else "aGlkZTI="))
            sys.stdout.flush()
        if b"q" in got:
            break
try:
    loop()
    log("ended")
except SystemExit:
    log("hung up")
except BaseException as why:
    log("failed", repr(why))
    raise
