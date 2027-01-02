# Component: `fleet` — server, nodes, subscriptions

Milestone: M6
Dependencies: system OpenSSH on client, core/protocol/daemon. No new crates.

**Decision 2026-10-31: transport is an SSH tunnel to the daemon's unix socket** (see "M6 Plan").
The "Topology", "Pairing", and TLS sections below reflect the original design; it is deferred to the backlog for nodes without SSH access.

## Purpose

Turns the local application into a distributed system: a node (a machine running
the daemon) connects to the fleet, agents run on its resources, and the UI aggregates
everything. Security comes first: this is a controlled RCE infrastructure.

## Topology

```
UI (laptop) ──TLS──► node home-server (protoagentd, TCP :7601)
      └───────TLS──► node gpu-box
Nodes do NOT connect to each other (v1); aggregation happens on the UI side.
```

- The daemon listens on `127.0.0.1` by default; `--listen [host]:port` overrides it explicitly.
- User recommendation: tailnet/WireGuard (no public exposure).
- Behind NAT (no VPN): reverse-connect from node to UI hub — backlog.

## Pairing (secure onboarding)

```
node: protoagent pair
  → generates one-time token (TTL 5 min) + self-signed CA/server cert
  → prints: host, port, token, SHA-256 fingerprint
UI: "Add node" → host:port + token
  → TLS handshake (pin fingerprint) → consume token → issue client-cert (mTLS)
  → nodes.json: {node_id, host, cert, acl}
```

- Reusing a token is invalid; unpair revokes the certificate (CRL list in `nodes.json`).
- Node ACL: whitelist of profiles and root directories allowed remotely.

## Wire Protocol (see components/protocol, 4.7)

- One multiplexed connection per node; subscriptions:
  `Subscribe{topics:[sessions,stats,artifacts,status]}` → TopicEvent stream.
- Output streaming: cursor-attach + zstd + batching (≤16KB/≤30ms), 5s heartbeat,
  reconnect with cursor → zero loss and no re-tail.
- UI routing: events are tagged with `node_id` — fleet state =
  `Map<node_id, NodeState>`.

## Remote Session Management

- All existing actions (create/ensure/stop/…) are addressed to
  `{node, …}` — the node daemon executes locally (PTY, cgroups, logs stay on the node).
- Artifacts stay on the node and are streamed via subscription (not duplicated).
- UI "open in terminal" commands on a remote node: local external
  terminal → `attach --node <id>` (tunneled through the UI client connection).

## Node Observability

stats subscription (1s): CPU/RAM/disks, daemon RSS, per-session cgroup metrics
(4.5.6), zombies, gap counters. Dashboard: gauges on the node card + alerts
when approaching budgets.

## Tests

- Pairing: happy-path, reused token, TTL, unpair revocation, wrong fingerprint.
- Disconnect: `kill -9` of connection mid-stream → reconnect with cursor → byte-for-byte
  identical state (golden comparison of concatenation).
- ACL: disallowed profile → Denied; audit log records actor/action.
- WAN emulation (`tc netem` 100ms/2% loss): streaming stays alive, cursor recovers.

## M6 Plan

Status: stages 1–6 are done. Above is the original design; wherever it diverges from this section,
this section takes precedence.
Scenario: each machine runs its own daemon (and, if needed, its own UI); the UI on this machine connects
to remote daemons over SSH and manages their sessions just like local ones.

### What exists and what does not

