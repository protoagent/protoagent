# Component: `cli` — CLI client

Milestone: M1
Dependencies: clap (derive), crossterm (raw mode, key events), anyhow, serde_json, core, protocol

## Purpose

CLI client for scripts/CI and terminal attach. The binary is
`protoagent`; the daemon is a separate `protoagentd` binary next to it, and the UI is
`protoagent-ui`. Only the daemon mutates assignments (`assignment_*` requests);
all reads (`ls`, `id`, `attach`, `log`, `signal`) go through the daemon (`assignments`, `projects`)—the CLI
does not read assignment files directly. `--node <id>` routes any command that talks to the daemon to the node's daemon
over an SSH tunnel (fleet.md, "Transport"); `--workdir` is the project directory (on a node, a path on that node).

## Commands (`crates/cli/src/main.rs`)

```
protoagent init [-n name] [-d description]
protoagent new  [-a agent=claude] [-n name] [-d dir] [--no-attach] [--worktree] [--role <id|name>]   # requires init; default name <agent>-<4 chars>; --worktree — git worktree on branch pa/<name>; --role conflicts with --agent/--worktree
protoagent open <name|id> [--no-attach]          # ensure + attach
protoagent attach <name|id>                      # interactive raw attach
protoagent ls [-a|--all] [--json]                # --all — projects from global index
protoagent rm <name|id>
protoagent set-id <name|id> <session-id>
protoagent id   <name|id>
protoagent log <name|id>                         # output stream without raw mode, until session exit
protoagent prompt <name|id> <text>               # send structured prompt to a headless ACP/RPC session
protoagent signal <name|id> [sig=15]             # signal to the session process group
protoagent halt [on|off]                         # stop all sessions and disallow launching / clear; without arg — state
protoagent notify [--kind wait|stop|clear] [message]   # from agent hook: session is waiting for user / not (reads stdin JSON when piped)
protoagent hook [payload]                        # internal agent hook forwarder (Claude stdin JSON or Codex notify arg); always exits 0
protoagent hooks list [--json]                   # list supported PTY HookAdapters, exit policies, paths, and skipped agents (no daemon)
protoagent hooks config <agent> [--cmd <cmd>]    # print a fail-safe native hook config snippet for <agent> (no daemon)
protoagent pipelines                             # project pipelines with parse errors (JSON)
protoagent pipelines trust <name>                # validate, print summary, and confirm a pipeline locally (human-only)
protoagent triggers check                        # .protoagent/triggers.toml: spec, pipeline names, trust status
protoagent triggers trust                        # same checks, then confirms the file: the daemon starts runs from it
protoagent queue [--dir <rel>] add <slug> [--priority N] [--from W] [--label L]... [--paused]
protoagent queue [--dir <rel>] ls [--json]       # queued wave packs and statuses (never starts daemon)
protoagent queue [--dir <rel>] pause|resume|rm <slug>
protoagent run <pipeline> "<task>" | --task-file F [--ticket <url|id>] [--trust] [--no-headless]   # start run (JSON); headless is default (`--headless` hidden alias); `--no-headless` forces PTY
protoagent run <approve|reject|retry|skip|pause|resume|abort|rm> <run> [reason]
protoagent run replay <run> <step> [feedback]    # run a paused or finished run again from step id <step>
protoagent run link <key> <value>                # from a step session: attach run metadata (e.g. `pr`)
protoagent runs [--stats]                        # project runs (JSON); --stats prints aggregated metrics (JSON)
protoagent handoff [--blocked <reason> | --verdict ok|reject [--finding <text>]... [--findings-file <path>]]   # from pipeline step: done, blocked, or structured review verdict
protoagent move <name|id> --from <node> [--dest <dir>]   # move session from node to here (fleet.md, "Session transfer"); --workdir — project on node, defaults to searching all
protoagent daemon [--restart]                    # protoagentd in foreground / restart with resume
protoagent update [--check] [--version <tag>]    # check for or install the latest release (or a specific tag, e.g. v0.8.8)
protoagent node add <id> <ssh-host>              # step-by-step check (ssh, protoagent, version, socket) and write to nodes.json
protoagent node rm <id>                          # tunnels to the node in all processes close within ~1s
protoagent node rename <id> <new-id>             # new node name; tunnel reopens under it, nothing changes on the node
protoagent node ls
protoagent node info <id>                        # same checks for a known node
protoagent node-info                             # JSON {socket, proto, version}; invoked by `node add` over ssh
```

