# Built-in PR Viewer

Specification for built-in Pull Request viewing and actions inside `protoagent` (on top of `docs/components/github.md`, `docs/ui/SYSTEM.md`, and the shared diff layer `diff_model.rs` / `components/diff.rs`).

## 1. Window Model and Navigation

- A PR opens **inside the current window (`Win::Main`)** as a regular `Workspace` (`pane_grid`) tab, alongside sessions and `Files`.
- Identifier: `SessionKey::pr(&node, &owner, &repo, number)` with prefix `:pr:<owner>/<repo>#<number>` (parsed into `PrKey { node, owner, repo, number }`). Unlike the `:files` singleton, any number of PRs can be kept open simultaneously.
- Moving: a PR tab supports all `pane_grid` and `app::windows` operations — split next to an agent terminal, move between groups, and pop out into a separate OS window (`Move to new window`). Clicking an already open PR again focuses its tab/window.
- Entry points: clicking any PR row in `Today`, the inspector, `Screen::Prs`, or `Screen::Run` opens the PR Viewer. External navigation to `github.com` remains via the `↗` button in the PR header.
- Phase 1 scope: PRs from existing entry points (sessions, `Today`, inspector, `Screen::Prs`). A dedicated screen listing all repository PRs (`GithubListPrs`) is deferred to the next phase.

## 2. Surfaces and Tabs (B4)

The PR window consists of a compact GitHub-styled header (title, `#N` on one line, solid `GH_*` state pill, author avatar + opened age, `base ← head` branch pills, `+N −M` with 5-block diffstat bar, actions row with link to attached session, `Review`, `Draft`/`Ready`, `Update branch`, `Merge`, `New window`, refresh, and `↗ GitHub`), underline tabs with octicons and count pills (`Overview`, `Commits`, `Checks`, `Files`, `Status`), and a quiet `ICON_PANEL_R` toggle on the right of the tab bar while on `Overview`:

