#!/usr/bin/env bash
# UI screenshot regression check: renders a fixed list of screens to PNG and, with --compare,
# reports which screens differ from a previous run and by how many pixels.
#
#   scripts/ui-shots.sh [--out DIR] [--compare PREV_DIR]
#
# Fixture: a temp PROTOAGENT_HOME (and HOME) with two projects and fake-agent sessions
# (`[detect] kind = "none"`, prints fixed text, no real Claude), on a fixed short path so
# rendered paths match between runs. Our own daemon is started and stopped on exit.
# Linux: the UI renders inside a private headless gnome-shell (needs gnome-shell and
# dbus-run-session); the real desktop is never touched. macOS: the current session's display.
# PPM -> PNG and the compare are python3 (stdlib only).
set -euo pipefail
cd "$(dirname "$0")/.."

out=ui-shots
prev=
while [ $# -gt 0 ]; do
    case $1 in
    --out) out=$2; shift 2 ;;
    --compare) prev=$2; shift 2 ;;
    *) echo "usage: $0 [--out DIR] [--compare PREV_DIR]" >&2; exit 2 ;;
    esac
done
mkdir -p "$out"
out=$(cd "$out" && pwd)

# short and fixed: unix socket path limit, and paths show up in the screenshots
root=${PA_SHOTS_ROOT:-/tmp/pa-shots-$(id -u)}
bin=$PWD/target/release

cargo build --release -q -p protoagent-ui -p protoagent-cli -p protoagent-daemon

daemon_pid=
shell_pid=
cleanup() {
    for p in $daemon_pid $(cat "$root/home/daemon.pid" 2>/dev/null | head -1) $shell_pid; do
        kill "$p" 2>/dev/null || true
    done
    sleep 1
    rm -rf "$root"
}
trap cleanup EXIT
rm -rf "$root"
mkdir -p "$root/home" "$root/run" "$root/p1" "$root/p2"
# the daemon keys projects by canonical path: on macOS /tmp is a link to /private/tmp, and a
# screen opened by the link's path (`run:`) is not the project the daemon loads
root=$(cd "$root" && pwd -P)
chmod 700 "$root/run"
export PROTOAGENT_HOME=$root/home HOME=$root
unset PROTOAGENT_SESSION PROTOAGENT_RESUME_ON_START
# a `gh` that fails at once: PR lists render "none" instead of racing a network call
mkdir -p "$root/bin"
printf '#!/bin/sh\nexit 1\n' >"$root/bin/gh"
chmod +x "$root/bin/gh"
export PATH=$root/bin:$PATH

"$bin/protoagentd" </dev/null >/dev/null 2>"$root/daemon.err" &
daemon_pid=$!
for _ in $(seq 100); do [ -S "$PROTOAGENT_HOME/daemon.sock" ] && break; sleep 0.1; done

sessions=()
for p in p1 p2; do
    (cd "$root/$p" && "$bin/protoagent" init -n "$p" -d "fixture project $p" >/dev/null)
    mkdir -p "$root/$p/.protoagent/agents.d"
    cat >"$root/$p/.protoagent/agents.d/fake.toml" <<'EOF'
name = "fake"
launch = "printf 'fake agent ready\\n$ build ok\\n'; exec sleep 100000"
resume = "printf 'fake agent ready\\n'; exec sleep 100000"

[detect]
kind = "none"
EOF
done
for job in alpha beta; do
    (cd "$root/p1" && "$bin/protoagent" new -a fake -n "$job" --no-attach >/dev/null)
