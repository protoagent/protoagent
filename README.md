<p align="left">
  <img src="packaging/brand/github/readme-icon-128.png" width="64" height="64" alt="protoagent icon">
</p>

# protoagent

A native desktop app for managing sessions of CLI coding agents: **Claude Code** (`claude`),
**Antigravity CLI** (`agy`), **opencode** and **Codex**. A daemon (`protoagentd`) owns the agents'
PTY sessions; the window (`protoagent-ui`, iced with a GPU terminal) and the CLI (`protoagent`) are
views over a unix socket. Sessions outlive the window: close it, reopen it, and you reconnect to the
live session with its output history. On top of sessions: pipelines of steps
(agent → check → human decision) and remote nodes over SSH.

Written in Rust. Website & downloads: [protoagent.app](https://protoagent.app). GPL-3.0-only license, see [`LICENSE`](LICENSE) (bundled JetBrains Mono and Geist fonts are under SIL OFL 1.1).

## Platforms

- **Linux** (primary).
- **macOS**: supported in code and built in CI; manual acceptance on a Mac is not done yet.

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
```

`-a` takes a profile: `claude` (default), `agy`, `codex`, `opencode`, `shell`. `new --worktree`
runs the agent in a new git worktree on branch `pa/<name>`. See `protoagent --help` for the rest
(`log`, `rm`, `pipelines`, `run`, `node`, `move`, …).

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
