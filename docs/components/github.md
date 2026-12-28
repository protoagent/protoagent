# Plan: GitHub integration — rich PR/issue artifacts

Version: 1.4 (2026-11-07) · Status: phases 2–3 done (GraphQL, cache, chips, PR card and screen); from phase 1 — token chain without device flow, no Integrations section in Settings yet; phases 4–5 — planned
Origin: 2026-10-25 discussion (metadata in rail, diff→PR), artifacts code `crates/core/src/extract/`.

---

## 0. Current Implementation

- Code lives in `crates/core/src/github/` (`auth` — token chain, `query` — batched GraphQL, cache and
  scheduler `plan`, `status` — PR/issue parsing, `poller` — `Poller`, `actions` — Merge and CI log,
  `target` — URL → target). Polling is done by the **node daemon** with its own token (fleet.md, D7); the UI sends
  a `github` request once per Tick (`ui/src/app/gh.rs`), never contacts GitHub directly, and never sees the token.
- **Claude session artifacts (2026-10-31):** the sole source of PRs, issues, and links is the transcript
  of the session and its subagents (`extract::transcript_artifacts`). A PR or issue is counted by
  evidence: successful `gh pr|issue <verb>`, `gh api repos/o/r/pulls/N`, MCP call
  `*pull_request*`, URL printed by `gh pr create`, or GitHub `remote:` response on push. URLs in
  tool output and prose are citations. Links are those in the final response of a turn. Such an
  artifact remains even if GitHub returns "not found" (token lacks access). The legacy
  `extracted.json` cache is ignored whenever a transcript exists.
- **Linear (2026-11-14):** a `linear.app/<ws>/issue/<ID>` link in the Artifacts tab renders as
  an issue row: status icon, title, `ID · status`, sub-issue counters (done/total),
  attachments and comments (zeros hidden). Polled by the node daemon (`core::linear`,
  `linear` request: URL + project root); the key is `LINEAR_API_KEY` in `<project>/.env.proto`
  (protoagent's own file, separate from the project's `.env`), one per project. The key never
  leaves the daemon; if missing, the row indicates where it is expected. Cached in daemon memory, TTL 60 s.

---

## 1. Goal

Currently a PR artifact is just a link chip (`Artifact { kind: "pr", url, … }` in
`<id>.extracted.json`). We want to see PR state directly in the dashboard:

- open / draft / merged / closed;
- reviews: approvals, requested changes — and from whom;
- CI: passed / failed / pending;
- conflicts (mergeable), branch, author, `+/−` lines.

Same for issues: open/closed, labels, assignee.

**Non-goals for v1:** PR actions from protoagent (approve, comments, re-run CI), GitLab,
notifications when the window is closed (see §11). Exceptions are two explicit actions from the PR screen
(2026-10-30 decision, `docs/ui/REDESIGN.md`): **Merge** and **Send log**, see §9.

---

## 2. Decisions

| Question | Decision | Why |
|---|---|---|
| Data source | **GitHub GraphQL API** directly (`https://api.github.com/graphql`) | single request with aliases fetches all PRs at once; no external binaries |
| GitHub MCP | **do not use** | MCP is a tool-calling protocol for LLM agents; protoagent is a regular client, adding an extra process and JSON-RPC for no gain |
| SSH key for API | **not possible** | GitHub API only accepts tokens (PAT, OAuth, GitHub App); SSH keys are only for git transport and commit signing. "Use what is already on the machine" is handled by the token chain (§3) |
| Where code lives | `crates/core/src/github/` | used by the daemon; later by CLI (`protoagent ls` with statuses) |
| Who calls API | node daemon (`github::Poller`, `github*` requests, fleet.md stage 3); UI queries daemon | node token stays on the node, client token never travels over the protocol (fleet.md D7). UI has no poller of its own |
| Result storage | separate global cache keyed by URL, **not** in `extracted.json` | `extracted.json` format is frozen (v1); the same PR appears in multiple sessions; data is derived |
| HTTP client | `ureq` + `rustls` (blocking, small) | async is unnecessary — calls already run on a background thread; rustls will be needed in fleet (M6) anyway |

---

## 3. Auth: Token Chain

The token is taken from the first working source — most developers
will not need to configure anything:

