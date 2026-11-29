#!/usr/bin/env python3
"""Classify rejected-shape bridge responses with xgen's response contract (ADR-0098 analysis).

Usage: python3 bench/harbor/classify_responses.py [--since EPOCH] [--log-dir /tmp/hb/bridge] [--repair]

Mirrors decode_chat_response: strict JSON (no raw control characters, no duplicate keys),
the four-field envelope, and step/dependency shapes. --repair also reports what the
unambiguous string repair (raw control characters, invalid escapes) would recover.
The rules are approximate; xgen's Rust decoder is authoritative.
"""
import argparse, collections, glob, json, os, re
class Dup(Exception): pass
def hook(pairs):
    keys=[k for k,_ in pairs]
    if len(keys)!=len(set(keys)): raise Dup(keys)
    return dict(pairs)
PROP={"formatVersion","kind","steps","summary"}
STEP={"key","objective","dependsOn","capability","arguments"}
def classify(text):
    t=text.strip()
    if t.startswith("```"): return "markdown_fence"
    try: v=json.loads(text, object_pairs_hook=hook)
    except Dup: return "duplicate_key"
    except json.JSONDecodeError as e:
        m=e.msg
        if "control character" in m: return "control_char_in_string"
        if "Extra data" in m: return "trailing_data"
        if "Invalid \\escape" in m or "escape" in m: return "invalid_escape"
        if e.pos>=len(text.rstrip())-1 or "Expecting" in m and e.pos>len(text)-3: return "truncated_or_unclosed"
        return "json_syntax:"+m.split(":")[0]
    if not isinstance(v,dict): return "not_object"
    missing=PROP-set(v); extra=set(v)-PROP
    if missing: return "missing:"+",".join(sorted(missing))
    if extra: return "unknown_field:"+",".join(sorted(extra))
    if v["formatVersion"]!=1: return "format_version"
    k=v["kind"]
    if k not in ("plan","completion_candidate","response_candidate"): return "bad_kind:"+str(k)[:20]
    if k=="plan":
        if v["summary"]: return "plan_with_summary"
        if not isinstance(v["steps"],list): return "steps_not_list"
        for s in v["steps"]:
            if not isinstance(s,dict): return "step_not_object"
            if STEP-set(s): return "step_missing:"+",".join(sorted(STEP-set(s)))
            if set(s)-STEP: return "step_unknown_field:"+",".join(sorted(set(s)-STEP))
            c=s["capability"]
            if not isinstance(c,dict) or set(c)!={"capabilityId","contractVersion"}: return "step_capability_shape"
            for d in s["dependsOn"]:
                if not isinstance(d,dict) or set(d)!={"kind","stepId","key"}: return "dependency_shape"
                if d["kind"]=="existing_step" and not (d["stepId"] and not d["key"]): return "dependency_fields"
                if d["kind"]=="proposed_step" and not (d["key"] and not d["stepId"]): return "dependency_fields"
                if d["kind"] not in ("existing_step","proposed_step"): return "dependency_kind"
        return "ok_plan"
    if v["steps"] or not v["summary"]: return "candidate_with_steps_or_empty_summary"
    return "ok_"+k


VALID = set('"\\/bfnrtu')


def repair_strings(text):
    """Escape raw control characters and lone backslashes inside strings; None if unchanged."""
    out, in_string, i, changed = [], False, 0, False
    while i < len(text):
        ch = text[i]
        if in_string:
            if ch == "\\":
                nxt = text[i + 1] if i + 1 < len(text) else ""
                if nxt in VALID and not (nxt == "u" and not re.fullmatch(r"[0-9a-fA-F]{4}", text[i + 2:i + 6])):
                    out.append(ch + nxt)
                    i += 2
                    continue
                out.append("\\\\")
                changed = True
                i += 1
                continue
            if ch == '"':
                in_string = False
            elif ord(ch) < 0x20:
                out.append({"\n": "\\n", "\t": "\\t", "\r": "\\r"}.get(ch, "\\u%04x" % ord(ch)))
                changed = True
                i += 1
                continue
        elif ch == '"':
            in_string = True
        out.append(ch)
        i += 1
    return "".join(out) if changed else None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--since", type=float, default=0)
    parser.add_argument("--log-dir", default="/tmp/hb/bridge")
    parser.add_argument("--repair", action="store_true")
    args = parser.parse_args()
    counts, repaired = collections.Counter(), collections.Counter()
    for path in sorted(glob.glob(f"{args.log_dir}/*.json")):
        if int(os.path.basename(path).split("-")[0]) < args.since:
            continue
        record = json.load(open(path))
        messages = record["request"].get("messages") or []
        if record.get("error") or record.get("response") is None \
                or any(m.get("content") == "ping" for m in messages):
            continue
        kind = classify(record["response"])
        counts[kind] += 1
        if args.repair and not kind.startswith("ok"):
            fixed = repair_strings(record["response"])
            if fixed is not None:
                repaired[(kind, classify(fixed))] += 1
    total = sum(counts.values())
    bad = total - sum(n for k, n in counts.items() if k.startswith("ok"))
    print(f"{total} responses, {bad} rejected-shape")
    for kind, n in counts.most_common():
        print(f"{n:6} {kind}")
    for (before, after), n in sorted(repaired.items()):
        print(f"repair {n:4} {before} -> {after}")


if __name__ == "__main__":
    main()
