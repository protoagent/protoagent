#!/usr/bin/env bash
# Lightweight architectural invariant checks for protoagent.
# Runs without compiling Rust (~0.2s via `cargo metadata`).
# Note: `unsafe` documentation (`undocumented_unsafe_blocks`, `missing_safety_doc`),
# `await_holding_lock` / `await_holding_invalid_type`, `dbg_macro` / `todo` / `print_stdout`,
# UI daemon-connection boundaries (`crates/ui/clippy.toml` `disallowed-methods`), and the
# daemon `Command::{new,output,status}` ban (`crates/daemon/clippy.toml` `disallowed-methods`
# and `await-holding-invalid-types`) are enforced directly by Clippy at compile/type level.
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
    export PATH="$HOME/.cargo/bin:$PATH"
fi

python3 - <<'PY'
from collections import defaultdict, deque
import glob
import json
import os
import re
import subprocess
import sys

errors = []


def add_error(rule, summary, location, why, fix, ref):
    errors.append(
        f"[{rule}] {summary}: {location}\n"
        f"  Why:  {why}\n"
        f"  Fix:  {fix}\n"
        f"  Ref:  {ref}"
    )


def strip_rust_comments_and_strings(src):
    """Replace Rust comments and string/char literal bodies with spaces, preserving newlines."""
    out = []
    n = len(src)
    i = 0
    while i < n:
        ch = src[i]
        nxt = src[i + 1] if i + 1 < n else ""

        # Line comment: // ... \n
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and src[i] != "\n":
                i += 1
            continue

        # Block comment (nested): /* ... */
        if ch == "/" and nxt == "*":
            depth = 1
            i += 2
            out.append("  ")
            while i < n and depth > 0:
                if src[i] == "/" and i + 1 < n and src[i + 1] == "*":
                    depth += 1
                    out.append("  ")
                    i += 2
                elif src[i] == "*" and i + 1 < n and src[i + 1] == "/":
                    depth -= 1
                    out.append("  ")
                    i += 2
                else:
                    out.append("\n" if src[i] == "\n" else " ")
                    i += 1
            continue

        # Raw string literal: r#"..."#, br#"..."#, cr#"..."#
        prev_is_ident = i > 0 and (src[i - 1].isalnum() or src[i - 1] == "_")
        raw_prefix_len = 0
        if not prev_is_ident:
            if ch == "r" and nxt in ('"', "#"):
                raw_prefix_len = 1
            elif ch in ("b", "c") and nxt == "r" and i + 2 < n and src[i + 2] in ('"', "#"):
                raw_prefix_len = 2
        if raw_prefix_len:
            j = i + raw_prefix_len
            hashes = 0
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                j += 1
                out.append(" " * (j - i))
                closing = '"' + "#" * hashes
                end = src.find(closing, j)
                if end == -1:
                    end = n
                    tail = 0
                else:
                    tail = len(closing)
                for k in range(j, end):
                    out.append("\n" if src[k] == "\n" else " ")
                out.append(" " * tail)
                i = end + tail
                continue

        # Normal string literal: "...", b"...", c"..."
        if ch == '"' or (not prev_is_ident and ch in ("b", "c") and nxt == '"'):
            start = i
            i += 1 if ch == '"' else 2
            out.append(" " * (i - start))
            while i < n:
                c = src[i]
                if c == "\\" and i + 1 < n:
                    out.append(" ")
                    out.append("\n" if src[i + 1] == "\n" else " ")
                    i += 2
                    continue
                if c == '"':
                    out.append(" ")
                    i += 1
                    break
                out.append("\n" if c == "\n" else " ")
                i += 1
            continue

        # Char / byte literal (skip lifetimes like 'a)
        if ch == "'" or (not prev_is_ident and ch == "b" and nxt == "'"):
            start = i
            tick = i if ch == "'" else i + 1
            if tick + 1 < n and src[tick + 1] == "\\":
                end = src.find("'", tick + 2)
                if end != -1 and end - tick <= 12 and "\n" not in src[tick:end]:
                    out.append(" " * (end + 1 - start))
                    i = end + 1
                    continue
            elif tick + 2 < n and src[tick + 2] == "'" and src[tick + 1] != "\n":
                out.append(" " * (tick + 3 - start))
                i = tick + 3
                continue

        out.append(ch)
        i += 1

    return "".join(out)