1. **`Overview`** — status/merge readiness banner, framed PR description card (`OVERLAY` header bar with `Created by` author + age, `components::markdown::MdDoc`), review threads, chronological timeline of comments (`Bot` badge for `linear` and `*[bot]` authors) and reviews (tinted `GH_*` border), and a collapsible right sidebar (`Reviewers` with verdict octicons, `Checks & Merge`, `Labels`, `Participants` avatars) toggled via `PrViewerMsg::ToggleOverviewSidebar` independently of the `Files` tree sidebar.
2. **`Files`** — split `Collapsible directory tree` | `Interactive virtualized Diff` (`Unified | Split`, `-w` ignore whitespace, `Full ctx` `-U99999`, clickable `+` in any line's gutter → inline composer and rendering of existing review threads directly below code lines, Pending Review batching `Add to review` → `Review (N)`, `Image Diff` `Side by side | Before | After`, auto-collapsing lockfiles/generated/large files, `Open in Files`).
3. **`Checks`** — list of `checkRuns` (grouped by workflow) + built-in log viewer for the selected job + **`Send log to agent`** button (sends the log tail to the linked session).
4. **`Commits`** — list of PR commits (SHA, message, author, CI status); clicking a commit filters the diff in the `Files` tab to that commit.

Hotkeys when focused on a PR tab (outside text input): `1`/`2`/`3`/`4`/`5` (tabs in `PrViewerTab::ALL` order: `Overview`, `Commits`, `Checks`, `Files`, `Status`), `j`/`k` (next/previous file or check), `u`/`s` (`Unified`/`Split`), `w` (ignore whitespace), `v` (`Mark viewed`), `e` (`Open in Files`), `r` (open/close `Review`), `Esc` (close inline composer or `Review` drawer).

All `GH_*` tokens remain in `components/pr` (`GH_OWNERS`); diff uses the shared `components/diff.rs` and `DIFF_*` / `POS` / `NEG` tokens. There are no continuous animations (`SYSTEM.md` §9).

## 3. Data, Protocol, and Hybrid Diff Engine

In GitHub GraphQL, the `PullRequestChangedFile` object does not return `patch`. Therefore, the node daemon uses a hybrid strategy:

1. **Local Git Fast-Path (`daemon/src/git_diff.rs`):** if `base_oid` and `head_oid` are present in the local git repository (`git cat-file -e`), the daemon reads `git diff --no-color -U3 <base>..<head> -- <path>` and context (`git show <oid>:<path>`) via `sys::spawn_own` with no network requests and zero rate-limit consumption. The worktree is never mutated (`git fetch` / `checkout` are never called silently).
2. **GitHub REST Fallback (`core/src/github/pr_full.rs`):** if the commits are missing locally (someone else's fork or not fetched), the daemon fetches patches from `GET /repos/{o}/{r}/pulls/{n}/files`.

### Protocol v2 (`cap::PR_VIEWER = "pr_viewer"`, `cap::PR_ACTIONS = "pr_actions"`)

Each response fits within the `MAX_FRAME = 4 MiB` frame limit:

- `Request::GithubPrOverview { url }` → `PrOverview` (metadata, body, timeline, reviews, reviewThreads, checks, commits, file list without patches).
- `Request::GithubPrFileDiff { url, path, base_oid, head_oid, workdir, ignore_ws, context }` → `PrFileDiff` (unified diff of one file + `source: local_git | github_rest` + `truncated` flag; `ignore_ws` and `context` have `#[serde(default)]` for compatibility).
- `Request::GithubPrImageDiff { path, base_oid, head_oid, workdir }` → `PrImageDiff` (base64 `base`/`head` bytes from local `git show`, 1.2 MiB limit per side).
- `Request::GithubJobLog { url, job_id, lines }` → `CiLog` (log tail of a specific Actions job).
- `Request::GithubPrAction { url, pr_action }` → explicit user mutations `core::github::PrAction` (`AddComment`, `SubmitReview` with batch `threads: Vec<PendingThread>`, `AddInlineComment`, `ReplyThread`, `ResolveThread`, `MarkFileViewed`, `SetDraft`, `UpdateBranch`, `RerunFailedChecks`) with immediate `Poller` cache invalidation.

On older remote daemons without `cap::PR_VIEWER` (or on `is_unknown_request`), the UI shows basic status and an `Open on GitHub` button.

## 4. Shared Diff Layer (`diff_model.rs` + `components/diff.rs`)

PR Viewer reuses and builds on the shared diff layer from PR #681:

- `diff_model.rs`: `imara-diff 0.2` (`Algorithm::Histogram`, Apache-2.0) for linear diff without the `MAX_LCS_LINES` limit and accurate multi-span word-diff, plus a noise detector (`is_generated_or_lockfile`).
- `components/diff.rs`: `PrecomputedDiff` (`syntect` highlighting once outside `view()`) + viewport virtualization of visible lines (`DisplayRow` + top/bottom `space`), so large PRs maintain stable FPS in `iced` 0.14.

## 5. Implemented and Next Phases

- **Phase 1 (done):** Read-only PR Viewer as a movable tab/window, hybrid diff (local git → REST), `PrecomputedDiff` + virtualization, `imara-diff 0.2`, `Checks` + log view, `Merge`.
- **Phase 2 (done):** interactive review (comments, `Approve`/`Request changes`/`Comment`, inline comments, `Reply`, `Resolve`/`Unresolve`, `Mark viewed`, `Draft`/`Ready`, `Update branch`, `Re-run failed jobs`) and Agent Bridge (`Send thread / all unresolved threads / file to agent`).
- **Phase 2.5 (done):** clickable `+` in diff gutter + inline threads, Pending Review batching (`Review (N)`), Image Diff (`Side by side | Before | After`), `-w` / `Full ctx`, collapsible directory tree, `Commits → Files` filter, headless-native Agent Bridge delivery (`headless_user_message`), PR Viewer hotkeys.
- **Phase 3 (next step):** dedicated screen listing all repository PRs (`GithubListPrs`), `Changes since my last review` scope, ETag/304 cache.
