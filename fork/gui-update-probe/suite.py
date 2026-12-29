"""Run the installed-style application on synthetic clients in the checks VM."""

import argparse
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from verify_build import check, info

HERE = Path(__file__).resolve().parent
INTERACTIONS = [
    "group",
    "input",
    "drag",
    "split-drag",
    "split-chord",
    "split-shift",
    "split-reporting",
    "hover",
    "repeat",
    "shortcut-paste",
    "focus-loss",
    "dead-key",
    "pinyin",
    "pinyin-display",
    "reading",
    "reading-media",
    "active-overlap",
    "grow-direct",
    "grow-worker",
    "interactions",
    "selectors",
    "projects",
    "projects-peer",
    "panels",
    "registry-palette",
    "registry-launcher",
    "registry-actions",
    "character",
    "launcher",
    "pane-labels",
    "quick-select",
    "debug",
    "tab-fit",
    "tab-fit-one",
    "tab-fit-seven",
    "group-popup",
    "group-hints",
    "group-grid",
    "group-expand-fit",
    "link-target",
    "wrapped-target",
    "command-view",
    "command-retirement",
    "shader",
    "pane-shader",
    "animated",
    "lantern",
    "packing",
]
CONNECTIONS = [
    "transport",
    "keys-legacy",
    "keys-direct",
    "keys-uncomposed",
    "keys-split",
    "measure-uptime",
    "scene",
    "identity",
    "pair",
    "topology",
    "busy-host",
    "stale-socket",
    "closed-input",
    "closed-input-gui",
    "attach-many",
    "late-attach",
    "output",
    "native-lua",
    "desktop",
    "background-control",
    "background-cursor",
    "background-lua",
    "minimized",
    "leave-native",
    "leave-desktop",
    "death",
    "owner-death",
]


def verify_program(binary):
    check(
        binary.name == "wezterm-gui" and binary.parents[2].suffix == ".app",
        "signed GUI bundle required",
    )
    subprocess.run(
        ["/usr/bin/codesign", "--verify", "--strict", "--deep", binary.parents[2]],
        timeout=30,
        capture_output=True,
        check=True,
    )