def skip_bracketed(text, pos, open_ch, close_ch):
    """Given text[pos] == open_ch, return index right after matching close_ch."""
    depth = 0
    n = len(text)
    while pos < n:
        if text[pos] == open_ch:
            depth += 1
        elif text[pos] == close_ch:
            depth -= 1
            if depth == 0:
                return pos + 1
        pos += 1
    return n


CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")


def strip_cfg_test_items(code):
    """Blank out only the item/block immediately annotated by #[cfg(test)], keeping newlines."""
    chars = list(code)
    n = len(code)
    pos = 0
    while True:
        m = CFG_TEST_RE.search(code, pos)
        if not m:
            break
        start = m.start()
        cur = m.end()

        # Skip any stacked attributes following #[cfg(test)]
        while cur < n:
            while cur < n and code[cur].isspace():
                cur += 1
            if cur < n and code[cur] == "#":
                j = cur + 1
                while j < n and code[j].isspace():
                    j += 1
                if j < n and code[j] == "[":
                    cur = skip_bracketed(code, j, "[", "]")
                    continue
            break

        # Skip the annotated item: either up to matching `}` or terminating `;`
        brace_depth = 0
        paren_depth = 0
        saw_brace = False
        while cur < n:
            c = code[cur]
            if c == "(":
                paren_depth += 1
            elif c == ")" and paren_depth > 0:
                paren_depth -= 1
            elif c == "{":
                brace_depth += 1
                saw_brace = True
            elif c == "}" and brace_depth > 0:
                brace_depth -= 1
                if saw_brace and brace_depth == 0:
                    cur += 1
                    break
            elif c == ";" and brace_depth == 0 and paren_depth == 0:
                cur += 1
                break
            cur += 1

        for k in range(start, cur):
            if chars[k] != "\n":
                chars[k] = " "
        pos = cur

    return "".join(chars)


# Load Cargo metadata once for ARCH-01, ARCH-02, and Cargo target_os check in ARCH-03
try:
    meta_res = subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version=1"],
        capture_output=True,
        text=True,
        check=False,
    )
except FileNotFoundError:
    meta_res = None

if meta_res is None or meta_res.returncode != 0:
    detail = "cargo not found" if meta_res is None else meta_res.stderr.strip()
    add_error(
        "ARCH-01",
        f"Failed to run `cargo metadata --locked --format-version=1`: {detail}",
        "Cargo.toml",
        "ARCH-01, ARCH-02, and ARCH-03 rely on the resolved Cargo dependency graph.",
        "Ensure cargo is installed and Cargo.lock is up to date.",
        "docs/ARCHITECTURE.md",
    )
    meta = None
else:
    meta = json.loads(meta_res.stdout)

