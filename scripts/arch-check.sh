#!/usr/bin/env bash
# Lightweight architectural invariant checks for protoagent.
# Enforces rules from docs/ARCHITECTURE.md without compiling Rust.
set -euo pipefail
cd "$(dirname "$0")/.."

python3 - <<'PY'
import glob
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


def strip_rust_comment(line):
    return line.split("//", 1)[0]


def strip_toml_comment(line):
    return line.split("#", 1)[0]


def iter_rs_files(pattern, exclude_sys=False):
    for path in sorted(glob.glob(pattern, recursive=True)):
        norm = path.replace(os.sep, "/")
        parts = norm.split("/")
        if exclude_sys and norm.startswith("crates/sys/"):
            continue
        if "tests" in parts:
            continue
        if norm.endswith("_tests.rs"):
            continue
        if norm.startswith("crates/ui/src/main_tests/"):
            continue
        yield norm


def read_non_test_lines(path):
    with open(path, encoding="utf-8") as f:
        lines = f.readlines()
    out = []
    for line in lines:
        if re.match(r"^\s*#\[cfg\(test\)\]", line):
            break
        out.append(line)
    return out


# ARCH-01: Crate dependency direction
ALLOWED_WORKSPACE_DEPS = {
    "sys": set(),
    "protocol": {"protoagent-sys"},
    "core": {"protoagent-sys", "protoagent-protocol"},
    "daemon": {"protoagent-sys", "protoagent-protocol", "protoagent-core"},
    "cli": {"protoagent-sys", "protoagent-protocol", "protoagent-core"},
    "ui": {"protoagent-sys", "protoagent-protocol", "protoagent-core"},
}
DEP_SECTION_RE = re.compile(
    r"^\s*\[(?:(?:dev-|build-)?dependencies|target\.[^]]+\.(?:dev-|build-)?dependencies)\]\s*$"
)
ANY_SECTION_RE = re.compile(r"^\s*\[")
DEP_KEY_RE = re.compile(r"^\s*([A-Za-z0-9_-]+)\s*=")

for cargo_path in sorted(glob.glob("crates/*/Cargo.toml")):
    norm = cargo_path.replace(os.sep, "/")
    crate = norm.split("/")[1]
    if crate not in ALLOWED_WORKSPACE_DEPS:
        add_error(
            "ARCH-01",
            f"Unknown crate '{crate}' not in dependency allowlist",
            norm,
            "ARCHITECTURE.md §1 / docs/INDEX.md define explicit workspace crate layers.",
            "Add the crate and its allowed dependencies to ALLOWED_WORKSPACE_DEPS in scripts/arch-check.sh and update docs/INDEX.md.",
            "docs/INDEX.md",
        )
        continue
    allowed = ALLOWED_WORKSPACE_DEPS[crate]
    in_deps = False
    with open(norm, encoding="utf-8") as f:
        for lineno, raw in enumerate(f, 1):
            code = strip_toml_comment(raw)
            if ANY_SECTION_RE.match(code):
                in_deps = bool(DEP_SECTION_RE.match(code))
                continue
            if not in_deps:
                continue
            m = DEP_KEY_RE.match(code)
            if not m:
                continue
            dep = m.group(1)
            if dep.startswith("protoagent-") and dep not in allowed:
                add_error(
                    "ARCH-01",
                    f"Disallowed workspace dependency '{dep}' in crate '{crate}'",
                    f"{norm}:{lineno}",
                    "ARCHITECTURE.md §1 — dependency direction is sys <- protocol <- core <- {daemon, cli, ui}; clients do not depend on daemon.",
                    f"Remove '{dep}' from {norm} or move shared code to a lower layer crate.",
                    "docs/ARCHITECTURE.md",
                )

# ARCH-02: No tokio outside crates/ui
NO_TOKIO_CRATES = ["sys", "protocol", "core", "daemon", "cli"]
TOKIO_DEP_RE = re.compile(r"^\s*tokio\s*=")
for crate in NO_TOKIO_CRATES:
    cargo_path = f"crates/{crate}/Cargo.toml"
    if not os.path.exists(cargo_path):
        continue
    in_deps = False
    with open(cargo_path, encoding="utf-8") as f:
        for lineno, raw in enumerate(f, 1):
            code = strip_toml_comment(raw)
            if ANY_SECTION_RE.match(code):
                in_deps = bool(DEP_SECTION_RE.match(code))
                continue
            if in_deps and TOKIO_DEP_RE.match(code):
                add_error(
                    "ARCH-02",
                    f"tokio dependency in crates/{crate}",
                    f"{cargo_path}:{lineno}",
                    "ARCHITECTURE.md §1.4–1.5 — core is synchronous; daemon uses std::thread + mio; tokio stays strictly in crates/ui.",
                    f"Remove tokio from {cargo_path} and use std::thread / blocking IO / mio instead.",
                    "docs/ARCHITECTURE.md",
                )

# ARCH-03: target_os restricted to crates/sys (+ documented UI exceptions)
TARGET_OS_ALLOWLIST = {
    "crates/ui/src/main.rs",
    "crates/ui/src/shell_env.rs",
    "crates/ui/src/app/window.rs",
    "crates/ui/src/app/keys/dispatch.rs",
    "crates/ui/src/termw/metrics.rs",
    "crates/ui/src/views/feed/composer.rs",
}
for path in iter_rs_files("crates/*/src/**/*.rs", exclude_sys=True):
    if path in TARGET_OS_ALLOWLIST:
        continue
    for lineno, raw in enumerate(read_non_test_lines(path), 1):
        if "target_os" in strip_rust_comment(raw):
            add_error(
                "ARCH-03",
                "target_os outside crates/sys",
                f"{path}:{lineno}",
                "ARCHITECTURE.md §1.3 — all OS-specific code lives in crates/sys.",
                "Move the OS call into crates/sys/src/{linux,macos}.rs and re-export from crates/sys/src/lib.rs.",
                "docs/components/macos.md",
            )