def run_case(name, cmd, env, timeout=260):
    print("running", name, flush=True)
    start = time.monotonic()
    # Redirect to a file so a descendant holding stderr cannot prevent
    # collection of this case or the launch of the next one.
    failure = None
    with tempfile.TemporaryFile() as log:
        try:
            child = subprocess.Popen(
                cmd,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
        except OSError:
            failure = "launch"
            code = 127
        else:
            try:
                code = child.wait(timeout)
            except subprocess.TimeoutExpired:
                failure = "timeout"
                code = 124
                # The Python drivers unwind their own finally blocks to
                # reap the GUI, server and helper and restore the keyboard.
                child.send_signal(signal.SIGINT)
                try:
                    child.wait(timeout=45)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
                    failure = "timeout during cleanup"
        log.seek(0)
        output = log.read().decode(errors="replace")
    checks = [line[:220] for line in output.splitlines() if line.startswith("PASS ")]
    passed = bool(
        code == 0
        and checks
        and not any(s.startswith(("FAIL ", "SKIP")) for s in output.splitlines())
    )
    record = {
        "name": name,
        "exit": code,
        "passed": passed,
        "observations": checks,
        "seconds": round(time.monotonic() - start, 2),
    }
    record["observed"] = [
        line[:490]
        for line in output.splitlines()
        if line.startswith(
            (
                "generation ",
                "operation ",
                "search pixel changes ",
                "panel pixel differences ",
                "initial windows ",
                "tab measurements ",
                "tab frame count ",
                "dispatch totals ",
                "dispatch ",
                "supervisor ",
                "metric intervals ",
                "copy evidence ",
                "selected card bounds ",
                "window ",
                "witness ",
                "key series ",
                "steady sample ",
                "failed input observations ",
                "fullscreen transition ",
                "original measured fills ",
                "repacked measured fills ",
            )
        )
    ]
    if failure:
        record["failure"] = failure
    if not passed:
        record["locations"] = re.findall(r'[\w-]+\.py", line [0-9]+', output)[-5:]
        print("FAILED", name, failure or code, record["locations"], flush=True)
    return record


def paced_rounds():
    for order in (
        ("direct", "split", "swaps", "delayed"),
        ("split", "delayed", "direct", "swaps"),
        ("direct", "swaps", "delayed", "split"),
    ):
        yield order
        yield order[::-1]


def main():
    check(os.environ.get("CHECKS_VM") == "1", "checks VM only")
    parser = argparse.ArgumentParser()
    parser.add_argument("suite", choices=("integrated", "acceptance"))
    parser.add_argument("gui", type=Path)
    parser.add_argument("--launcher", type=Path, required=True)
    parser.add_argument(
        "--renderer",
        type=Path,
        required=True,
        help="compatible application with balanced row layout",
    )
    parser.add_argument(
        "--incompatible",
        type=Path,
        required=True,
        help="application with a modified host",
    )
    parser.add_argument(
        "--output",
        type=Path,
        required=True,
        help="new results folder on the shared volume",
    )
    parser.add_argument(
        "--previous", type=Path, help="pre-host application for first migration"
    )
    parser.add_argument(
        "--ssh-helper", type=Path, help="compiled private pipe SSH fixture"
    )
    args = parser.parse_args()
    complete = args.suite == "acceptance"
    if complete and (not args.previous or not args.ssh_helper):
        parser.error("acceptance needs --previous and --ssh-helper")
    for gui in (args.gui, args.renderer, args.incompatible):
        verify_program(gui)
    old, alternate, changed = map(info, (args.gui, args.renderer, args.incompatible))
    check(
        old["host_fingerprint"]
        == alternate["host_fingerprint"]
        != changed["host_fingerprint"],
        "host controls",
    )
    check(
        old["engine_fingerprint"] != alternate["engine_fingerprint"], "renderer control"
    )
    if complete:
        verify_program(args.previous)
        check(args.ssh_helper.is_file(), "missing private SSH fixture")
    args.output.mkdir(parents=True, exist_ok=False)
    result = {
        "launch": old,
        "compatible": alternate,
        "host_change": changed,
        "cases": [],
    }

    def run(name, cmd, env, timeout=260):
        record = run_case(name, cmd, env, timeout)
        result["cases"].append(record)
        with (args.output / "results.tmp").open("w") as fp:
            json.dump(result, fp, indent=2)
        (args.output / "results.tmp").replace(args.output / "results.json")
        return record["passed"]

    def probe(name, folder=None):
        out = args.output / (folder or name)
        out.mkdir()
        env = dict(os.environ, CHECK_OBSERVATIONS=str(out), CHECK_CAPTURE_EVIDENCE=name)
        gui = args.previous if name == "keys-legacy" else args.gui
        cmd = [sys.executable, "-B", HERE / "probe.py", name, gui]
        if name == "pair":
            cmd.append(args.renderer)
        if name == "packing":
            cmd.extend([args.launcher, args.renderer, args.incompatible])
        if name in ("projects", "projects-peer", "lantern") or name.startswith("measure-"):
            cmd.append(args.launcher / "configs/wezterm")
        run(out.name, cmd, env)
        return out

    for name in INTERACTIONS:
        probe(name)
    if complete:
        for name in CONNECTIONS:
            probe(name)
        tests = args.launcher / "tests/wezterm-mux-server"
        run(
            "connections",
            [
                sys.executable,
                "-B",
                tests / "in_place_gui_run.py",
                args.gui,
                args.ssh_helper,
            ],
            os.environ,
            470,
        )
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="reopen-") as tmp:
            bundle = Path(tmp) / "WezTerm.app"
            shutil.copytree(args.gui.parents[2], bundle, symlinks=True)
            env = dict(
                os.environ,
                RELOAD_GUI_RUN_REQUIRED="1",
                VITERM_RELOAD_BIN_DIR=str(bundle / "Contents/MacOS"),
                RELOAD_GUI_RUN_LEGACY=str(args.previous),
            )
            run("reopen", [sys.executable, "-B", tests / "reload_gui_run.py"], env, 560)
        trials = []
        for index, order in enumerate(paced_rounds(), 1):
            for mode in order:
                case = "measure-paced-" + mode
                trials.append(probe(case, f"{case}-{index}"))
        run(
            "comparison",
            [
                sys.executable,
                "-B",
                HERE / "compare_runs.py",
                "--require-paired",
                "--output",
                args.output / "timing.json",
                *trials,
            ],
            os.environ,
        )
    failed = [r["name"] for r in result["cases"] if not r["passed"]]
    check(not failed, "failed guest scenarios: " + ", ".join(failed))
    print("PASS", args.suite, len(result["cases"]), "synthetic client checks")


if __name__ == "__main__":
    main()
