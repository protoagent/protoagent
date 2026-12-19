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
- **The client keeps one process per node:** `ssh -N -L <local.sock>:<remote.sock> <host>` with
  `BatchMode=yes` (key from `ssh-agent` or `~/.ssh/config`, no password prompt),
  `ExitOnForwardFailure=yes`, `StreamLocalBindUnlink=yes`, `ServerAliveInterval=5`. SSH provides the
  heartbeat from the original design. Host key verification is handled by ssh via `known_hosts`; we do not touch those options.
- **Local endpoint** is `~/.protoagent/nodes/<id>.sock`. To the client it is an ordinary socket:
  `Connection` opens it by path, and the wire protocol stays unchanged.
- **Each `Connection` is a separate channel in the same SSH session**, so `attach` and `watch` get one-connection-per-stream
  multiplexing for free.
- **Disconnect.** The client restarts ssh with backoff, and `attach` reconnects by cursor (already implemented).
- **Compression**: `ssh -C` if WAN benchmarks show it is needed; there is no custom zstd.
- **Remote socket path.** `-L` does not expand `~`. When adding a node, the client runs
  `ssh <host> protoagent node-info`: the command starts the daemon (`connect_or_spawn`) and prints the
  absolute socket path and protocol version. The path is saved in `nodes.json`.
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

A Claude or `agy` (`AgentCaps::movable`) session moves from a node to this machine:
`protoagent move <name> --from <node>`, or in the UI via
"Move to…" in the session `⋯` menu (when at least one more node exists): a dialog picks the target node and project on it (dialog and progress — SPEC 4.10). Daemons do not talk to each other; the client ferries the bytes
(`core::client::moves::move_session`, `move_*` requests in `protocol.md`).

1. `move_plan` on source: worktree branch, `origin`, whether checkout is dirty, conversation size.
   The local project is matched by the same `origin` among recents (`project_for_remote`; GitHub by
   `owner/repo`, otherwise by URL), or `--dest` if not found.
2. `move_export`: session is stopped; dirty worktree → `git add -A` and commit
   `WIP: moved to <to>` (`--no-verify`, unsigned); branch → `git bundle` on top of `origin`;
   for Claude — transcript and subagents folder, for `agy` — snapshot of `conversations/<id>.db` via
   `VACUUM INTO`, `brain/<id>/` directory, and metadata row from `conversation_summaries.db`.
3. Package files in 2 MB chunks, deflate-compressed (fast level) and base64-encoded:
   `move_read_packed` on source → `move_write_packed` on target; if both support it, the compressed chunk
   is forwarded as-is. A daemon without `move_read_packed` capability falls back to legacy 512 KB `move_read`/`move_write`.
   Reading runs on a separate thread 4 chunks ahead so transfers with both nodes
   overlap. Copy summary (bytes, bytes per wire, elapsed time) is logged as a line in UI Activity
   and in CLI output; daemons log timing for export (stop, wip commit, bundle, conversation)
   and import (fetch origin, branch, worktree, conversation, start) steps.
4. `move_import` on target: missing commits via `git fetch origin` (non-interactive, no password prompt),
   branch created from bundle under the same name (git rejects if it already exists here with different commits or
   is checked out), new worktree at `<repo>-wt/<slug>`, conversation unpacked into the agent's store
   (for Claude — directory of the new cwd, for `agy` — `conversations/<id>.db`, `brain/<id>/`, and upsert into
   `conversation_summaries.db` with updated `workspace_uris`),
   assignment created with a new id (name, `agent_session_id`, args, role, title preserved), started via resume.
5. Source assignment gets `moved_to: <this machine's name>`; it stays stopped with
   its worktree. Start on the source node clears the marker. The UI hides such assignments from lists under
   History ("moved to <name>"), like closed ones; Open there resumes it.

Limitations: profiles with `AgentCaps::movable` (Claude and `agy`); a session without a worktree
moves only the conversation, leaving code and uncommitted edits on the node; pipeline steps do not
move; moving back to a node where the branch is still checked out in the old worktree is rejected by git.
Failure after step 2: the source session is stopped but unmarked; Start resumes it.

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