| Topic | Original design | Code |
|---|---|---|
| Transport | TCP+TLS, `--listen` | SSH tunnel to daemon unix socket (D5); no network listener |
| Auth, pairing, ACL, audit | token/certificate | none and not needed with SSH: all protection is 0700 permissions on home dir and node `authorized_keys`; `Hello.auth` is ignored |
| Cursor-attach | M6 | implemented (`after_off`) |
| Heartbeat | 5s | `watch_delta` sends 15-byte `{"type":"ping"}` (legacy `watch` repeats full list); SSH channel kept alive by `ServerAliveInterval` |
| Subscriptions, Ping, zstd, batching | yes | `watch_delta` (`cap::WATCH_DELTA`) pushes incremental session diffs + `projects_gen`/`health_rev`/`machine_rev`/`github_rev`/`linear_rev` and 5 s `ping` keepalives; no zstd or multiplexing yet |
| Node stats | CPU/RAM/disks | `machine` + per-session metrics, gauges on the node screen |
| Reading assignments, git, GitHub | via protocol | node daemon only: `projects` / `project` / `assignments`, branches via node `git`, GitHub via node token |
| Node selection | `{node, …}` in actions | node = socket (`Connection::connect_to`), no field in `Request`; CLI `--node` |
| UI | node rail | node rail and node screen, "Add node" dialog, `App.nodes: BTreeMap<NodeId, NodeView>` |

### Contradictions in the docs

1. **Default listener.** `fleet.md` and PLAN 3.10: daemon "listens on 127.0.0.1 by default".
   Currently there is no TCP at all, and TCP on localhost is accessible to all local users, unlike
   a socket in a 0700 home directory. See D1.
2. **`nodes.json` on two sides.** `{…, cert, acl}` and "CRL in nodes.json" are described in the
   client file, yet ACL and revocation are enforced by the node: a client being revoked cannot be trusted. Two
   files are needed: `nodes.json` on the client (who I know) and `clients.json` on the node (who I allow,
   ACL). Stage 1 implements only the first, without `cert` and `acl`. With SSH (D5), `clients.json` is not needed:
   who the node admits is decided by its `authorized_keys`.
3. **Revocation:** PLAN says "revoking a token pair", `fleet.md` says certificate and CRL. With SSH, revocation means removing
   the client key from the node's `authorized_keys`.
4. **"Zero loss" and "byte-for-byte"** are incorrect: when lagging > 512KB the protocol sends `Gap` +
   snapshot (`protocol.md`). What can be promised is "the screen recovers", not "a gapless log".
5. **Multiplexing vs "wire stays unchanged".** PLAN 4.7 and `fleet.md` want one connection per node,
   but `attach` and `watch` occupy an entire connection. See D4.
6. **`Cursor = (file_gen, byte_off)`** in `protocol.md`: the actual cursor is a single `u64` across all
   segments, and that is sufficient; that goal is obsolete.
7. **`tokio-rustls` dependency:** the daemon and protocol are blocking and do not use tokio. Dropped along with
   TLS (D5).
8. **Profile-based ACL does not restrict execution.** `ensure.env`, `NewAssignment.args`,
   `workdir`, and `input` allow running arbitrary commands in an allowed profile (`env` even allows
   `LD_PRELOAD`, `input` writes directly to the PTY). Promising a "profile whitelist" without forbidding these
   fields is false. See D3.


### Transport: SSH tunnel to unix socket

- **Nothing listens on the network on the node.** As before, the daemon is exposed only on a unix socket in a 0700 home directory.
- **The client keeps one process per node:** `ssh -N -L <local.sock>:<remote.sock> <host>` via
  `nodes::ssh()`, which sets `BatchMode=yes` (key from `ssh-agent` or `~/.ssh/config`, no password
  prompt), `ConnectTimeout=10`, `ServerAliveInterval=5`, and `ServerAliveCountMax=3` for every
  non-interactive SSH call (tunnel, probes, uploads, remote daemon restarts, and file fallback),
  plus `ExitOnForwardFailure=yes` and `StreamLocalBindUnlink=yes` on the tunnel itself. SSH provides
  the heartbeat from the original design. Host key verification is handled by ssh via `known_hosts`;
  we do not touch those options.
- **Local endpoint** is `~/.protoagent/nodes/<id>.sock`. To the client it is an ordinary socket:
  `Connection` opens it by path, and the wire protocol stays unchanged.
