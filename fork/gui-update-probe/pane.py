# Only a synthetic input/resize sentinel in the isolated checks VM.
import os
import select
import signal
import sys
import tty
from pathlib import Path

if os.getenv("CHECKS_VM") != "1":
    sys.exit(2)
root = Path(os.environ["CHECK_ROOT"])
pid = str(os.getpid())
if sys.argv[1:] == ["preview"]:
    import json

    (root / ("started." + pid)).touch()
    request = json.loads(sys.stdin.buffer.readline())
    if request.get("text") != "/synthetic/preview.swift":
        sys.exit(4)
    (root / ("preview." + pid)).touch()
    print("ready", flush=True)
    if sys.stdin.buffer.read():
        sys.exit(5)
    (root / ("closed." + pid)).touch()
    sys.exit(0)
tty.setraw(0)
if sys.argv[1:] == ["close-input"]:
    import time

    signal.signal(signal.SIGHUP, signal.SIG_IGN)
    os.write(1, b"\033]2;Closed-input-check\007")
    (root / "input-ready").touch()
    if os.read(0, 1) != b"a":
        sys.exit(6)
    for fd in (0, 1, 2):
        os.close(fd)
    (root / "input-closed").touch()
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline and not (root / "finish").is_file():
        time.sleep(0.02)
    (root / "done").touch()
    sys.exit(0)
report_mouse = sys.argv[1:] == ["report-mouse"]
if report_mouse:
    if os.getenv("CHECK_OVERLAY_KEYS") in ("leader", "table"):
        os.write(1, b"find z here\r\n")
    if os.getenv("CHECK_OVERLAY_KEYS") == "search":
        os.write(1, b"find Spot-065 here\r\n")
    if os.getenv("CHECK_ORDERED_INPUT") in ("deferred-search", "deferred-search-click"):
        os.write(1, b"find x here\r\n")
    if os.getenv("CHECK_ORDERED_INPUT") == "deferred-history":
        for index in range(80):
            os.write(1, f"Historical row {index}\r\n".encode())
    os.write(1, b"\033[?1000h\033[?1006h")
    if os.getenv("CHECK_ORDERED_INPUT"):
        os.write(1, b"\033]2;Reporting split\007")
inputs = (root / ("input." + pid)).open("wb", buffering=0)
sizes = (root / ("resize." + pid)).open("wb", buffering=0)
signal.signal(signal.SIGWINCH, lambda *_: sizes.write(b"+"))
if os.getenv("CHECK_NATIVE_INPUT") in ("pinyin", "pinyin-display", "dead-key"):
    # The colored cells and input file come from the same PTY. Neither
    # pane numbering nor native window creation order determines focus.
    cyan = sys.argv[1:] == ["cyan"]
    (root / ("marker." + pid)).write_text("cyan" if cyan else "magenta")
    os.write(1, b"\033[48;2;0;255;255m  \033[0m " if cyan else b"\033[48;2;255;0;255m  \033[0m ")
history = os.getenv("CHECK_HISTORY")
if history == "active-overlap":
    import base64
    import time

    os.write(1, b"\033[?25l\033[32mRetained window\033[0m\r\n")
    while not (root / "draw-overlap").exists():
        time.sleep(0.04)
    # Same pixels, coordinates and stacking order with separate identifiers.
    pixels = base64.b64encode(bytes([255, 0, 0, 255]) * 64)
    for number in (101, 102):
        image = f"\033_Ga=t,f=32,s=8,v=8,i={number},q=2;".encode()
        os.write(1, image + pixels + b"\033\\")
        os.write(1, f"\033[3;1H\033_Ga=p,i={number},z=0,c=9,r=3,q=2;\033\\".encode())
    os.write(1, b"\033[3;18H\033[48;2;255;0;255m            \033[0m\033[9;1H")
    (root / ("painted." + pid)).touch()
elif history:
    os.write(
        1,
        b"\033[?25l"
        + b"\033[38;2;0;255;0mpast row\033[0m\r\n" * 99
        + b"\033[48;2;0;255;255m        \033[0m\r\n\033[48;2;255;0;255m        \033[0m",
    )
elif os.getenv("CHECK_FULLSCREEN"):
    os.write(1, b"\033[38;2;0;255;0mRetained \033[38;2;255;0;255mwindow\033[0m\r\n")
else:
    os.write(1, b"\033[32mRetained window\033[0m\r\n")
if os.getenv("CHECK_NATIVE_INPUT") == "replay":
    from replay import prompt

    prompt(root, inputs)
    sys.exit(0)
if os.getenv("CHECK_MEASURE"):
    from echo import run

    run(root, inputs)
    sys.exit(0)
if os.getenv("CHECK_NATIVE_INPUT") == "hover":
    os.write(1, b"    /synthetic/preview.swift\r\n")
if os.getenv("CHECK_NATIVE_INPUT") == "drag":
    os.write(1, b"A0123456789\r\nB0123456789\r\nC0123456789\r\n")