if meta is not None:
    packages = {p["id"]: p for p in meta["packages"]}
    ws_ids = set(meta["workspace_members"])
    ws_pkgs = [packages[pid] for pid in ws_ids if pid in packages]
    ws_names = {p["name"] for p in ws_pkgs}

    # ARCH-01: Crate dependency direction (from resolved Cargo metadata)
    ALLOWED_WORKSPACE_DEPS = {
        "protoagent-sys": set(),
        "protoagent-protocol": {"protoagent-sys"},
        "protoagent-core": {"protoagent-sys", "protoagent-protocol"},
        "protoagent-daemon": {"protoagent-sys", "protoagent-protocol", "protoagent-core"},
        "protoagent-cli": {"protoagent-sys", "protoagent-protocol", "protoagent-core"},
        "protoagent-ui": {"protoagent-sys", "protoagent-protocol", "protoagent-core"},
    }
    for pkg in sorted(ws_pkgs, key=lambda p: p["name"]):
        name = pkg["name"]
        manifest_rel = os.path.relpath(pkg["manifest_path"]).replace(os.sep, "/")
        if name not in ALLOWED_WORKSPACE_DEPS:
            add_error(
                "ARCH-01",
                f"Unknown workspace crate '{name}' not in dependency allowlist",
                manifest_rel,
                "ARCHITECTURE.md §1 / docs/INDEX.md define explicit workspace crate layers.",
                "Add the crate and its allowed dependencies to ALLOWED_WORKSPACE_DEPS in scripts/arch-check.sh and update docs/INDEX.md.",
                "docs/INDEX.md",
            )
            continue
        allowed = ALLOWED_WORKSPACE_DEPS[name]
        seen = set()
        for dep in pkg["dependencies"]:
            dep_name = dep["name"]
            if (dep_name in ws_names or dep_name.startswith("protoagent-")) and dep_name not in allowed:
                kind = dep.get("kind") or "normal"
                key = (dep_name, kind)
                if key in seen:
                    continue
                seen.add(key)
                add_error(
                    "ARCH-01",
                    f"Disallowed workspace dependency '{dep_name}' ({kind}) in '{name}'",
                    manifest_rel,
                    "ARCHITECTURE.md §1 — dependency direction is sys <- protocol <- core <- {daemon, cli, ui}; clients do not depend on daemon.",
                    f"Remove '{dep_name}' from {manifest_rel} or move shared code to a lower-layer crate.",
                    "docs/ARCHITECTURE.md",
                )

    # ARCH-02: Zero tokio in sys/protocol/core/cli; protoagent-daemon allows tokio only
    # without process/signal/fs/full (per-package feature resolution); protoagent-ui unrestricted.
    DAEMON_FORBIDDEN_TOKIO_FEATURES = {"process", "signal", "fs", "full"}
    resolve_nodes = meta.get("resolve", {}).get("nodes", [])
    nodes_by_id = {node["id"]: node for node in resolve_nodes}
    adj = {node["id"]: node.get("dependencies", []) for node in resolve_nodes}
    id_to_name = {pid: p["name"] for pid, p in packages.items()}

    def find_tokio_chain(start_id, start_name):
        q = deque([(start_id, [start_name])])
        visited = {start_id}
        while q:
            cur, chain = q.popleft()
            for dep_id in adj.get(cur, []):
                dep_name = id_to_name.get(dep_id, dep_id)
                if dep_name == "tokio":
                    return chain + [dep_name]
                if dep_id not in visited:
                    visited.add(dep_id)
                    q.append((dep_id, chain + [dep_name]))
        return None

    def resolve_pkg_features(root_id):
        """Compute resolved features reachable strictly from root_id (no workspace unification)."""
        active_pkgs = {root_id}
        active_feats = defaultdict(set)
        active_opt_deps = defaultdict(set)
        weak_dep_feats = defaultdict(set)

        root_node_feats = set(nodes_by_id.get(root_id, {}).get("features", []))
        root_declared_feats = set(packages[root_id].get("features", {}).keys())
        active_feats[root_id].update(root_node_feats | root_declared_feats)

        changed = True
        while changed:
            changed = False
            for pid in list(active_pkgs):
                pkg = packages[pid]
                node = nodes_by_id.get(pid, {})
                by_rust_name = defaultdict(set)
                by_pkg_name = defaultdict(set)
                for d in node.get("deps", []):
                    dpid = d["pkg"]
                    dpkg_name = packages[dpid]["name"]
                    for dk in d.get("dep_kinds") or [{"kind": None}]:
                        kind = dk.get("kind")
                        if pid != root_id and kind == "dev":
                            continue
                        by_rust_name[(d["name"], kind)].add(dpid)
                        by_pkg_name[(dpkg_name, kind)].add(dpid)

                pkg_feats = pkg.get("features", {})
                for feat in list(active_feats[pid]):
                    for spec in pkg_feats.get(feat, []):
                        if spec.startswith("dep:"):
                            dk = spec[4:]
                            if dk not in active_opt_deps[pid]:
                                active_opt_deps[pid].add(dk)
                                changed = True
                        elif "/" in spec:
                            lhs, rhs = spec.split("/", 1)
                            weak = lhs.endswith("?")
                            dk = lhs[:-1] if weak else lhs
                            if not weak:
                                if dk not in active_opt_deps[pid]:
                                    active_opt_deps[pid].add(dk)
                                    changed = True
                                if dk in pkg_feats and dk not in active_feats[pid]:
                                    active_feats[pid].add(dk)
                                    changed = True
                            if rhs not in weak_dep_feats[(pid, dk)]:
                                weak_dep_feats[(pid, dk)].add(rhs)
                                changed = True
                        else:
                            if spec in pkg_feats and spec not in active_feats[pid]:
                                active_feats[pid].add(spec)
                                changed = True
                            if spec not in active_opt_deps[pid]:
                                active_opt_deps[pid].add(spec)
                                changed = True

                for dep in pkg.get("dependencies", []):
                    kind = dep.get("kind")
                    if pid != root_id and kind == "dev":
                        continue
                    dep_key = dep.get("rename") or dep["name"]
                    if (
                        dep.get("optional", False)
                        and dep_key not in active_opt_deps[pid]
                        and dep_key not in active_feats[pid]
                    ):
                        continue
                    if dep.get("rename"):
                        dpids = by_rust_name.get((dep_key.replace("-", "_"), kind), set())
                    else:
                        dpids = by_rust_name.get(
                            (dep_key.replace("-", "_"), kind), set()
                        ) or by_pkg_name.get((dep["name"], kind), set())
                    for dpid in dpids:
                        if dpid not in active_pkgs:
                            active_pkgs.add(dpid)
                            changed = True
                        dpkg = packages[dpid]
                        if dep.get("uses_default_features", True) and "default" in dpkg.get(
                            "features", {}
                        ):
                            if "default" not in active_feats[dpid]:
                                active_feats[dpid].add("default")
                                changed = True
                        for f in dep.get("features", []):
                            if f not in active_feats[dpid]:
                                active_feats[dpid].add(f)
                                changed = True
                        for f in weak_dep_feats.get((pid, dep_key), set()):
                            if f not in active_feats[dpid]:
                                active_feats[dpid].add(f)
                                changed = True

        return active_pkgs, active_feats

    for pkg in sorted(ws_pkgs, key=lambda p: p["name"]):
        name = pkg["name"]
        if name == "protoagent-ui":
            continue
        manifest_rel = os.path.relpath(pkg["manifest_path"]).replace(os.sep, "/")
        if name == "protoagent-daemon":
            bad_direct = set()
            tokio_dep_keys = set()
            for dep in pkg.get("dependencies", []):
                if dep["name"] == "tokio":
                    tokio_dep_keys.add(dep.get("rename") or dep["name"])
                    bad_direct.update(
                        set(dep.get("features", [])) & DAEMON_FORBIDDEN_TOKIO_FEATURES
                    )
            for specs in pkg.get("features", {}).values():
                for spec in specs:
                    if "/" in spec:
                        lhs, rhs = spec.split("/", 1)
                        lhs = lhs.rstrip("?")
                        if lhs in tokio_dep_keys and rhs in DAEMON_FORBIDDEN_TOKIO_FEATURES:
                            bad_direct.add(rhs)
            active_pkgs, active_feats = resolve_pkg_features(pkg["id"])
            bad_resolved = set()
            for tid in active_pkgs:
                if packages[tid]["name"] == "tokio":
                    bad_resolved.update(active_feats[tid] & DAEMON_FORBIDDEN_TOKIO_FEATURES)
            bad = sorted(bad_direct | bad_resolved)
            if bad:
                chain = find_tokio_chain(pkg["id"], name) or [name, "tokio"]
                add_error(
                    "ARCH-02",
                    f"Forbidden tokio feature(s) in '{name}': {', '.join(bad)} ({' -> '.join(chain)})",
                    manifest_rel,
                    "ARCHITECTURE.md §1.5 — protoagent-daemon may use tokio only at the network edge without process/signal/fs/full (process/signal conflict with the waitpid(-1) subreaper and signal-hook thread; fs stays off Tokio workers).",
                    f"Remove forbidden tokio features ({', '.join(bad)}) from {manifest_rel} or its dependencies; use only network-edge features (e.g. rt-multi-thread, net, io-util, time, sync).",
                    "docs/ARCHITECTURE.md",
                )
            continue

        found_chain = find_tokio_chain(pkg["id"], name)
        if found_chain:
            add_error(
                "ARCH-02",
                f"tokio is reachable from '{name}': {' -> '.join(found_chain)}",
                manifest_rel,
                "ARCHITECTURE.md §1.4–1.5 — sys/protocol/core/cli are synchronous (zero tokio); tokio is allowed only in crates/ui and narrowly at the crates/daemon network edge.",
                f"Remove or feature-gate the dependency introducing tokio in {manifest_rel}.",
                "docs/ARCHITECTURE.md",
            )

    # ARCH-03 (Cargo targets): target_os restricted to sys (and ui for macOS rfd)
    for pkg in sorted(ws_pkgs, key=lambda p: p["name"]):
        name = pkg["name"]
        if name in {"protoagent-sys", "protoagent-ui"}:
            continue
        manifest_rel = os.path.relpath(pkg["manifest_path"]).replace(os.sep, "/")
        seen_targets = set()
        for dep in pkg["dependencies"]:
            target = dep.get("target") or ""
            if "target_os" in target:
                key = (dep["name"], target)
                if key in seen_targets:
                    continue
                seen_targets.add(key)
                add_error(
                    "ARCH-03",
                    f"target_os-gated dependency '{dep['name']}' ({target}) in '{name}'",
                    manifest_rel,
                    "ARCHITECTURE.md §1.3 — OS-specific dependencies belong in crates/sys (only ui allows macOS rfd).",
                    f"Move the OS-specific dependency to crates/sys/Cargo.toml.",
                    "docs/components/macos.md",
                )

