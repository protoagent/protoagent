#!/usr/bin/env python3
"""Stop hook for loop roles: a pass ends only after its final message has a `Reflection:` line."""
import json
import sys

hook = json.load(sys.stdin)
# the second stop after a block: let it end, or the session never stops
if hook.get("stop_hook_active"):
    sys.exit(0)

last = ""
try:
    with open(hook["transcript_path"], encoding="utf-8") as f:
        for line in f:
            try:
                e = json.loads(line)
            except ValueError:
                continue
            if e.get("type") != "assistant":
                continue
            content = e.get("message", {}).get("content", [])
            text = "".join(c.get("text", "") for c in content if isinstance(c, dict) and c.get("type") == "text")
            if text:
                last = text
except (KeyError, OSError):
    sys.exit(0)  # no transcript: never block on our own failure

if "Reflection:" not in last:
    print(json.dumps({
        "decision": "block",
        "reason": "Run the Reflection section of your skill, then end the final message with "
                  "`Reflection: <lesson, or \"no new lesson\" and why>`.",
    }, ensure_ascii=False))