if os.getenv("CHECK_TEXT_TARGET") == "link-target":
    os.write(
        1,
        b"page: \033]8;;https://example.invalid/ink\033\\Open report\033]8;;\033\\\r\n",
    )
elif os.getenv("CHECK_TEXT_TARGET") == "wrapped-target":
    os.write(1, b"   alpha\r\n         Omega\r\n")
if sys.argv[1:] == ["view"]:
    os.write(1, b"OverlayOnly\r\n")
    (root / ("local." + pid)).touch()
if os.getenv("CHECK_PROJECTS") or os.getenv("CHECK_PANELS"):
    (root / ("pane." + pid)).write_text(os.environ["WEZTERM_PANE"])
if os.getenv("CHECK_PANELS"):
    os.write(1, b"Choice1 Choice2 Choice3 Choice4\r\n")
if os.getenv("CHECK_MEDIA"):
    # A high-chroma terminal image in the scrollback, below a known match.
    # Generate only test data. Don't depend on any external image or font.
    import base64
    import struct
    import zlib

    def chunk(tag, data):
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data))
        )

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", 64, 32, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress((b"\0" + b"\xff\0\0" * 64) * 32))
    png += chunk(b"IEND", b"")
    tile = (
        b"\033]1337;File=inline=1;size="
        + str(len(png)).encode()
        + b";width=9;height=2;preserveAspectRatio=0:"
        + base64.b64encode(png)
        + b"\a\r\n"
    )

if os.getenv("CHECK_READING"):
    for item in range(90):
        if item == 67 and os.getenv("CHECK_MEDIA"):
            os.write(1, tile)
            os.write(
                1,
                b"\033]8;;https://example.invalid/synthetic\033\\A different label\033]8;;\033\\\r\n",
            )
        os.write(1, f"row {item:03d}  Spot-{item:03d}  wide: 中国  END\r\n".encode())
stream = os.getenv("CHECK_STREAM")
move_cursor = os.getenv("CHECK_MOVE_CURSOR")
if os.getenv("CHECK_NATIVE_INPUT") == "pinyin-display":
    # Use the terminal's own reverse-video text as an independent image
    # of the marked letters. A solid cursor alone cannot match it.
    import time

    for name, text in (("preedit", b"\033[?25l\033[7mni hao\033[0m"), ("literal", "你好".encode())):
        trigger = root / (name + "." + pid)
        while not select.select([0], [], [], 0.025)[0]:
            if trigger.exists():
                os.write(1, text)
                while trigger.exists():
                    time.sleep(0.025)
                os.write(1, b"\r\033[2K\033[?25h")
                break
row = 0
while True:
    if move_cursor and not select.select([0], [], [], 0.08)[0]:
        if (root / "move-cursor").exists():
            os.write(1, b"\033[4;7H")
            move_cursor = None
        continue
    if stream and not select.select([0], [], [], 0.013)[0]:
        if (root / "stream").exists():
            row += 1
            # Write a real scrolling line, then encode the output number
            # in the first three rows. The blue cell gives the unit. Use
            # magenta and cyan to avoid the window controls' colors.
            if row == 1:
                os.write(1, b"\033[4;1H")
            offset, middle, low = (row >> 10) & 31, (row >> 5) & 31, row & 31
            os.write(
                1,
                f"output {row}\r\n".encode()
                + b"\0337\033[H\033[2K\033[48;2;0;0;255m \033[0m"
                + f"\033[2;{offset+1}H\033[2K\033[48;2;255;0;255m".encode()
                + b" " * (low + 1)
                + b"\033[0m\033[3;1H\033[2K\033[48;2;0;255;255m"
                + b" " * (middle + 1)
                + b"\033[0m\0338",
            )
            if row % 10 == 0:
                (root / ("streamed." + pid)).write_text(str(row))
        continue
    data = os.read(0, 4096)
    if not data:
        break
    inputs.write(data)
    if report_mouse:
        if os.getenv("CHECK_ORDERED_INPUT") == "split-reporting":
            if data.endswith(b"M") and not (root / "mode-off").exists():
                (root / "mode-off").touch()
                os.write(1, b"\033[?1000l\033]2;Reports off\007")
            elif data == b"y":
                os.write(1, b"\033[?1002h\033]2;Drags only\007")
        # Sending SGR button reports back would parse them as display commands.
        continue
    if os.getenv("CHECK_SHADER") == "pane-shader" and data == b"\x7f":
        os.write(1, b"\b \b")
    elif os.getenv("CHECK_INPUT_MARKERS") and data in (b"x", b"y"):
        # Color the glyph itself, away from the cursor at the right margin.
        ink = (
            b"\033[2;1H\033[38;2;255;0;255m"
            if data == b"x" else b"\033[2;2H\033[38;2;0;255;255m"
        )
        os.write(1, ink + data + b"\033[0m")
    else:
        os.write(1, data)
