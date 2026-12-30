<p align="left">
  <img src="packaging/brand/github/readme-icon-128.png" width="64" height="64" alt="protoagent icon">
</p>

# protoagent

**Run parallel CLI coding agents locally or on remote Linux nodes — from one native Rust app.**

Manage **Claude Code** (`claude`), **Codex**, **opencode**, and **Antigravity CLI** (`agy`) in
isolated git worktrees with a GPU-accelerated terminal, a daemon that keeps sessions alive when you
close the window, built-in PR & diff review, and repeatable step pipelines.

Written in Rust (no Electron). Website & downloads: [protoagent.app](https://protoagent.app).
GPL-3.0-only license, see [`LICENSE`](LICENSE) (bundled JetBrains Mono and Geist fonts are under SIL OFL 1.1).

## Why protoagent

- **Sessions outlive the window:** A lightweight daemon (`protoagentd`) owns the agents' PTY and
  headless sessions; the desktop app (`protoagent-ui`) and CLI (`protoagent`) are views over a Unix
  socket. Close the window, reopen it, or attach from a terminal with full output history.
- **macOS & Linux desktop → remote Linux nodes over SSH:** Drive a fleet of agents running on remote
  Linux servers from your laptop, or move live sessions between nodes.
- **Multi-agent & structured visibility:** One interface for `claude`, `codex`, `opencode`, `agy`, and
  `shell` with real-time *busy / idle / waiting* state tracking. Alongside the GPU terminal, the
  headless feed shows structured messages, inline tool diffs, permission cards, `Fork` / `Undo`
  actions, per-turn cost, subagent status cards, and a scroll minimap.
- **Worktrees, Files editor & PR review built in:** Spawn agents in isolated `pa/<name>` git
  worktrees, browse and edit files with GFM Markdown preview (`Preview` / `Split` / `Source`),
  review diffs, CI checks, and submit reviews (`Approve`, `Request changes`, `Comment`, `Merge`) in
  the built-in PR viewer with 1-click `Send log` for failed CI checks, and surface GitHub PR and
  Linear issue status next to each session.
- **Project Config studio & roles:** Manage project `Instructions`, `Skills & Commands` (with
  `Run`), `Hooks`, `Settings & MCP`, and `Integrations` inside the app, and launch sessions from
  reusable project roles (`new --role`).
- **Step pipelines:** Orchestrate repeatable `agent → check → human decision` workflows — headless
  by default — with parallel fan-out/fan-in, structured review verdicts and consensus clustering,
  `max_minutes` / `max_usd` budgets, `Not verified` guards, and remote fleet execution via
  `Step.node`.
- **Native Rust, GPU terminal:** Built with `iced` and a `wgpu` GPU terminal renderer — fast
  startup, low memory footprint, no browser runtime.

## How it compares

| | protoagent | `tmux` / `zellij` + raw CLIs | Electron / web wrappers |
|---|---|---|---|
| **Sessions survive UI close** | Yes (`protoagentd` daemon) | Yes | Usually no |
| **Multi-agent (`claude`, `codex`, `opencode`, `agy`)** | Yes | Manual | Often single-vendor |
| **Native UI + GPU terminal (no Electron)** | Yes (Rust / `iced` + `wgpu`) | Terminal only | No |
| **Remote Linux nodes over SSH** | Built-in fleet & session move | Manual SSH per pane | Rare |
| **Worktrees, PR viewer & pipelines** | Built-in | Manual scripts | Varies |

## Platforms

- **Linux** (desktop + headless remote node)
- **macOS** (desktop + CLI; commonly used to drive both local sessions and remote Linux nodes over SSH)

## Install

Requirements: git and at least one agent CLI on `PATH`, installed and logged in.

### Homebrew (macOS & Linux)

```sh
# macOS (installs protoagent.app + CLI on PATH)
brew install --cask --no-quarantine protoagent/tap/protoagent

# Linux
brew install protoagent/tap/protoagent
```

### Prebuilt binaries (Linux & macOS)

```sh
curl -fsSL https://protoagent.app/install.sh | sh
# Remote SSH node (headless: protoagent + protoagentd only):
curl -fsSL https://protoagent.app/install.sh | sh -s -- --node
```

### Build from source

Requires Rust 1.89 or newer ([rustup](https://rustup.rs)).

#### Linux

```sh
# Debian/Ubuntu build dependencies
sudo apt install -y build-essential pkg-config git curl libxkbcommon-dev libwayland-dev
# Fedora: sudo dnf install gcc pkg-config git curl libxkbcommon-devel wayland-devel
# Arch:   sudo pacman -S base-devel git curl libxkbcommon wayland

git clone https://github.com/protoagent/protoagent.git
cd protoagent
./scripts/install.sh
```

`scripts/install.sh` builds a release and installs `protoagent`, `protoagentd` and `protoagent-ui`
into `$PREFIX/bin` (default `PREFIX=~/.local`, so `~/.local/bin`), plus a `.desktop` entry and icon under
`~/.local/share` (`XDG_DATA_HOME`). Make sure `~/.local/bin` is on `PATH`. To update: `git pull`
and run the script again.

#### macOS

Install the Xcode Command Line Tools (`xcode-select --install`) and Rust, clone the repo, then:

```sh
./scripts/install-macos.sh
```

This builds `~/Applications/protoagent.app` (override with `APPS_DIR`) and installs the CLI into
`$PREFIX/bin` (default `PREFIX=~/.local`).

### Optional

- **GitHub PR/issue status** needs a token: the first of `GITHUB_TOKEN`, `GH_TOKEN`,
  `gh auth token`, or a git credential helper for `github.com`.
- **Linear issue cards** need `LINEAR_API_KEY` in `<project>/.env.proto` (automatically polls
  `https://linear.app/<workspace>/issue/<ID>` URLs mentioned in sessions).
- **Remote nodes** need `ssh` key access and protoagent installed on the node.

## Quickstart

The daemon starts on its own the first time a client connects; `protoagent daemon` starts it
explicitly, `protoagent daemon --restart` restarts it (sessions resume).

Window: run `protoagent-ui`, or open "protoagent" from the application menu (Launchpad on macOS).

CLI, from a project folder:

```sh
protoagent init                  # make the current folder a project
protoagent new -a claude -n demo # create an assignment, start the agent, attach
                                 # Ctrl-] detaches; the session keeps running
protoagent ls                    # list assignments
protoagent attach demo           # attach to the live session again
protoagent open demo             # or: start it if it is stopped, then attach
protoagent run <pipeline> "task" # start a pipeline run (headless by default)
protoagent update --check        # check for a newer release
```

`-a` takes a profile: `claude` (default), `agy`, `codex`, `opencode`, `shell`. `new --worktree`
runs the agent in a new git worktree on branch `pa/<name>`, and `new --role <id|name>` starts from
a project role. See `protoagent --help` for the rest (`rm`, `log`, `prompt`, `pipelines`, `runs`,
`triggers`, `node`, `move`, `halt`, …).

## Documentation

- [`docs/INDEX.md`](docs/INDEX.md): map of crates, modules and docs; start here.
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md): development rules.
- [`docs/PLAN.md`](docs/PLAN.md): vision, specification, data formats, milestones.
- [`docs/components/`](docs/components/): CLI, daemon, protocol, UI, terminal, fleet, pipelines, macOS.

## Development

```sh
cargo test --workspace   # fast run (heavy invariants are #[ignore])
./scripts/ci.sh          # fmt, build, clippy, tests, heavy invariants
```
