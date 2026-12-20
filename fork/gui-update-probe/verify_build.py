#!/usr/bin/env python3
"""Audit a staged GUI against Cargo's actual dep-info and host input manifest."""

import argparse
import hashlib
import json
import os
import re
import shlex
import subprocess
from pathlib import Path


def check(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def info(executable):
    data = json.loads(
        subprocess.check_output([executable, "--window-host-info"], timeout=30)
    )
    check(
        data["installation"]
        == hashlib.sha256(os.fsencode(executable.resolve())).hexdigest(),
        "different installation",
    )
    check(re.fullmatch(r"[0-9a-zA-Z._+-]+", data["build"]), "invalid build label")
    return data


def verify(root, output, identity):
    targets = shlex.split((output / "wezterm-gui.d").read_text().splitlines()[0])
    sources = {Path(t).resolve() for t in targets[1:]}
    check(all(f.exists() for f in sources), "missing build input")
    generated = [
        s
        for s in sources
        if s.is_relative_to(output / "build") and s.name == "egl_bindings.rs"
    ]
    check(len(generated) == 1, "ambiguous generated window bindings")
    generated = generated[0]
    # Only the version crate's actual release-label watch paths are
    # exempt. Do not read reflogs or accept arbitrary files under .git.
    release = set()
    for file in (output / "build").glob("wezterm-version-*/output"):
        log = file.read_text()
        if "cargo:rustc-env=WEZTERM_CI_TAG=" + identity["build"] + "\n" not in log:
            continue
        for s in re.findall(r"^cargo:rerun-if-changed=(.+)$", log, re.MULTILINE):
            item = (root / "wezterm-version" / s).resolve()
            if (
                item == root / ".tag"
                or item in [root / ".git/HEAD", root / ".git/logs/HEAD"]
                or item.is_relative_to(root / ".git/refs/heads")
            ):
                release.add(item)

    def matches(p):
        text = p.read_text()
        code = re.search(
            r"cargo:rustc-env=WINDOW_HOST_FINGERPRINT=([a-f0-9]{64})", text
        )
        return (
            code
            and hashlib.sha256(code[1].encode() + generated.read_bytes()).hexdigest()
            == identity["host_fingerprint"]
            and "cargo:rustc-env=GUI_ENGINE_FINGERPRINT="
            + identity["engine_fingerprint"]
            + "\n"
            in text
        )

    manifests = [
        p.parent / "out/window-host.inputs"
        for p in (output / "build").glob("wezterm-gui-*/output")
        if matches(p)
    ]
    check(
        manifests and len({m.read_bytes() for m in manifests}) == 1,
        "missing or ambiguous fingerprint manifest",
    )
    files = {}
    worker = []
    for row in manifests[0].read_text().splitlines():
        role, digest, relative = row.split(" ", 2)
        file = (root / relative).resolve()
        check(
            file not in files and file.is_relative_to(root),
            "invalid path in fingerprint manifest",
        )
        check(role in ("host", "renderer"), "unknown responsibility")
        check(
            hashlib.sha256(file.read_bytes()).hexdigest() == digest,
            "source changed since the build",
        )
        files[file] = digest
        if role == "renderer":
            worker.append(relative)
    missing = (
        {s for s in sources if not s.is_dir()} - set(files) - release - {generated}
    )
    check(not missing, f"{len(missing)} unclassified compiler inputs")
    check(
        worker and all(root / file in sources for file in worker),
        "unused renderer-only exemption",
    )
    return {
        "compiled_files": sum(not s.is_dir() for s in sources),
        "manifest_files": len(files),
        "release_inputs": len(sources & release),
        "generated": generated.name,
        "renderer": worker,
        **identity,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("gui", type=Path)
    ap.add_argument(
        "profile", type=Path, help="target directory containing wezterm-gui.d"
    )
    ap.add_argument("--compare", type=Path, help="previously verified JSON report")
    ap.add_argument("--change", choices=["renderer", "resident", "label"])
    args = ap.parse_args()
    result = verify(Path.cwd().resolve(), args.profile.resolve(), info(args.gui))
    if args.compare:
        old = json.loads(args.compare.read_bytes())
        host = old["host_fingerprint"] != result["host_fingerprint"]
        engine = old["engine_fingerprint"] != result["engine_fingerprint"]
        different = old["build"] != result["build"]
        check(
            args.change in ("renderer", "resident", "label"),
            "expected kind of change missing",
        )
        if args.change == "renderer":
            check(not host and engine and different, "renderer change not isolated")
        elif args.change == "resident":
            check(host and different, "resident change was accepted as compatible")
        else:
            check(
                not host and not engine and different,
                "release label affects compatibility",
            )
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