- **Each `Connection` is a separate channel in the same SSH session**, so `attach` and `watch` get one-connection-per-stream
  multiplexing for free.
- **Disconnect.** A cold-start failure parks the node in `offline` immediately with no background
  polling. When a live tunnel drops, the client waits 3 s for one quiet grace retry (to cover brief
  Wi-Fi blips and wake-from-sleep) and, if that fails, parks the node in `offline` until the user
  explicitly reconnects (`Connect` in the UI / `Tunnel::retry_now`). `attach` reconnects by cursor
  (already implemented).
- **Compression**: `ssh -C` if WAN benchmarks show it is needed; there is no custom zstd.
- **Remote socket path.** `-L` does not expand `~`. When adding a node, the client runs
  `ssh <host> protoagent node-info`: the command starts the daemon (`connect_or_spawn`) and prints the
  absolute socket path and protocol version. The path is saved in `nodes.json`. Probes are wall-clock
  bounded (25 s) and cancellable on tunnel shutdown; tunnel control prioritizes `stop` over coalesced
  `retry` requests, and UI shutdown bounds tunnel teardown (2 s) so a stalled node cannot hang
  window close or restart.
- **Versions.** `protoagent` must be in `PATH` of non-interactive ssh. On protocol mismatch,
  `Hello` rejects the connection and the UI shows "update protoagent on node".

### Security

- Trust boundary is SSH access to the account on the node: anyone who can SSH in already has
  everything. The daemon does not distinguish a tunneled channel from a local client, because `sshd`
  connects to the socket as the same user. Therefore `Origin`, ACL, and auditing on the node add
  nothing; they move to the backlog together with TLS.
- No custom cryptography, listener, or pairing tokens; no separate TLS review is needed.
- The tunnel socket lives in a 0700 home directory. Access to it grants control of the node, just like the
  local socket.
- `nodes.json`: `id`, ssh host (an alias from `~/.ssh/config` works), absolute path of the remote
  socket. No keys or secrets in the file. The `port` and `fingerprint` fields from stage 1 were removed
  (v2 format).

### Git and GitHub: computed by the node, with its own keys

- Everything the UI currently does with a project path (`repo_of`, `branch_of`, PR and review status,
  session branches) is executed for a remote project by the node daemon and returned over the protocol.
- GitHub access uses only the node's own keys: the `github::token_from` chain on the node
  (`GITHUB_TOKEN`, `GH_TOKEN`, `gh auth token`, git credentials). Agents push using its SSH keys.
  The client's token never travels over the network and never reaches the node.
- A node without a token returns empty GitHub data with the reason "No GitHub token on node". There is no
  fallback to the client's token.
- Local node: the same request to its own daemon, single code path in the UI (stage 3).
- Done (stage 3): session branches arrive in `project` (`ProjectSnapshot.branches`, node `git`);
  `github {urls, heads, focused}` — GitHub polling by the node: cache `~/.protoagent/cache/github.json`,
  `github::plan` intervals and rate-limit pause live in the daemon, response is `core::github::View`
  (`viewer`, `problem`, `rate`, `entries`, `remotes`). `problem: {"kind":"no_token"}` renders as
  "No GitHub token on <node>". Actions: `github_pr` (mergeability, failed job),
  `github_merge {url, head_oid}` (the node re-reads the PR and merges, `expectedHeadOid` = what the
  user confirmed), `github_ci_log {url, lines}` (log tail). On legacy daemons the UI queries
  `github` on every Tick; on `watch_delta` daemons the UI fetches `Health`, `Machine`, `Github`, and
  `Linear` when their pushed revision counters move (plus slower 30 s / 120 s / 60 s fallback
  refreshes when targets exist, and zero steady-state RPCs on idle remote nodes beyond 15-byte
  `{"type":"ping"}` keepalives). The UI never contacts GitHub directly. If the daemon lacks these
  requests (or crashed), the UI shows the last known data and a "daemon
  unavailable" state without hitting GitHub itself (the local poller was removed in stage 4).
  "No GitHub token on <node>" is shown in the inspector and on the node screen.