# ARCH-03 (Rust sources): target_os restricted to crates/sys (+ per-file ratchet)
TARGET_OS_MAX_COUNT = {
    "crates/ui/src/main.rs": 5,
    "crates/ui/src/shell_env.rs": 2,
    "crates/ui/src/app/window.rs": 2,
    "crates/ui/src/app/keys/dispatch.rs": 1,
    "crates/ui/src/termw/metrics.rs": 1,
    "crates/ui/src/views/feed/composer.rs": 1,
}
TARGET_OS_RE = re.compile(r"\btarget_os\b")

rs_files = set()
for pat in ("crates/*/src/**/*.rs", "crates/*/build.rs", "crates/*/examples/**/*.rs"):
    for path in glob.glob(pat, recursive=True):
        norm = path.replace(os.sep, "/")
        parts = norm.split("/")
        if norm.startswith("crates/sys/"):
            continue
        if "tests" in parts:
            continue
        if norm.endswith("_tests.rs"):
            continue
        if norm.startswith("crates/ui/src/main_tests/"):
            continue
        rs_files.add(norm)

for path in sorted(rs_files):
    with open(path, encoding="utf-8") as f:
        src = f.read()
    stripped = strip_cfg_test_items(strip_rust_comments_and_strings(src))
    hits = []
    for lineno, line in enumerate(stripped.splitlines(), 1):
        for _ in TARGET_OS_RE.finditer(line):
            hits.append(lineno)
    if not hits:
        continue
    cap = TARGET_OS_MAX_COUNT.get(path, 0)
    if len(hits) > cap:
        lines_str = ", ".join(str(x) for x in hits)
        if cap == 0:
            add_error(
                "ARCH-03",
                f"target_os outside crates/sys ({len(hits)} hit(s) on line(s): {lines_str})",
                f"{path}:{hits[0]}",
                "ARCHITECTURE.md §1.3 — all OS-specific code lives in crates/sys.",
                "Move the OS call into crates/sys/src/{linux,macos}.rs and re-export from crates/sys/src/lib.rs.",
                "docs/components/macos.md",
            )
        else:
            add_error(
                "ARCH-03",
                f"New target_os usage in allowlisted file ({len(hits)} > cap {cap}; line(s): {lines_str})",
                f"{path}:{hits[0]}",
                "ARCHITECTURE.md §1.3 — documented UI exceptions in docs/components/macos.md are ratcheted and must not grow.",
                "Move the new OS-specific code into crates/sys instead of adding target_os here.",
                "docs/components/macos.md",
            )

