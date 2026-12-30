def read_until_closed(inputs):
    import os

    while True:
        data = os.read(0, 4096)
        if not data:
            return
        inputs.write(data)


def run(root, inputs):
    import ctypes
    import os
    import time

    def line(code):
        # A pair of inverse cells per bit rejects partial redraws. No other
        # line has this number until the scroll exercise starts.
        blue = b"\033[48;2;0;0;255m  "
        colors = (b"\033[48;2;255;0;0m  ", b"\033[48;2;0;255;0m  ")
        s = bytearray(blue)
        for bit in f"{code:012b}":
            s.extend(colors[int(bit)])
            s.extend(colors[int(bit) ^ 1])
        s.extend(blue + b"\033[0m  " + f"{code:04d}".encode())
        return bytes(s)

    def echo(n):
        os.write(1, b"\033[H" + line(n) + b"\033[5;1H\033[2K" + b"x" * n)

    deadline = time.monotonic() + 100
    while not (root / "configured").is_file():
        if time.monotonic() > deadline:
            return
        time.sleep(0.05)
    for n in range(1600, 2000):
        os.write(1, line(n) + b"\r\n")
    echo(0)
    (root / ("history." + str(os.getpid()))).touch()
    if os.getenv("CHECK_MEASURE") == "uptime":
        while not (root / "animate").is_file():
            if time.monotonic() > deadline:
                return
            time.sleep(0.1)
        k = 0
        while (root / "animate").is_file():
            k += 1
            code = 100 + k % 1200
            os.write(1, b"\033[H" + line(code) + b"\033[4;3H" + str(k).encode())
            time.sleep(0.042)
        os.write(1, b"\033[H" + line(1500))
        (root / ("done." + str(os.getpid()))).write_text(str(k))
        return read_until_closed(inputs)
    ticks = ctypes.CDLL(None).mach_absolute_time
    ticks.restype = ctypes.c_uint64
    trace = (root / ("producer." + str(os.getpid()))).open("w")
    count = 0
    while True:
        data = os.read(0, 4096)
        if not data:
            return
        arrival = ticks()
        inputs.write(data)
        for char in data:
            if char != ord("x"):
                return
            count += 1
            if os.environ["CHECK_MEASURE"].endswith("delayed"):
                time.sleep(0.100)
            begin = ticks()
            echo(count)
            done = ticks()
            print(count, len(data), arrival, begin, done, file=trace, flush=True)
