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
protoagent new  [-a agent=claude] [-n name] [-d dir] [--no-attach] [--worktree]   # requires init; default name <agent>-<4 chars>; --worktree — git worktree on branch pa/<name>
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
protoagent notify [--kind wait|stop|clear] [message]   # from agent hook: session is waiting for user / not
protoagent pipelines                             # project pipelines with parse errors (JSON)
protoagent triggers check                        # .protoagent/triggers.toml: spec, pipeline names, trust status
protoagent triggers trust                        # same checks, then confirms the file: the daemon starts runs from it
protoagent run <pipeline> "<task>" | --task-file F [--trust] [--headless]   # start run (JSON); --headless — headless steps without TUI (experimental)
protoagent run <approve|reject|retry|skip|pause|resume|abort|rm> <run> [reason]
protoagent run replay <run> <step> [feedback]    # run a paused or finished run again from step id <step>
protoagent runs                                  # project runs (JSON)
protoagent handoff [--blocked <reason>]          # from pipeline step: step done / blocked
protoagent move <name|id> --from <node> [--dest <dir>]   # move session from node to here (fleet.md, "Session transfer"); --workdir — project on node, defaults to searching all
protoagent daemon [--restart]                    # protoagentd in foreground / restart with resume
protoagent node add <id> <ssh-host>              # step-by-step check (ssh, protoagent, version, socket) and write to nodes.json
protoagent node rm <id>                          # tunnels to the node in all processes close within ~1s
protoagent node rename <id> <new-id>             # new node name; tunnel reopens under it, nothing changes on the node
protoagent node ls
protoagent node info <id>                        # same checks for a known node
protoagent node-info                             # JSON {socket, proto, version}; invoked by `node add` over ssh
```

Common flags: `--node <id>` (not on `init`, `sync`, `daemon`, `notify`, `move`, `triggers`, `node*`) and `--workdir <dir>`.
With `--node`, the CLI keeps its own `ssh` process running for the duration of the command and terminates it on exit.

`new` adds `SKIP_PERMISSIONS` for agents with `AgentCaps::default_bypass` (`claude`, `agy`), matching the UI default.

`notify` is called by the agent from its session: it reads the session from `PROTOAGENT_SESSION` (no-op
without it), does not spawn the daemon, waits for it for at most 1s, and always exits with 0—a hook must
not break the agent. `handoff` reads the same variable and does not spawn the daemon either, but it
waits up to 5s for the ack, prints what the daemon received, and exits non-zero on any failure.
Pipelines, runs, and steps — see `pipeline.md`.

`triggers check` reads the local project without a daemon. A missing file, a spec error, or a
pipeline name with no file in `.protoagent/pipelines/` exits 1; a good file prints
`trusted: yes|no` and exits 0 either way. Whether the named pipelines parse is `pipelines`' job.
`triggers trust` makes the same checks, prints the file and confirms that text; an edit needs a new
confirmation. It exits 1 inside a protoagent session (`PROTOAGENT_SESSION` or `PROTOAGENT_CTL` is set).
It does not trust the pipelines the file names: start each once with `run <pipeline> --trust`.
The format is in `core.md`, "Triggers".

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
  `new -a <fake> --no-attach` → `ls` / `ls --json` → `rm`, `new` without `init`, `--node` on a local
  command, `node ls` on an empty home, `sync`, `run` of a nonexistent pipeline (error names the file),
  `triggers check` (spec error, missing pipeline, trust before and after an edit; no daemon starts), `triggers trust` (refused in a session),
  `handoff` (prints the ack; non-zero without daemon, which it does not spawn). Agent is a fake profile (`[detect] kind = "none"`,
  `sleep`). The test builds the daemon (`cargo build -p protoagent-daemon`, next to CLI) and starts it itself;
  a `Cleanup` guard terminates it with SIGTERM. `tests/recent.rs` — `init` writes the project to `recent.json`.
- Requests sent by the CLI are also covered in `crates/daemon/tests/` (`assignments.rs`, `e2e.rs`,
  `error_codes.rs`) and `crates/core/tests/core_tests.rs` (store, index).
- Planned: clap help/error snapshots; `log`/`signal`/daemon restart; PTY attach test.