### Stages (one stage — one PR)

Sizes are estimated lines excluding tests and docs.

| # | What | Size | Depends on |
|---|---|---|---|
| 1 | `core::nodes` (`nodes.json`), `ERR_DENIED`, this plan | ~170, done | — |
| 2 | Reading over protocol: requests for assignments, projects, profiles instead of direct files | ~500, done | 1 |
| 3 | Git and GitHub over protocol: computed by node with its own token (section above) | ~400, done | 2 |
| 4 | Tunnel: `nodes.json` for SSH, `protoagent node add/rm/ls` and `node-info`, ssh process per node with restart, `Connection` by path, `--node` in CLI | ~300, done | 2 |
| 5 | UI: node rail, `Map<node_id, NodeState>`, "add node" dialog (ssh host and name: empty derives id from host; taken or invalid name disables Add), node failure dims only its card; `protoagent node rename` (#325) | ~800, done | 3, 4 |
| 6 | Machine stats in protocol (`machine`, `protoagent node info`) and gauges on the node screen | ~250, done | 4, parallel with 5 |

Tests without real SSH: the node is a second daemon on another socket path (which is how the client sees it), and
`ssh` is replaced with a fake binary, like `gh` in `token_chain_from_env_and_fake_binaries`.

Backlog: TLS and pairing for nodes without SSH (D2, D6, and former stage 4), `Origin`/default-deny/ACL/audit
(former stage 3, needed together with TLS), zstd and batching (if `ssh -C` is not enough), reverse-connect
across NAT.

### Session Move

A Claude or `agy` (`AgentCaps::movable`) session moves natively from a node to this machine, while
sessions whose source or target lacks a native conversation store (ACP profiles, `codex`, `opencode`,
or missing native files) fall back to a bounded `PortableHandoff` (`handoff.md` + referenced
`blobs/`):
`protoagent move <name> --from <node>`, or in the UI via
"Move to…" in the session `⋯` menu (when at least one more node exists): a dialog picks the target node and project on it (dialog and progress — SPEC 4.10). Daemons do not talk to each other; the client ferries the bytes
(`core::client::moves::move_session`, `move_*` requests in `protocol.md`).

1. `move_plan` on source: worktree branch, `origin`, whether checkout is dirty, conversation (or
   handoff + referenced blobs) size, and `handoff_fallback` when moving without a native store.
   The local project is matched by the same `origin` among recents (`project_for_remote`; GitHub by
   `owner/repo`, otherwise by URL), or `--dest` if not found.
2. `move_export`: session is stopped; dirty worktree → `git add -A` and commit
   `WIP: moved to <to>` (`--no-verify`, unsigned); branch → `git bundle` on top of `origin`;
   for native stores: Claude transcript and subagents folder, or `agy` snapshot of
   `conversations/<id>.db` via `VACUUM INTO`, `brain/<id>/`, and metadata row from
   `conversation_summaries.db`. For fallback moves: bounded `handoff.md` (`16 KiB`, raw
   `ThoughtDelta` / `Item::Thinking` / `thinking` stripped, monotonic section unwrapping with
   bijective `## ` escaping across repeated moves, prior deliverable (kept ahead of newer output
   while it fits, dropped first on overflow), failure, and blob carry-over, dynamic budget applied
   by rendered size only on overflow, deliverable/failure/PTY tails
   preserved, strict `a.headless` separation between fail-closed structured JSONL and direct
   ANSI-stripped PTY tails, git status/stat captured before the WIP commit) and SHA-256-verified
   referenced files under `blobs/` (up to `8 MiB`, matching `MAX_LINE_BYTES`, with unexportable
   refs omitted from `handoff.md`).
3. Package files in 2 MB chunks, deflate-compressed (fast level) and base64-encoded:
   `move_read_packed` on source → `move_write_packed` on target; if both support it, the compressed chunk
   is forwarded as-is. A daemon without `move_read_packed` capability falls back to legacy 512 KB `move_read`/`move_write`.
   Reading runs on a separate thread 4 chunks ahead so transfers with both nodes
   overlap. Copy summary (bytes, bytes per wire, elapsed time) is logged as a line in UI Activity
   and in CLI output; daemons log timing for export (stop, wip commit, bundle, conversation)
   and import (fetch origin, branch, worktree, conversation, start) steps.
4. `move_import` on target: missing commits via `git fetch origin` (non-interactive, no password prompt),
   branch created from bundle under the same name (git rejects if it already exists here with different commits or
   is checked out), new worktree at `<repo>-wt/<slug>`. For native packages on a matching native
   target, the conversation is unpacked into the agent's store and resumed with its existing
   `agent_session_id`. For `handoff_fallback` packages (or native packages landing on a target
   without a matching native `MoveBundle`), `handoff.md` and `blobs/` are validated (no symlinks,
   size bounds up to `8 MiB`, SHA-256 verification), imported blobs trigger `BlobStore::gc` with
   the target session pinned, native `convo/` fallback reads the line-aligned tail of the single
   main `agy`/Claude transcript (excluding `subagents/` and sidechain records), `agent_session_id`
   is cleared, and a fresh target session is started seeded with the handoff prompt.
5. Source assignment gets `moved_to: <this machine's name>`; it stays stopped with
   its worktree. Start on the source node clears the marker. The UI hides such assignments from lists under
   History ("moved to <name>"), like closed ones; Open there resumes it.

Limitations: `shell`, `sh`, and unpromptable generic profiles without `[acp]` cannot move; a session without a worktree
moves only the conversation or handoff, leaving code and uncommitted edits on the node; pipeline steps do not
move (they can run on a node, next section); moving back to a node where the branch is still checked out in the old worktree is rejected by git.
Failure after step 2: the source session is stopped but unmarked; Start resumes it.

### Pipeline steps on another node

ADR, decided 2026-12-29 (D8). A pipeline step with `node = "<id>"` (`pipeline.md` §3.7) runs on that
node, e.g. `cargo test` on a Linux server or `ui-shots` on a Mac mini. It does not depend on the agent:
a `run` step works the same way.

**Decision (option A).** The daemon that owns the run connects to the local end of a tunnel that is
**already up**, `~/.protoagent/nodes/<node>.sock`. It never starts `ssh` itself: clients (UI, CLI) keep
the tunnels. No socket, or nobody behind it: the step is blocked with
``node `<node>` tunnel is not connected`` and the run pauses for Retry (or follows `on_fail`, like any
failure). It neither hangs nor runs here instead.

Not chosen: the daemon managing `ssh` (it would need the user's agent and prompts, and a second owner of
the tunnels), and a client ferrying the bytes as in a session move (a run must go on without a client).
So here, unlike in a move, one daemon does talk to another, over the socket a client would use.

**Security invariants.**

- **Keys and tokens of this machine are never forwarded.** The node runs the step with its own
  profiles, sandbox, `.env.proto`, agent logins, SSH keys and GitHub token. No environment goes along,
  user and password are cut from an `https` `origin` URL, and changed or untracked `.env`, `.env.local`
  and `.env.proto` files stay here even when git does not ignore them. What is committed to git, or lies in
  any other untracked file git does not ignore, does travel.
- Only regular files of the run directory are sent or taken back: a link a step left there is not followed.
- The node accepts steps on its main socket only, never on the `ctl.sock` of a step session. It does not
  ask for trust again: the pipeline is confirmed on the asking machine before every step, and whoever
  reaches the socket has the account anyway. What was asked for is kept in the daemon home, out of
  reach of a sandboxed agent.
- `holdout_dir` is enforced by the local sandbox, so `parse` rejects `node` on the steps it covers.

**How it works** (`daemon/src/pipelines/transport.rs` here, `received.rs` on the node):

1. The checkout becomes a commit on top of `HEAD` without touching its index, branch or files, held by
   `refs/protoagent/steps/<token>`, and a `git bundle` on top of `origin`. The bundle, `task.md` and the
   handoffs, feedback and outputs of the run go to the node in the chunks of a session move
   (`move_write_packed`, at most 256 MB a file and 512 MB in all).
2. `step_start`: the node finds its project by the same `origin`, fetches `origin` if commits are
   missing, creates the worktree `<repo>-wt/step-<token>` on branch `pa/step-<token>` with the same
   `HEAD` and uncommitted changes, and starts a **one-step run** there. Its own engine does the rest:
   session, sandbox, handoff, verdict, reminders, timeout. The run is visible in the project on the node;
   that is where its live output is and where a permission question is answered.
3. `step_poll` every 2 s: working, waiting for the user, what it spent. A node that stops answering is
   given 2 minutes, then the step is blocked. A restart of either daemon does not lose the step.
4. Once it ended, also when it failed, the node stops its session and packs a bundle (if anything changed),
   the handoff, the unverified checks and the last 200 lines of output (`output-<step>.txt`). Here the
   difference is applied to the worktree; new commits move the branch if it is still where it was.
   The plan (the tree before and after) is saved first, so after a crash or a failed write the next poll
   does only what is missing. If git cannot finish, e.g. `index.lock` is held, it is tried again for the same
   2 minutes and then the step is blocked with git's error. At the end comes a fresh tree fingerprint, and
   the step closes as a local one would.
5. `step_drop` deletes the run, worktree and branch on the node. A step that was aborted, timed out here, or
   whose changes do not apply is only aborted: its worktree stays on the node, its work is nowhere
   else. Delete that run there.

**Limitations.**

- Both checkouts need the same `origin`, and the project must be among the recents of the node.
- A step whose files were changed here meanwhile fails with "its changes do not apply"; nothing is overwritten.
- A step blocked because the node was away for too long may still work there. Retry stops it, if the node
  is back, and starts a new one.
- A step blocked because the branch could not move has its files here already, and its commits stay on the
  node. Retry runs it again on top of them.
- An abort while the node is away does not reach it: the step works there until it ends or times out.
- A crash of this daemon right after `step_start`, before `run.json` is written, leaves a run on the node.
- Each pass is a new session: an agent gets feedback in its prompt, not in its old conversation. The token
  count of a step is that of its largest pass; its cost is the sum.
- A node id with a `.` cannot be named in `node`: rename the node.

### Acceptance

- An agent runs on a remote machine; its output, artifacts, branch, and PR appear in the local dashboard.
- Killing (`kill`) the ssh process: the tunnel comes back up, attach continues by cursor, and the screen
  recovers. This is "the screen recovers", not "byte-for-byte log" — see contradiction 4.
- A down node dims only its own card.
- The client's GitHub token never reaches the node.

### Decisions

| # | Question | Decision |
|---|---|---|
| D1 | What does the daemon listen on by default | **Decided:** unix socket only; no network listener at all |
| D2 | TLS key model | Dropped with TLS; if it returns — mutual pinning of self-signed certs |
| D3 | What ACL means | Follows from D5: an SSH client owns the account; ACL is in the backlog |
| D4 | Multiplex vs connection per stream | Follows from D5: connection per stream, multiplexed by SSH |
| D5 | Custom TLS or SSH tunnel | **Decided 2026-10-31: SSH tunnel** |
| D6 | Who initiates pairing | Dropped: no pairing |
| D7 | Git and GitHub for remote projects | **Decided 2026-10-31:** computed by the node and returned over protocol using the node's own keys and token |
| D8 | How a pipeline step reaches another node | **Decided 2026-12-29:** the daemon uses a tunnel a client keeps up, and pauses the run without one; no keys are forwarded ("Pipeline steps on another node") |