Common flags: `--node <id>` (not on `init`, `notify`, `hook`, `hooks`, `handoff`, `move`, `pipelines trust`, `triggers`, `queue`, `node`, `node-info`, `daemon`, `update`; also refused inside a step session when `PROTOAGENT_CTL` is set) and `--workdir <dir>`.
With `--node`, the CLI keeps its own `ssh` process running for the duration of the command and terminates it on exit.

`new` rejects pipeline-only agent profiles (non-`pickable`). With `--role <id|name>`, it copies the project role's
agent, args, prompt, and worktree (defaulting `-n` to the role name, made unique by the daemon) and records the run
on the role. Without `--role`, it passes the profile's permission-bypass flag for agents with
`AgentCaps::default_bypass` (`claude`, `agy`), matching the UI default.

`notify` and `hook` are called by the agent from its session: they read the session from `PROTOAGENT_SESSION`
(no-op without it), do not spawn the daemon, wait at most 1s, and always exit with 0—a hook must not break the
agent. `hook [payload]` forwards a Codex `notify` JSON argument via `Request::Hook` (falling back to `Notify` on
older daemons); without `payload`, it delegates to `notify --kind wait` (which reads Claude hook JSON from stdin
when piped). `handoff` reads the same variable and does not spawn the daemon either, waits up to 5s for the ack,
prints what the daemon received, and exits non-zero on any failure. `--blocked` cannot be combined with `--verdict`,
`--finding`, or `--findings-file`; `--verdict` accepts `ok` (no findings) or `reject` (at least one finding).
`run` enables headless mode by default (`--headless` is kept hidden for backwards compatibility; pass `--no-headless`
to run headless-capable steps in a PTY terminal). `run link <key> <value>` requires `PROTOAGENT_SESSION` inside a
pipeline step session.
Pipelines, runs, and steps — see `pipeline.md`.

`init` preserves an existing `.protoagent/project.json`'s `name` and `description` for omitted flags
and fails without overwriting if the file is damaged.

`pipelines trust <name>` validates `.protoagent/pipelines/<name>.toml` locally without spawning
the daemon, prints its command/script/holdout/profile/role summary, and writes the trust record via
`core::pipeline::trust::trust`. Like `triggers trust`, it refuses `--node` and exits 1 inside a
protoagent session (`PROTOAGENT_SESSION` or `PROTOAGENT_CTL` is set).

`triggers check` reads the local project without a daemon. A missing file, a spec error, or a
pipeline name with no file in `.protoagent/pipelines/` exits 1; a good file prints
`trusted: yes|no` and exits 0 either way. Whether the named pipelines parse is `pipelines`' job.
`triggers trust` makes the same checks, prints the file and confirms that text; an edit needs a new
confirmation. It exits 1 inside a protoagent session (`PROTOAGENT_SESSION` or `PROTOAGENT_CTL` is set).
It does not trust the pipelines the file names: confirm each with `pipelines trust <name>` (or
`run <pipeline> --trust`).
The format is in `core.md`, "Triggers".