done
(cd "$root/p2" && "$bin/protoagent" new -a fake -n gamma --no-attach >/dev/null)
# freeze ages and order: sessions made in the same second sort by random id, and "now"/"1m"
# would tick during the run; backdated by fixed offsets they read "3h" for the whole run
python3 - "$root"/p1/.protoagent/assignments/*.json "$root"/p2/.protoagent/assignments/*.json <<'EOF'
import json, sys, time
ago = {"alpha": 12600, "beta": 12000, "gamma": 11400}
def fix(o):
    if isinstance(o, list):
        for x in o: fix(x)
    elif isinstance(o, dict):
        if o.get("name") in ago:
            t = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - ago[o["name"]]))
            for k in ("created_at", "updated_at", "last_opened_at"):
                if k in o: o[k] = t
        for x in o.values(): fix(x)
for p in sys.argv[1:]:
    d = json.load(open(p)); fix(d); json.dump(d, open(p, "w"), indent=2)
EOF
# pipeline runs of p2, written as files: the daemon lists them, the engine never sees them
# (they are not in runs.json). Core's fixtures, moved to p2 and to "now" with their spacing kept.
mkdir -p "$root/p2/.protoagent/pipelines"
cp crates/core/tests/fixtures/pipeline/feature.toml "$root/p2/.protoagent/pipelines/"
python3 - "$root/p2" crates/core/tests/fixtures/pipeline <<'EOF'
import calendar, json, os, re, sys, time
wd, fx = sys.argv[1:]
ts = re.compile(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
fmt = "%Y-%m-%dT%H:%M:%SZ"
epoch = lambda s: calendar.timegm(time.strptime(s, fmt))
def shift(o, d):
    if isinstance(o, list): return [shift(x, d) for x in o]
    if isinstance(o, dict): return {k: shift(v, d) for k, v in o.items()}
    if isinstance(o, str) and ts.match(o): return time.strftime(fmt, time.gmtime(epoch(o) + d))
    return o
def stamps(o):
    if isinstance(o, list): return [t for x in o for t in stamps(x)]
    if isinstance(o, dict): return [t for x in o.values() for t in stamps(x)]
    return [o] if isinstance(o, str) and ts.match(o) else []
runs = {  # run id: fixture, task, seconds since its last event
    "20261105-100000-loop": ("run-step-failed.json", "Add a --json flag to runs", 120),
    "20261105-090000-gate": ("run-step-gate.json", "Add a --json flag to ls", 360),
    "20261105-080000-paused": ("run-paused.json", "Retry failed step sessions", 600),
    "20261105-070000-done": ("run-done.json", "Pipeline TOML parse errors", 7200),
}
for rid, (name, task, ago) in runs.items():
    r = json.load(open(os.path.join(fx, name)))
    # whole seconds: ages read the same for the whole run
    r = shift(r, int(time.time()) - ago - max(map(epoch, stamps(r))))
    r.update(id=rid, workdir=wd, worktree="", branch="pa/" + rid.split("-")[-1])
    d = os.path.join(wd, ".protoagent/runs", rid)
    os.makedirs(d)
    json.dump(r, open(os.path.join(d, "run.json"), "w"), indent=2)
    open(os.path.join(d, "task.md"), "w").write(task + "\n")
    open(os.path.join(d, "handoff-plan.md"), "w").write(
        "# Plan\n\n1. Parse `--json` in the CLI.\n2. Print the runs with serde_json.\n3. Test both outputs.\n")
# the roles the runs snapshot: the Pipelines tab reads feature.toml against roles.json
json.dump(r["roles"], open(os.path.join(wd, ".protoagent/roles.json"), "w"), indent=2)
EOF
id=$(cd "$root/p1" && "$bin/protoagent" ls --json |
    python3 -c 'import json,sys; print(next(s["id"] for s in json.load(sys.stdin) if s["name"]=="alpha"))')

screens=(
    "home|"
    "palette|palette"
    "settings|settings"
    "shortcuts|shortcuts"
    "about|about"
    "keys|keys"
    "launch|launch"
    "queue|queue"
    "resources|resources"
    "activity|activity"
    "project|project:$root/p1"
    "session|project:$root/p1#$id"
    "roles|roles:$root/p1"
    "history|history:$root/p1"
    "peek|peek:$id"
    "term|term:$root/p1#$id"
    "run-loop|run:$root/p2#20261105-100000-loop"
    "run-gate|run:$root/p2#20261105-090000-gate"
    "run-paused|run:$root/p2#20261105-080000-paused"
    "run-done|run:$root/p2#20261105-070000-done"
    "pipelines|pipelines:$root/p2#feature"
    "runs|project:$root/p2"
    "queue-gate|queue:$root/p2"
)

shoot() { # name do
    rm -f "$root/shot.ppm"
    PROTOAGENT_UI_SHOT=$root/shot.ppm PROTOAGENT_UI_SHOT_DO=$2 PROTOAGENT_UI_SHOT_DELAY=2500 \
        PROTOAGENT_UI_SHOT_WAIT=2500 timeout 60 "$bin/protoagent-ui" >/dev/null 2>&1 || true
    if [ -s "$root/shot.ppm" ]; then
        python3 - "$root/shot.ppm" "$out/$1.png" <<'EOF'
import struct, sys, zlib
data = open(sys.argv[1], "rb").read()
# the header is three lines: a whitespace split would eat pixels that look like whitespace
magic, size, mx, px = data.split(b"\n", 3)
assert magic == b"P6" and mx == b"255", "expected a binary 8-bit PPM"
w, h = map(int, size.split())
raw = b"".join(b"\0" + px[y * w * 3:(y + 1) * w * 3] for y in range(h))
chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
open(sys.argv[2], "wb").write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
                              + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))
EOF
        echo "shot $1"
    else
        echo "FAILED $1 (see $out/session.log)"
    fi
}

if [ "$(uname)" = Linux ]; then
    export XDG_RUNTIME_DIR=$root/run WAYLAND_DISPLAY=pa-shots
    unset DISPLAY
    # a private session bus and a headless compositor; nothing reaches the user's desktop
    exec 3>&1
    export -f shoot
    export root bin out
    dbus-run-session -- bash -c '
        exec >&3
        gnome-shell --headless --wayland --no-x11 --virtual-monitor 1440x900 \
            --wayland-display "$WAYLAND_DISPLAY" >"$root/shell.log" 2>&1 &
        shell=$!
        for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] && break; sleep 0.1; done
        for s in "$@"; do shoot "${s%%|*}" "${s#*|}"; done
        kill $shell; wait $shell 2>/dev/null || true
    ' _ "${screens[@]}" >"$out/session.log" 2>&1
else
    for s in "${screens[@]}"; do shoot "${s%%|*}" "${s#*|}"; done
fi

[ -z "$prev" ] && exit 0
python3 - "$prev" "$out" <<'EOF'
import os, sys, zlib
def load(path):  # only the filter-0 RGB PNGs written above
    d, pos, idat = open(path, "rb").read(), 8, b""
    while pos < len(d):
        n = int.from_bytes(d[pos:pos + 4], "big"); t = d[pos + 4:pos + 8]; body = d[pos + 8:pos + 8 + n]
        if t == b"IHDR": w, h = int.from_bytes(body[:4], "big"), int.from_bytes(body[4:8], "big")
        if t == b"IDAT": idat += body
        pos += 12 + n
    raw = zlib.decompress(idat)
    return w, h, [raw[y * (w * 3 + 1) + 1:(y + 1) * (w * 3 + 1)] for y in range(h)]
# volatile areas (x0, y0, x1, y1): the top bar's "daemon · N MB" and the status pill beside it,
# which shifts with that figure's width; the palette input's blinking caret
MASK = [(820, 0, 1180, 48), (440, 96, 450, 124)]
masked = lambda x, y: any(x0 <= x < x1 and y0 <= y < y1 for x0, y0, x1, y1 in MASK)
prev, cur = sys.argv[1:]
changed = 0
for name in sorted(set(os.listdir(prev)) | set(os.listdir(cur))):
    if not name.endswith(".png"): continue
    a, b = os.path.join(prev, name), os.path.join(cur, name)
    if not (os.path.exists(a) and os.path.exists(b)):
        print(f"{name}: only in {'current' if os.path.exists(b) else 'previous'} run"); changed += 1; continue
    (wa, ha, ra), (wb, hb, rb) = load(a), load(b)
    if (wa, ha) != (wb, hb):
        print(f"{name}: size {wa}x{ha} -> {wb}x{hb}"); changed += 1; continue
    diff = sum(1 for y in range(ha) if ra[y] != rb[y] for x in range(wa)
               if ra[y][x*3:x*3+3] != rb[y][x*3:x*3+3] and not masked(x, y))
    if diff:
        print(f"{name}: {diff} pixels differ"); changed += 1
print(f"{changed} screen(s) differ" if changed else "no differences")
sys.exit(1 if changed else 0)
EOF
