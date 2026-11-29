#!/usr/bin/env python3
"""Summarize a Harbor job run by the xgen adapter, one row per trial.

Usage: python3 bench/harbor/summarize.py <job-dir>... [--json]

Columns come from files the adapter copies into each trial's agent log dir:
reward (verifier), xgen exit codes per attempt, the terminal XGEN_ line, and journal
counts of model calls by settlement (accepted / rejected by reason / unknown).
"""

import collections
import json
import re
import sqlite3
import sys
from pathlib import Path


def journal(agent: Path):
    out = collections.Counter()
    for db in agent.glob("state/runs/*/run.sqlite3"):
        try:
            rows = sqlite3.connect(db).execute("select event_json from run_events").fetchall()
        except sqlite3.Error:
            continue
        for (raw,) in rows:
            body = json.loads(raw).get("body", {})
            kind = body.get("type")
            if kind == "model_call_reserved":
                out["calls"] += 1
            elif kind == "model_call_settled":
                settlement = body.get("settlement", {})
                disposition = settlement.get("disposition")
                if disposition == "rejected":
                    out[f"rejected.{settlement.get('reason')}"] += 1
                else:
                    out[disposition or "settled"] += 1
            elif kind in ("plan_accepted", "effect_succeeded", "effect_failed"):
                out[kind] += 1
            elif kind and ("unknown" in kind or "discard" in kind):
                out[kind] += 1
    return out


def terminal(agent: Path):
    lines = []
    for f in sorted(agent.glob("xgen.*.std*")):
        lines += [l for l in f.read_text(errors="replace").splitlines()
                  if l.startswith("XGEN_") and not l.startswith(("XGEN_CHANGE", "XGEN_STARTED"))]
    if not lines:
        return None
    return re.sub(r"run_id=\S+ ?", "", lines[-1])[:120]


def main():
    trials = []
    for job in (Path(a) for a in sys.argv[1:] if not a.startswith("--")):
        # A job dir holds trial dirs; a parent of several job dirs (rerun.sh) is also accepted.
        trials += [p.parent for p in job.glob("*/agent")] + [p.parent for p in job.glob("*/*/agent")]
    rows = []
    for trial in sorted(set(trials)):
        agent = trial / "agent"
        reward = trial / "verifier/reward.txt"
        exits = (agent / "xgen.exits").read_text().split() if (agent / "xgen.exits").exists() else []
        rows.append({
            "task": trial.name.rsplit("__", 1)[0],
            "reward": float(reward.read_text()) if reward.exists() else None,
            "exits": [e.split("=")[1] for e in exits if e.startswith("rc=")],
            "terminal": terminal(agent),
            "journal": dict(journal(agent)),
        })
    if "--json" in sys.argv:
        print(json.dumps(rows, indent=1))
        return
    done = [r for r in rows if r["reward"] is not None]
    passed = sum(1 for r in done if r["reward"] >= 1.0)
    for r in rows:
        print(f"{r['task'][:34]:34} {str(r['reward']):5} exits={','.join(r['exits']):12} "
              f"{r['terminal'] or '-'}")
    print(f"\n{passed}/{len(done)} passed ({len(rows)} trials)")
    terms = collections.Counter((r["terminal"] or "none").split(" ")[0] + " " +
                                " ".join(x for x in (r["terminal"] or "").split(" ")[1:2])
                                for r in done)
    print("terminal:", dict(terms.most_common()))
    total = collections.Counter()
    for r in done:
        total.update(r["journal"])
    print("journal:", dict(total.most_common()))


if __name__ == "__main__":
    main()