`queue` manages `.protoagent/changes/<slug>/queue.json` (or `--dir <relative-path>`) for
`local_waves` triggers without starting the daemon. When `--workdir` is omitted inside a linked git
worktree, `queue` auto-resolves the main repository root via
`git rev-parse --path-format=absolute --git-common-dir --git-dir` (explicit `--workdir` overrides
this). Mutating subcommands (`add`, `pause`, `resume`, `rm`) are refused inside pipeline step
sessions (`PROTOAGENT_CTL` is set). `add` validates the pack and preserves `enqueued_at` on repeat
updates; `ls` performs a best-effort run lookup if a daemon is already running (showing `waiting`,
and `"waiting": true` under `--json`, when a running wave has a step waiting on a human gate or
permission prompt); both `add` and `ls` run read-only `triggers::preflight` checks and print
actionable blockers, copy-paste fix commands, and low-disk warnings to `stderr` (keeping
`ls --json` stdout strictly JSON, and printing `cd '<root>'` before fixes when the shell cwd differs
from the resolved project root); `pause`/`resume` toggle the entry without losing state;
`rm` removes only `queue.json` and leaves `spec.md` and `wave-*.md` intact.

Exit codes: 0 ok, 1 operation error (`error: …` on stderr), 2 usage (clap).
`--json` is supported by `ls` (serde, assignments or index projects); `pipelines`, `runs`, and `run <pipeline>`
always print JSON.

## Attach (interactive)

- crossterm: raw mode is enabled before streaming and disabled after exiting the
  loop; there is no Drop guard—a panic leaves the terminal in raw mode.
- Input consists of crossterm key events translated into bytes: characters, Ctrl+letter,
  Enter/Backspace/Tab/Esc, arrow keys, Home/End; other keys and Ctrl+Shift
  are not forwarded. Terminal resize → `resize`.
- Detach: `Ctrl-]`; session status from the daemon → print and exit; `Gap` → clear screen.
- Connection drop → reconnect with cursor every second until `Ctrl-]`. Keys pressed during
  reconnect are dropped rather than queued until reconnection (per FLEET-DESIGN decision: input is blocked).

## Daemon autostart

`core::client::daemon::connect_fresh()` → `client::connect_or_spawn()`: if the socket does not
respond → spawn `protoagentd` next to the binary (own process group,
stdin/stdout → null, stderr → `~/.protoagent/daemon.err`) → poll up to 4s.
Daemon from an older binary: if no sessions are running, it restarts itself; otherwise,
a warning about `protoagent daemon --restart`. Connections are short-lived, per
command; attach uses a dedicated connection.

## Output

- `ls` tables use `println!` with fixed column widths, without colors or spinners.

## Tests

- `crates/cli/tests/cli.rs` — real `protoagent` binary against real `protoagentd` in a
  temp home (separate `PROTOAGENT_HOME` and `HOME` per test via `Command::env`): `init`,
  `new -a <fake> --no-attach` → `ls` / `ls --json` → `rm`, `halt`, `new` without `init`, `--node` on a local
  command, `node ls` on an empty home, `run` of a nonexistent pipeline (error names the file),
  `run replay`, `triggers check` (spec error, missing pipeline, trust before and after an edit; no daemon starts),
  `handoff` (prints the ack; non-zero without daemon, which it does not spawn), `handoff --verdict` validation
  and old-daemon capability check, and `log` streaming until session status. Agent is a fake profile (`[detect] kind = "none"`,
  `sleep`). The test builds the daemon (`cargo build -p protoagent-daemon`, next to CLI) and starts it itself;
  a `Cleanup` guard terminates it with SIGTERM. `tests/recent.rs` — `init` writes the project to `recent.json`.
- Unit tests in `crates/cli/src/main.rs` (`hook_tests`, `tests`): `Request::Hook` capability gating and fallback
  to `Notify`, `--node` gating across subcommands, and char-boundary truncation in `short_sid`.
- Requests sent by the CLI are also covered in `crates/daemon/tests/` (`assignments.rs`, `e2e.rs`,
  `error_codes.rs`) and `crates/core/tests/core_tests.rs` (store, index).
- Planned: clap help/error snapshots; `log`/`signal`/daemon restart; PTY attach test.
