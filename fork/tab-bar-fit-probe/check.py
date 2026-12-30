"""check.py <run>.jsonl...: judges what probe.lua recorded.

Exit 0, pass: every run read reports in the gap between a change and the paint
that follows it, and none of them was an old one. Exit 1: an old report was
handed out, or a status event after a change never read the new one, or the
events did not stop. Exit 3: a run cannot tell, because it never read in the
gap or its settled readings disagree.
"""
import collections
import json
import sys


def judge(path):
    rows = [json.loads(line) for line in open(path)]
    steps = {r["step"]: r["label"] for r in rows if r["kind"] == "step"}
    idle = [s for s, label in steps.items() if label == "idle"]
    steps = {s: label for s, label in steps.items() if label != "idle"}
    samples = [r for r in rows if r["kind"] == "sample" and r["step"] in steps]
    dropped = sum(r["kind"] == "dropped" and r["step"] in steps for r in rows)
    errors = [r for r in rows if r["kind"] == "error"]

    # What the window says about each width and option once it has settled.
    # A report read at that width that says something else is an old one.
    settled = collections.defaultdict(set)
    last = {}
    for r in samples:
        if r["source"] == "settled":
            settled[r["width"], r["min_width"]].add((r.get("rows_min"), r.get("rows_full")))
            last[r["step"]] = r
    unclear = [k for k, seen in settled.items() if len(seen) != 1 or (None, None) in seen]

    counts = collections.defaultdict(collections.Counter)
    old = []
    gap = collections.Counter()
    rows_set = set()
    for r in rows:
        if r["kind"] == "set-rows":
            rows_set.add(r["step"])
        if r["kind"] != "sample" or r["step"] not in steps:
            continue
        key = r["width"], r["min_width"]
        if key not in settled or key in unclear:
            kind = "unjudged"
        elif r["is_nil"]:
            kind = "nil"
        elif (r.get("rows_min"), r.get("rows_full")) in settled[key]:
            kind = "current"
        else:
            kind = "old"
            old.append(r)
        # A new row count makes the report nil too, so once the handler has set
        # the rows, a nil says nothing about the size change before it.
        if kind == "old" or kind == "nil" and r["step"] not in rows_set:
            gap[r["step"]] += 1
        counts["total"][kind] += 1
        counts[r["label"]][kind] += 1

    options = sum(label.startswith("min") for label in steps.values())
    print("%s: %d size changes, %d option changes" % (path, len(steps) - options, options))
    print("  %d reports looked at (%d more dropped: the size changed while reading)" % (len(samples), dropped))
    for label, c in counts.items():
        print("  %-7s current %4d  nil %4d  old %4d  unjudged %4d"
              % (label, c["current"], c["nil"], c["old"], c["unjudged"]))
    for r in old[:3]:
        print("    old: step %d (%s), read by %s at width %d: rows_min %s, settled %s" % (
            r["step"], r["label"], r["source"], r["width"], r.get("rows_min"),
            sorted(s[0] for s in settled[r["width"], r["min_width"]])))

    # The settled readings and the polls learn of a report by asking. A config
    # only learns of it from an event.
    untold = []
    for s, want in last.items():
        read = [r for r in samples if r["step"] == s and r["source"] == "update-status" and not r["is_nil"]]
        if not read or any(read[-1].get(k) != want.get(k) for k in ("width", "min_width", "rows_min")):
            untold.append(s)
    events = collections.Counter(r["step"] for r in rows if r["kind"] == "event")
    per_step = [events[s] for s in steps]
    after = sum(events[s] for s in idle)
    print("  status events per change %d to %d, %d in total; in the 6 s after the last change %d"
          % (min(per_step), max(per_step), sum(per_step), after))
    print("  changes whose last status event did not read the new report: %d" % len(untold))
    sets = [r for r in rows if r["kind"] == "set-rows" and r["step"] in steps]
    if sets:
        wrong = sum(r["rows"] not in {seen[0] for seen in settled[r["width"], r["min_width"]]} for r in sets)
        print("  rows set by the handler %d times, %d of them not the settled count" % (len(sets), wrong))
    for r in errors[:3]:
        print("  error in %s: %s" % (r["source"], r["error"]))

    print("  %d reads fell between a change and its paint, in %d of the %d changes" % (sum(gap.values()), len(gap), len(steps)))
    if old or untold or after or errors:
        print("  FAIL")
        return 1
    if unclear or not gap:
        print("  CANNOT TELL: %s" % ("settled readings disagree" if unclear else "no read fell in the gap"))
        return 3
    print("  pass")
    return 0


results = [judge(path) for path in sys.argv[1:]]
sys.exit(1 if 1 in results else max(results, default=3))