| # | Source | How | When it triggers |
|---|---|---|---|
| 1 | Environment | `GITHUB_TOKEN`, then `GH_TOKEN` | CI, power users |
| 2 | GitHub CLI | `gh auth token` (from `gh` keyring) | `gh` is installed and logged in |
| 3 | Git credentials | `git credential fill` with `protocol=https host=github.com` | git uses HTTPS: token in macOS Keychain / Git Credential Manager / libsecret |
| 4 | Built-in sign-in | **OAuth Device Flow** → token in system keychain | none of the above found; "Sign in with GitHub" button in Settings |

- The chain is checked by the node daemon on first poll (no "Re-check" button yet); a found
  token is validated with `viewer { login }` (§4). Invalid → next source.
- The source is remembered and shown in Settings ("via gh CLI", "via git
  credentials", "via GITHUB_TOKEN", "signed in").
- **Storing our own token (item 4):** system keychain only — macOS Keychain,
  Linux Secret Service (`keyring` crate). Never written to disk under `~/.protoagent`;
  never written to logs or UI events either.
- Tokens from items 1–3 are only read; protoagent never saves or copies them.

### Device Flow (item 4)

1. `POST https://github.com/login/device/code` (`client_id`, `scope`) → `user_code`,
   `verification_uri`, `interval`.
2. UI shows the code and an "Open github.com/login/device" button (code is copied to clipboard).
3. Poll `POST https://github.com/login/oauth/access_token` at `interval` until
   the user confirms or the code expires.
4. Token → keychain → `viewer { login }` validation.

Requires registering the protoagent app on GitHub once. `client_id`
is public; no client secret is needed for device flow.

**Open question — OAuth App or GitHub App** (§11):
- *OAuth App* + `repo` scope: sees all user repositories, but `repo` also grants
  write access (there is no read-only scope for private repos in OAuth). For public repos — `public_repo`
  or no scope.
- *GitHub App* (also supports device flow): fine-grained read-only permissions
  (Pull requests, Issues, Checks, Commit statuses, Metadata — read), 8h token +
  refresh. However, the app must be installed on repositories/organizations — friction in
  external organizations.

### Sign Out

"Sign out" deletes **only our** token from the keychain. We do not touch `gh`/git tokens —
after signing out, the chain may pick them up again (we explain this in the UI text).

---

## 4. Queries

### Connection Check

```graphql
query { viewer { login name avatarUrl } rateLimit { remaining limit resetAt } }
```

### Batched Status Query

One query per cycle, one alias per PR/issue (≤ 50 per query, split into multiple
queries if more):

```graphql
query {
  pr0: repository(owner: "mikeshukshin", name: "protoagent") {
    pullRequest(number: 6) { ...Pr }
  }
  pr1: repository(owner: "o", name: "r") { pullRequest(number: 7) { ...Pr } }
  is0: repository(owner: "o", name: "r") { issue(number: 45) { ...Issue } }
  rateLimit { cost remaining resetAt }
}

fragment Pr on PullRequest {
  title number url state isDraft mergedAt closedAt
  author { login }
  headRefName baseRefName
  additions deletions changedFiles
  mergeable                       # MERGEABLE | CONFLICTING | UNKNOWN
  reviewDecision                  # APPROVED | CHANGES_REQUESTED | REVIEW_REQUIRED | null
  latestReviews(first: 10) { nodes { author { login } state } }
  reviewRequests(first: 10) { nodes { requestedReviewer { ... on User { login } ... on Team { name } } } }
  commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }  # SUCCESS | FAILURE | PENDING | ERROR
}

fragment Issue on Issue {
  title number url state closedAt
  author { login }
  assignees(first: 5) { nodes { login } }
  labels(first: 10) { nodes { name color } }
}
```

- Response is parsed by alias; an error on one alias (no access, deleted) does not
  break the rest — GraphQL returns `errors[]` with the path.
- URL → (owner, repo, number) reuses the existing `PR_RE`/`ISSUE_RE` regexes.

### Queue Queries (`github/queue.rs`)

`list_open_issues` and `list_open_prs` read one repository's open issues or PRs (drafts included),
oldest first, optionally with one label: number, title, body, URL, labels, and for PRs
`head_ref` / `head_oid`. One request of up to 100 items, not cached. They take a `&Client`: the
caller clones it from the poller and releases the lock before the request. The answer carries
`rateLimit`; when fewer than `RATE_FLOOR` (100) points are left, `Queue::pause_until` gives the
`resetAt` before which the caller must send no other query. A GraphQL error is an `Err`, never an
empty queue. No code calls them yet; they are for `triggers.toml` intake (core.md, "Triggers").

---

## 5. Cache and Refresh

**File:** `~/.protoagent/cache/github.json` on the node — `{ "<url>": { fetched_at, data | error } }`.
Polling, intervals, and rate-limit backoff live in the daemon (`github::Poller`); "window unfocused"
comes from the `focused` field of the `github` request.
Derived data: safe to delete at any time; rebuilt on the next poll.
Excluded from session "Stored data" (data does not belong to a session).

| What | When to refresh |
|---|---|
| Open PR/issue from `github` request | every 60 s (`query::plan`) |
| Merged / closed | terminal state — not polled (planned daily recheck is not implemented) |
| Others (off-screen) | not polled; served from cache when shown, then refreshed |
| Window unfocused | interval ×5 |
| Error / no access | retry in 10 min |

- Manual "⟳" on the card is planned; currently only a PR after Merge is refreshed out of schedule
  (`poller::invalidate`).
- Eviction: entries not updated for 30 days are pruned when saving the file (`save_cache`).
- API limit: 5000 points/h; batched query ≈ 1 point. `rateLimit.remaining` < 100 →
  pause until `resetAt`, show warning in Settings.

---

## 6. Data Model

- `status::Status` — single PR or issue: `state` (Open | Draft | Merged | Closed), `checks`
  (Pass | Fail | Pending), `review` (Approved | ChangesRequested | Required), title, number, url,
  head_ref, author, `+/−`, approvals/changes, `review_requests`, `reviews`, `mergeable`, comments,
  last commit timestamp.
- `query::Entry { fetched_at, prs: Vec<Status>, error }` — result keyed by target (`Target::key`):
  a single PR/issue by URL or PRs opened from the session branch; `Cache` is their map
  (`cache/github.json`).
- `poller::View { viewer, problem, rate, entries, remotes }` — daemon response to `github`.
- `actions::PrDetail` (`github_pr`) and `actions::CiLog` (`github_ci_log`).

The UI joins artifact URLs and the session branch against `entries`. New artifact kinds (CI runs, Linear, Sentry) get their own
type and card rather than premature shared abstraction.

---

## 7. UI

### Sessions Table — Artifacts Column

Status-colored chip + mini icons:

```
[PR #6 ✓2 ●CI]   [PR #12 ✗ ⚠]   [issue #45]
 green            red+yellow      gray
```

| Status | Chip color |
|---|---|
| Open | `GREEN` |
| Draft | `FG_DIM` |
| Merged | `MAGENTA` |
| Closed | `RED` |

Icons: `✓N` approvals, `✗` changes requested, CI `✓/✗/●`, `⚠` conflict.

### Inspector — Artifacts Tab, PR Card

```
┌───────────────────────────────────────────────┐
│ ● Open   mikeshukshin/protoagent #6        ⟳  │
│ Sessions: show stored data size, delete logs… │
│ feat/session-data-footprint → main · @mike   │
│ ✓ approved by @alice · ✗ changes by @bob      │
│ ⏳ review requested: @carol                    │
│ CI ✓ passed · no conflicts · +64 −11 (8 files)│
│ [Open in browser]  [Copy URL]                 │
└───────────────────────────────────────────────┘
```

When there is no data (not connected / no access) — same chip as before + dimmed reason line.

### Settings (`Ctrl+,`, `Kind::Settings` modal) — new "Integrations" section

Currently contains: Interface size, Ctrl+wheel, Density, Keyboard shortcuts. We add
the section before Keyboard shortcuts:

Connected:
```
Integrations
  GitHub   ● connected as @mikeshukshin (Mike Shukshin)
           via gh CLI · API 4 870 / 5 000 left, resets 21:40
           [Re-check]                       [Sign out]*
```
\* "Sign out" appears only for the "signed in" source (our own token); for gh/git/env
we show a hint explaining where the token comes from and how to disconnect it.

Not connected:
```
Integrations
  GitHub   ○ not connected — PR and issue status is unavailable
           Checked: GITHUB_TOKEN ✗ · gh CLI ✗ · git credentials ✗
           [Sign in with GitHub]   or run `gh auth login`
```

Device flow (modal over Settings):
```
Sign in with GitHub
  1. Open github.com/login/device   [Open]
  2. Enter code   WDJB-MJHT   [Copy]
  Waiting for confirmation…          [Cancel]
```

Invalid/expired token: `● token invalid (401) — [Re-check] [Sign in]`; rate limit exceeded:
`● rate limited until 21:40`.

Plus palette commands `GitHub: sign in` / `GitHub: re-check`. We do not add a separate badge in
the header: status lives in Settings and as a hint line on the artifact card.

---

## 8. Errors and Degradation

| Situation | Behavior |
|---|---|
| No token | chips as before, card: "connect GitHub in Settings" |
| 401 / revoked token | source marked invalid, chain advances to next; reason shown in Settings |
| No repo access (SSO, private) | card shows "no access" (+ "authorize SSO" link if GitHub returned an SSO error) |
| PR deleted / repo renamed | "not found", retry in 10 min |
| Network unavailable | cached data with "updated N min ago" label |
| Rate limit | pause until `resetAt`, serve cache |
| GitHub Enterprise URL | not recognized in v1 (regex matches `github.com` only) — see §11 |

---

## 9. Security

- Token: in node daemon process memory only (and, after phase 4, in system keychain). Never
  written to `~/.protoagent`, logs, events, or `ui.json`; never sent over the protocol in either direction —
  the UI and other nodes never see it.
- Requests only to `api.github.com` (and `github.com/login/*` for device flow), over TLS.
  Exception — job log: REST returns 302 to a signed Actions log storage URL,
  which we follow **without** the `Authorization` header.
- **v1 is read-only except for two explicit user actions** (2026-10-30 decision):
  - **Merge** (`M` key on the PR screen) — the only GraphQL mutation, `mergePullRequest`.
    Only after confirmation in the app window (irreversible) and only when GraphQL
    returned `mergeable: MERGEABLE`; otherwise disabled. Method is the first allowed
    by repository settings in order `mergeCommitAllowed` → `squashMergeAllowed` →
    `rebaseMergeAllowed` (MERGE → SQUASH → REBASE, matching GitHub's button order); the confirmation
    dialog names the method. Permissions: classic token — `repo` (`public_repo` for
    public repos); fine-grained / GitHub App — Contents: write (and Pull requests: write).
  - **Send log** (`L` key) — tail of a failed job's log, REST
    `GET /repos/{o}/{r}/actions/jobs/{id}/logs`, sent as input into the agent session. Writes
    nothing to GitHub; permissions: classic — `repo` for private repos, fine-grained — Actions: read.
  - Review (`R`) and Open (`Enter`) only open the PR in the browser — no token needed.
  - Insufficient permissions (403 / `FORBIDDEN`) — action shows the reason, the rest of GitHub keeps working.
    A `gh auth token` token usually already has the `repo` scope.
- Minimum read permissions: see open question OAuth App vs GitHub App (§3);
  a GitHub App needs Contents: write for Merge.
- `gh`/git tokens are never saved or copied — only read.

---

## 10. Phases

| Phase | What | Estimate |
|---|---|---|
| 1 ✅ except Integrations | `core/github/`: token chain (env → `gh` → `git credential`), `viewer`, URL parsing; Integrations section in Settings (status, user, source, Re-check) | 1–1.5 days |
| 2 ✅ | Batched GraphQL, `cache/github.json`, refresh policy (in daemon) | 1.5–2 days |
| 3 ✅ | UI: chip colors and icons in table, PR/issue card in inspector, PR screen (Merge, Send log), degradation | 1.5–2 days |
| 4 | Device flow + keychain, Sign in / Sign out, GitHub app registration | 1–1.5 days |
| 5 | CLI: `protoagent ls` / `protoagent artifacts` with PR statuses | 0.5 days |

Total ≈ 6–7.5 days. Phases 1–3 deliver value without registering a custom app
(`gh` or git credentials are enough).

### Tests

- Unit: URL parsing → (owner, repo, number); building aliased query and chunking
  by 50; parsing response with partial errors (JSON fixture); TTL policy.
- Token chain: overriding sources via env / fake binaries in `PATH`.
- Manual acceptance: PRs in open/draft/approved/changes requested/CI failed/
  conflicting/merged/closed states on a test repository.

---

## 11. Open Questions

1. **OAuth App or GitHub App** for built-in sign-in (permissions vs installation friction).
2. **GitHub Enterprise** (custom host in Settings and regexes) and **GitLab** — whether they are needed.
3. **Notifications** ("PR merged / CI failed / changes requested") — polling would move
   to the daemon (running without a window) and integrate with the attention model.
4. Other artifact kinds: CI runs (Actions), Linear, Sentry.
5. Other card actions (approve, re-run CI, comments) — v2. Merge and Send log
   are decided (§9).