for cargo_path in sorted(glob.glob("crates/*/Cargo.toml")):
    norm = cargo_path.replace(os.sep, "/")
    if norm in {"crates/sys/Cargo.toml", "crates/ui/Cargo.toml"}:
        continue
    with open(norm, encoding="utf-8") as f:
        for lineno, raw in enumerate(f, 1):
            if "target_os" in strip_toml_comment(raw):
                add_error(
                    "ARCH-03",
                    "target_os in non-sys/non-ui Cargo.toml",
                    f"{norm}:{lineno}",
                    "ARCHITECTURE.md §1.3 — OS-specific dependencies belong in crates/sys (only ui allows macOS rfd).",
                    f"Move the OS-specific dependency to crates/sys/Cargo.toml.",
                    "docs/components/macos.md",
                )

# ARCH-04: Every unsafe block/item has a SAFETY comment
UNSAFE_RE = re.compile(r"\bunsafe\b\s*(\{|fn\b|trait\b|impl\b)")
for path in iter_rs_files("crates/*/src/**/*.rs", exclude_sys=False):
    lines = read_non_test_lines(path)
    for i, raw in enumerate(lines):
        code = strip_rust_comment(raw)
        m = UNSAFE_RE.search(code)
        if not m:
            continue
        allow_heading = m.group(1) in {"trait", "fn"}
        found = "SAFETY:" in raw or (allow_heading and "# Safety" in raw)
        j = i - 1
        while j >= 0 and not found:
            s = lines[j].strip()
            if "SAFETY:" in s or (allow_heading and "# Safety" in s):
                found = True
                break
            if s.startswith("//") or s == "" or s.startswith("#["):
                j -= 1
            else:
                break
        if not found:
            add_error(
                "ARCH-04",
                "unsafe block/item without safety comment",
                f"{path}:{i + 1}",
                "ARCHITECTURE.md §5.2 — every unsafe block/item requires a `// SAFETY:` comment (or `# Safety` doc section for unsafe fn/trait).",
                "Add a concise `// SAFETY:` comment explaining why the invariants hold, or replace with safe std/nix API.",
                "docs/ARCHITECTURE.md",
            )

# ARCH-05: UI opens daemon connections only in crates/ui/src/daemon.rs
UI_CONN_RE = re.compile(r"\b(connect_fresh|Client::connect|UnixStream::connect)\b")
for path in iter_rs_files("crates/ui/src/**/*.rs", exclude_sys=False):
    if path == "crates/ui/src/daemon.rs":
        continue
    for lineno, raw in enumerate(read_non_test_lines(path), 1):
        m = UI_CONN_RE.search(strip_rust_comment(raw))
        if m:
            add_error(
                "ARCH-05",
                f"Direct daemon/socket connection '{m.group(1)}' outside crates/ui/src/daemon.rs",
                f"{path}:{lineno}",
                "ARCHITECTURE.md §1.6 — UI talks to the daemon only via crates/ui/src/daemon.rs (Daemon::for_node).",
                "Route the connection through Daemon::for_node in crates/ui/src/daemon.rs.",
                "docs/ARCHITECTURE.md",
            )

# ARCH-06: All docs/**/*.md registered in docs/INDEX.md
BRACE_RE = re.compile(r"([A-Za-z0-9_./-]*)\{([^{}]+)\}([A-Za-z0-9_./-]*)")


def expand_braces(text):
    extra = []
    for m in BRACE_RE.finditer(text):
        prefix, inner, suffix = m.group(1), m.group(2), m.group(3)
        for item in inner.split(","):
            extra.append(f"{prefix}{item.strip()}{suffix}")
    return text + "\n" + "\n".join(extra)


with open("docs/INDEX.md", encoding="utf-8") as f:
    index_text = expand_braces(f.read())

for path in sorted(glob.glob("docs/**/*.md", recursive=True)):
    norm = path.replace(os.sep, "/")
    rel = norm[len("docs/"):]
    if rel == "INDEX.md":
        continue
    base = os.path.basename(rel)
    if rel not in index_text and base not in index_text:
        add_error(
            "ARCH-06",
            f"Documentation file not listed in docs/INDEX.md",
            norm,
            "ARCHITECTURE.md §6.3 — every doc in docs/ must be indexed in docs/INDEX.md so agents can discover it.",
            f"Add '{rel}' to the Docs by Topic table in docs/INDEX.md.",
            "docs/INDEX.md",
        )

# ARCH-07: No temporary change packs tracked in git
try:
    res = subprocess.run(
        ["git", "ls-files", ".protoagent/changes", "docs/changes"],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode == 0:
        tracked = [line.strip() for line in res.stdout.splitlines() if line.strip()]
        for path in tracked:
            add_error(
                "ARCH-07",
                "Temporary change pack tracked in git",
                path,
                "Temporary /epic-spec change packs stay local in gitignored .protoagent/changes/ so docs/ remains the single source of truth.",
                f"Remove '{path}' from git (git rm -r --cached {path}) and fold permanent behavior into docs/components/*.md.",
                ".claude/skills/epic-spec/SKILL.md",
            )
except FileNotFoundError:
    pass

if errors:
    print("\n\n".join(errors), file=sys.stderr)
    print(f"\narch-check: FAILED ({len(errors)} violation(s))", file=sys.stderr)
    sys.exit(1)

print("arch-check: OK (7 checks passed)")
PY