# ARCH-04: All docs/**/*.md registered in docs/INDEX.md (exact relative path, no basename bypass)
BRACE_RE = re.compile(r"([A-Za-z0-9_./-]*)\{([^{}]+)\}([A-Za-z0-9_./-]*)")
MD_PATH_RE = re.compile(r"(?<![A-Za-z0-9_./-])([A-Za-z0-9_./-]+\.md)(?![A-Za-z0-9_./-])")


def indexed_doc_paths(text):
    expanded = BRACE_RE.sub(
        lambda m: " ".join(
            f"{m.group(1)}{item.strip()}{m.group(3)}" for item in m.group(2).split(",")
        ),
        text,
    )
    paths = set()
    for m in MD_PATH_RE.finditer(expanded):
        p = m.group(1)
        if p.startswith("./"):
            p = p[2:]
        paths.add(p)
    return paths


with open("docs/INDEX.md", encoding="utf-8") as f:
    indexed_paths = indexed_doc_paths(f.read())

for path in sorted(glob.glob("docs/**/*.md", recursive=True)):
    norm = path.replace(os.sep, "/")
    rel = norm[len("docs/"):]
    if rel == "INDEX.md":
        continue
    if rel not in indexed_paths:
        add_error(
            "ARCH-04",
            "Documentation file not listed by relative path in docs/INDEX.md",
            norm,
            "ARCHITECTURE.md §6.3 — every doc in docs/ must be indexed in docs/INDEX.md so agents can discover it.",
            f"Add '{rel}' to the Docs by Topic table in docs/INDEX.md.",
            "docs/INDEX.md",
        )

# ARCH-05: No temporary change packs tracked in git (safe.directory for read-only Docker mounts)
try:
    res = subprocess.run(
        ["git", "-c", "safe.directory=*", "ls-files", ".protoagent/changes", "docs/changes"],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode == 0:
        tracked = [line.strip() for line in res.stdout.splitlines() if line.strip()]
        for path in tracked:
            add_error(
                "ARCH-05",
                "Temporary change pack tracked in git",
                path,
                "Temporary /epic-spec change packs stay local in gitignored .protoagent/changes/ so docs/ remains the single source of truth.",
                f"Remove '{path}' from git (git rm -r --cached {path}) and fold permanent behavior into docs/components/*.md.",
                ".claude/skills/epic-spec/SKILL.md",
            )
except FileNotFoundError:
    pass

# ARCH-06: Per-file line-count ratchet for non-test Rust source files.
# New files are capped at <= 1000 lines; existing oversized files are frozen at their
# current ceilings and may only shrink (mirrors TARGET_OS_MAX_COUNT in ARCH-03).
MAX_RS_FILE_LINES = 1000
FILE_SIZE_MAX_LINES = {
    "crates/cli/src/main.rs": 2172,
    "crates/core/src/activity/agy.rs": 1073,
    "crates/core/src/activity/mod.rs": 1441,
    "crates/core/src/backend/hooks.rs": 3349,
    "crates/core/src/detect/agy.rs": 1987,
    "crates/core/src/driver/acp.rs": 4564,
    "crates/core/src/driver/codex_rpc.rs": 5745,
    "crates/core/src/driver/pi_rpc.rs": 4552,
    "crates/core/src/extract/transcript.rs": 1393,
    "crates/core/src/feed.rs": 2567,
    "crates/core/src/pipeline/next.rs": 1928,
    "crates/core/src/pipeline/spec.rs": 1334,
    "crates/core/src/policy.rs": 2121,
    "crates/core/src/profiles.rs": 1074,
    "crates/core/src/project.rs": 2182,
    "crates/core/src/project_config/scan.rs": 1717,
    "crates/daemon/src/channel.rs": 7351,
    "crates/daemon/src/driver_runtime.rs": 6257,
    "crates/daemon/src/fs.rs": 1983,
    "crates/daemon/src/fs_workers.rs": 1093,
    "crates/daemon/src/host_callbacks.rs": 2764,
    "crates/daemon/src/input.rs": 1123,
    "crates/daemon/src/manager/mod.rs": 2111,
    "crates/daemon/src/manager/reader.rs": 2016,
    "crates/daemon/src/manager/spawn.rs": 1552,
    "crates/daemon/src/moves.rs": 3111,
    "crates/daemon/src/pipelines/engine.rs": 2787,
    "crates/daemon/src/registry.rs": 2139,
    "crates/daemon/src/server.rs": 1257,
    "crates/daemon/src/server/event_loop.rs": 2101,
    "crates/protocol/src/client.rs": 2170,
    "crates/protocol/src/events.rs": 1505,
    "crates/protocol/src/types.rs": 1205,
    "crates/protocol/src/wire.rs": 1041,
    "crates/ui/examples/b4/screens.rs": 1723,
    "crates/ui/src/app/files/editor.rs": 1193,
    "crates/ui/src/app/panes.rs": 1223,
    "crates/ui/src/app/runs.rs": 2909,
    "crates/ui/src/app/term.rs": 1894,
    "crates/ui/src/components/diff.rs": 1251,
    "crates/ui/src/components/primitives.rs": 1285,
    "crates/ui/src/main.rs": 1421,
    "crates/ui/src/termw/shared.rs": 1189,
    "crates/ui/src/views/feed/composer.rs": 1482,
    "crates/ui/src/views/feed/mod.rs": 2469,
    "crates/ui/src/views/feed/selectable.rs": 1126,
    "crates/ui/src/views/rail.rs": 1321,
    "crates/ui/src/views/run.rs": 1762,
    "crates/ui/src/views/terminal.rs": 1415,
    "crates/ui/src/w.rs": 1263,
}


def is_test_rs_file(norm):
    parts = norm.split("/")
    return (
        "tests" in parts
        or "main_tests" in parts
        or parts[-1] == "tests.rs"
        or norm.endswith("_tests.rs")
    )


size_rs_files = set()
for pat in ("crates/*/src/**/*.rs", "crates/*/build.rs", "crates/*/examples/**/*.rs"):
    for path in glob.glob(pat, recursive=True):
        norm = path.replace(os.sep, "/")
        if is_test_rs_file(norm):
            continue
        size_rs_files.add(norm)

for path in sorted(size_rs_files):
    with open(path, encoding="utf-8", newline="\n") as f:
        line_count = sum(1 for _ in f)
    cap = FILE_SIZE_MAX_LINES.get(path, MAX_RS_FILE_LINES)
    if line_count > cap:
        if path in FILE_SIZE_MAX_LINES:
            add_error(
                "ARCH-06",
                f"Ratcheted oversized file grew past its ceiling ({line_count} > {cap})",
                path,
                "ARCHITECTURE.md §5.7 — existing files over 1000 lines are frozen at their ratcheted line count and may only shrink.",
                "Extract new or existing logic into a submodule (or move unit tests into a sibling tests.rs / *_tests.rs file) so this file stays at or below its ceiling.",
                "docs/ARCHITECTURE.md",
            )
        else:
            add_error(
                "ARCH-06",
                f"Rust source file exceeds {MAX_RS_FILE_LINES}-line limit ({line_count} > {MAX_RS_FILE_LINES})",
                path,
                "ARCHITECTURE.md §5.7 — non-test Rust source files are capped at 1000 lines to prevent god-file growth.",
                "Split cohesive logic into focused submodules (or move unit tests into a sibling tests.rs / *_tests.rs file).",
                "docs/ARCHITECTURE.md",
            )

if errors:
    print("\n\n".join(errors), file=sys.stderr)
    print(f"\narch-check: FAILED ({len(errors)} violation(s))", file=sys.stderr)
    sys.exit(1)

print("arch-check: OK (6 checks passed)")
PY
