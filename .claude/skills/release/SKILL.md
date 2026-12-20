---
name: release
description: Prepare, merge, tag, and publish a protoagent release end-to-end - collect changelog since the last tag, bump version (patch by default or as specified), verify locally, open and merge the release PR, tag the exact merge commit, monitor release.yml, verify GitHub Release/Homebrew/website; pass --draft to pause for review before merging.
---

# Release

Prepare, verify, and publish a `protoagent` release. Follow `CLAUDE.md` and `docs/ARCHITECTURE.md`
(English only in code, docs, commits, PRs, changelog, and release notes).

## Arguments & Version Selection

Accepted argument forms:
- No argument or `patch` (default): bump patch (`0.8.20` -> `0.8.21`) per `CLAUDE.md`.
- `minor`: bump minor (`0.8.20` -> `0.9.0`).
- `major`: bump major (`0.8.20` -> `1.0.0`).
- Explicit semver (`0.9.0`, `v0.9.0`, or prerelease `0.9.0-rc.1` / `v0.9.0-rc.1`): strip any
  leading `v` for `Cargo.toml` and `CHANGELOG.md`; keep the `v` prefix for the git tag (`vX.Y.Z`).
- Optional mode flag: `--draft` (or `draft`) — pause after Phase 1 with a draft `Release vX.Y.Z`
  PR for manual owner review before merging and tagging.

Validate before making changes:
1. Target version is strictly greater than `[workspace.package].version` in root `Cargo.toml`.
2. Tag `vX.Y.Z` does not already exist locally or on `origin`.
3. `git rev-list --count "${PREV_TAG}..origin/main"` is greater than `0`.

By **default** (no `--draft`), `/release` runs **Phase 1 and Phase 2 end-to-end automatically in
one run** without pausing for manual confirmations, stopping early only if a gate fails (red CI on
`origin/main`, failing local `./scripts/ci.sh`, new security advisory in `cargo deny check`,
unaddressed breaking wire change, or failing `release.yml`):
- **Phase 1 — Prepare, Verify & Merge Release PR:** collect changelog, audit release hygiene, bump
  version & lockfile, run full local CI, open `Release vX.Y.Z` PR, and (unless `--draft` was
  passed) merge it directly into `origin/main` once ready.
- **Phase 2 — Tag, Publish & Verify:** immediately capture the exact merged Release PR commit SHA
  (`mergeCommit.oid`), push annotated tag `vX.Y.Z` on that commit, monitor
  `.github/workflows/release.yml`, verify the GitHub Release and Homebrew tap, and verify/update
  `protoagent/protoagent.github.io`.

Never push a `v*` tag before the Release PR is merged into `origin/main` (avoids orphaned tags on
merge/squash commits and prevents publishing unmerged code).

## Pre-Release Audit Checklist

Check these items when preparing every version bump:

- **Git & CI health:** run `git fetch origin --tags`; check `origin/main` CI status
  (`gh run list --branch main --limit 5`) and verify no open duplicate release PR exists
  (`gh pr list --state open --search "in:title 'Release v'"`).
- **Version single source of truth & lockfile:**
  - Root `Cargo.toml` (`[workspace.package].version`) is inherited by all 6 crates via
    `version.workspace = true`.
  - Regenerate `Cargo.lock` (`cargo update --workspace`) after bumping `Cargo.toml`, otherwise
    `cargo metadata --locked` in `./scripts/arch-check.sh` fails.
  - `crates/protocol/build.rs` computes `PROTOAGENT_VERSION` from `CARGO_PKG_VERSION` +
    `git describe --tags --long --match 'v*'` (exact `X.Y.Z` only when built on the tagged commit;
    `X.Y.Z+<n>.g<hash>` between tags).
  - `packaging/Info.plist` and `packaging/homebrew/{Casks,Formula}/protoagent.rb` substitute
    `@VERSION@` dynamically; grep for any stale hardcoded version strings elsewhere if relevant
    (e.g. `README.md`, `docs/`).
- **Quality, security & MSRV gates:**
  - Confirm `origin/main` CI is green and run full local `env -u CLAUDE_CODE_SESSION_ID ./scripts/ci.sh`
    (including heavy daemon invariants `inv_flood`, `inv_many_sessions`, `inv_slow_client`).
  - If `cargo-deny` is installed, run `cargo deny check` (RustSec advisories, licenses, bans,
    sources per `deny.toml`; omitted from CI because it requires network access). Report any
    advisories explicitly; never silently ignore new security advisories.
  - Check whether `rust-version` (MSRV) in root `Cargo.toml` changed since `${PREV_TAG}`; if so,
    sync `README.md`.
  - Check `docs/INDEX.md`, `docs/components/*.md`, and `README.md` for drift when adding CLI
    subcommands, supported agents, or environment variables.
- **Protocol & user-upgrade compatibility:**
  - Inspect `git diff "${PREV_TAG}..origin/main" -- crates/protocol/` for new `Request` variants,
    capability flags (`cap::*`), `PROTOCOL_VERSION` changes, or breaking wire changes.
  - Confirm backwards-compatible `is_unknown_request` fallbacks exist for lagging remote daemons,
    and verify frozen v1 on-disk formats (`docs/PLAN.md` §5: no field renames/removals,
    `#[serde(default)]` on additions).
  - Document required upgrade actions (`protoagent daemon --restart`, remote SSH node upgrade via
    `install.sh --node`) under `### Upgrade Notes` / `### Breaking Changes`.
- **Packaging & self-updater parity:** if any of `scripts/install-release.sh`,
  `scripts/bundle-macos.sh`, `packaging/Info.plist`, `packaging/protoagent.desktop`,
  `packaging/protoagent.svg`, `packaging/homebrew/*`, `.github/workflows/release.yml`, or
  `crates/core/src/update.rs` changed since `${PREV_TAG}`, verify:
  - Archive filenames (`protoagent-{tag}-x86_64-unknown-linux-gnu.tar.gz`,
    `protoagent-node-{tag}-x86_64-unknown-linux-gnu.tar.gz`,
    `protoagent-{tag}-aarch64-apple-darwin.zip`) and `SHA256SUMS.txt` format match across
    `.github/workflows/release.yml`, `crates/core/src/update.rs` (`asset_name`), and
    `scripts/install-release.sh`.
  - Linux desktop assets (`protoagent.desktop`, `protoagent.svg`) stay consistent across
    `.github/workflows/release.yml`, `scripts/install-release.sh`,
    `packaging/homebrew/Formula/protoagent.rb`, and `crates/core/src/update.rs`
    (`install_linux_desktop_assets`).
  - Binary lists (`protoagent`, `protoagentd`, `protoagent-ui`) match across Linux desktop,
    Linux headless node, and macOS `.app` bundles.
  - macOS minimum version stays synced (`packaging/Info.plist` `LSMinimumSystemVersion` vs
    `packaging/homebrew/Casks/protoagent.rb` `depends_on macos`).
  - macOS ad-hoc signing / Gatekeeper caveats (`--no-quarantine` /
    `xattr -dr com.apple.quarantine`) remain accurate in `packaging/homebrew/Casks/protoagent.rb`
    and website `download.html`/`docs.html` until Apple Developer ID notarization is enabled.
- **Publication race conditions, tag ordering & pre-release safety:**
  - Tag `vX.Y.Z` **only** on the merged `origin/main` commit (merge/squash commits orphan
    pre-merge branch tags, and tagging unmerged code publishes unreviewed artifacts).
  - **Never** create a non-draft GitHub Release before `.github/workflows/release.yml` uploads
    `dist/*`: `/releases/latest` would immediately point at an asset-less release and return 404
    on `SHA256SUMS.txt` / archives for `protoagent update` and `install.sh` during the ~12-minute
    build window.
  - Pre-releases (`X.Y.Z-alpha.1`, `X.Y.Z-rc.1`): `crates/core/src/update.rs::parse_semver`
    strips `-prerelease` suffixes, so pre-releases **must** be flagged `--prerelease` on GitHub
    and skip the `homebrew` and `website` jobs so `/releases/latest` is not hijacked.

## Phase 1 — Prepare, Verify & Merge Release PR

1. Fetch and determine the base tag and target version:
   ```sh
   git fetch origin --tags
   # For a stable release (ignore any pre-release tags):
   PREV_TAG=$(git tag --merged origin/main --sort=-v:refname 'v*' | grep -v '-' | head -1)
   # For a pre-release (changes since the most recent tag, including pre-releases):
   # PREV_TAG=$(git describe --tags --abbrev=0 --match 'v*' origin/main)
   git rev-list --count "${PREV_TAG}..origin/main"
   BASE_SHA=$(git rev-parse origin/main)
   ```
2. Work in a fresh `git worktree` from `origin/main` on branch `release/vX.Y.Z`, using a separate
   `CARGO_TARGET_DIR` outside tmpfs `/tmp` (deleted at cleanup). In non-login shells, ensure
   `PATH="$HOME/.cargo/bin:$PATH"` before invoking `cargo`, and pass
   `-c user.name=... -c user.email=...` (matching recent commits) to `git commit`/`git tag` if
   `git config user.name` is unset.
3. **Collect changes strictly since `${PREV_TAG}`:**
   - `git log "${PREV_TAG}..origin/main" --merges --oneline`
   - `git log "${PREV_TAG}..origin/main" --no-merges --oneline`
   - Extract merged PR numbers directly from that commit range (covers both merge commits
     `Merge pull request #N` and squash titles ending with `(#N)`) rather than an unfiltered
     `gh pr list --limit 100`, so PRs already shipped in `${PREV_TAG}` are never pulled in:
     ```sh
     git log "${PREV_TAG}..origin/main" --format='%s' \
       | grep -oE '(Merge pull request #[0-9]+|\(#[0-9]+\))' \
       | grep -oE '[0-9]+' | sort -nu
     ```
   - Inspect those PRs (`gh pr view <n> --json number,title,body,labels,url`) for linked issue
     numbers and user-facing impact.
4. **Draft `CHANGELOG.md` entry (English only, Keep a Changelog 1.1.0):**
   - Prepend `## [X.Y.Z] - YYYY-MM-DD` (today's date) right below the intro header.
   - Always include `### Highlights`: 3–5 bold user-facing bullets for substantial releases, or
     1–3 concise bullets for small patch releases.
   - Include only non-empty thematic sections matching existing style:
     `### Breaking Changes`, `### Upgrade Notes`, `### Added` / `### Architecture & Extensibility`,
     `### Performance & Scalability`, `### Changed`, `### Stability & Bug Fixes`.
   - Link PRs and issues (`[#N](https://github.com/protoagent/protoagent/pull/N)`,
     `[#M](https://github.com/protoagent/protoagent/issues/M)`). Omit noise (pure merge commits,
     trivial CI/formatting retries, and internal `skill/*-lessons` churn unless user-facing).
   - Add `[X.Y.Z]: https://github.com/protoagent/protoagent/compare/${PREV_TAG}...vX.Y.Z` to the
     reference links at the bottom.
5. **Bump version & lockfile:**
   - Update `version = "X.Y.Z"` under `[workspace.package]` in root `Cargo.toml`.
   - Run `cargo update --workspace` (or `cargo check --workspace`) to update `Cargo.lock` for all
     6 workspace crates.
6. **Verify locally:**
   - Run full local CI with `CLAUDE_CODE_SESSION_ID` unset (per `CLAUDE.md`) and
     `CARGO_TARGET_DIR` outside tmpfs `/tmp`:
     ```sh
     env -u CLAUDE_CODE_SESSION_ID ./scripts/ci.sh
     ```
     (Runs `fmt`, `arch-check`, `build`, `clippy --all-targets -D warnings`, `cargo test --workspace`,
     no-sqlite `core` clippy + `cli` tests, and heavy invariants `inv_flood`, `inv_many_sessions`,
     `inv_slow_client`.)
   - Run a quick `CHANGELOG.md` extractor smoke check confirming the new `## [X.Y.Z]` heading and
     `[X.Y.Z]: <compare-url>` footer link parse cleanly for `.github/workflows/release.yml`, so
     GitHub Release notes never silently fall back to `--generate-notes`:
     ```sh
     python3 -c '
     import pathlib, re
     v, text = "X.Y.Z", pathlib.Path("CHANGELOG.md").read_text(encoding="utf-8")
     m = re.search(rf"^## \[{re.escape(v)}\](?:\s*-\s*.*)?$", text, re.MULTILINE)
     assert m, f"missing ## [{v}] heading"
     assert re.search(rf"^\[{re.escape(v)}\]:\s*https://\S+", text, re.MULTILINE), f"missing [{v}]: compare link"
     print("CHANGELOG extract check OK")
     '
     ```
   - Run `cargo deny check` if `cargo-deny` is installed.
7. **Commit, Open & Merge Release PR:**
   - Before opening/merging, check if `origin/main` moved while local CI ran:
     ```sh
     git fetch origin main
     git rev-list --count "${BASE_SHA}..origin/main"
     ```
     If new commits landed, merge/rebase `origin/main` into `release/vX.Y.Z`, add those newly
     merged PRs to `CHANGELOG.md`, update `BASE_SHA`, and re-verify before merging so no
     undocumented PR slips into the release.
   - Stage files explicitly (`git add Cargo.toml Cargo.lock CHANGELOG.md` plus any verified
     release-hygiene doc/packaging fixes — never `git add -A`).
   - Commit with message `Release vX.Y.Z`.
   - Push `release/vX.Y.Z` and open a PR titled `Release vX.Y.Z` — **non-draft** (`gh pr create`)
     by default, or **draft** (`gh pr create --draft`) **only** when `--draft` was requested —
     containing:
     - Version bump summary (`${PREV_TAG}` -> `vX.Y.Z`)
     - Rendered GitHub Release Notes preview (`## What's Changed in vX.Y.Z` + `**Full Changelog**`)
     - Pre-release audit results (CI, `cargo deny`, protocol/packaging/website assessment)
     - Note that tagging happens immediately after the PR is merged
   - Remove the temporary worktree and its `CARGO_TARGET_DIR` **before** running
     `gh pr merge <pr> --merge --delete-branch` (otherwise `--delete-branch` fails while the
     worktree still holds `release/vX.Y.Z`).
   - Unless `--draft` was passed, merge immediately (`gh pr merge <pr> --merge --delete-branch`)
     and continue straight into Phase 2 without pausing.
8. **Optional `--draft` pause:**
   - Only when `--draft` was explicitly passed, keep the PR as a **draft** while waiting for owner
     review so the autonomous `PR Merger` role (`/loop 15m /pr-merger`) does not merge `Cargo.toml`
     and `CHANGELOG.md` before the owner approves the version or notes.
   - After the owner approves, run `gh pr ready <pr>`, merge with `--merge --delete-branch`, and
     proceed to Phase 2.

## Phase 2 — Tag, Publish on GitHub & Update Website

1. Confirm the Release PR is merged into `origin/main` and capture its exact merge commit SHA
   (never tag floating `origin/main` blindly — tagging `mergeCommit.oid` guarantees another PR
   landing on `origin/main` seconds later cannot sneak into `vX.Y.Z` without a changelog entry):
   ```sh
   git fetch origin main --tags
   TAG_COMMIT=$(gh pr view <pr-number> --json mergeCommit --jq '.mergeCommit.oid')
   git show "${TAG_COMMIT}:Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -1
   git merge --ff-only origin/main
   ```
   Verify the version at `$TAG_COMMIT` equals `X.Y.Z`.
2. Create and push the annotated tag on `$TAG_COMMIT`:
   ```sh
   git tag -a "vX.Y.Z" "$TAG_COMMIT" -m "Release vX.Y.Z"
   git push origin "vX.Y.Z"
   ```
3. **Monitor `.github/workflows/release.yml`:**
   ```sh
   sleep 5
   RUN_ID=$(gh run list --workflow release.yml --branch "vX.Y.Z" --limit 1 --json databaseId --jq '.[0].databaseId')
   gh run watch "$RUN_ID" --exit-status
   ```
   **Never** create a non-draft GitHub Release before `release.yml` uploads `dist/*` — doing so
   points `/releases/latest` at an asset-less release and breaks `protoagent update` and
   `install.sh` during the build window.
4. **Verify & sync GitHub Release:**
   ```sh
   gh release view "vX.Y.Z" --json tagName,name,isDraft,isPrerelease,assets,body
   ```
   - Confirm all 4 assets are attached:
     - `protoagent-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz`
     - `protoagent-node-vX.Y.Z-x86_64-unknown-linux-gnu.tar.gz`
     - `protoagent-vX.Y.Z-aarch64-apple-darwin.zip`
     - `SHA256SUMS.txt`
   - Confirm `body` matches the curated `CHANGELOG.md` entry (`## What's Changed in vX.Y.Z` +
     `**Full Changelog**`). If it fell back to raw `--generate-notes` or needs refinement, update
     it with `gh release edit "vX.Y.Z" --title "vX.Y.Z" --notes-file <notes.md>`.
   - For stable releases, confirm `isPrerelease` is `false` and
     `https://github.com/protoagent/protoagent/releases/latest` resolves to `vX.Y.Z`.
   - For pre-releases, confirm `isPrerelease` is `true` and `/releases/latest` did not move.
5. **Verify Homebrew tap (stable releases only):**
   - Check `gh api repos/protoagent/homebrew-tap/commits?per_page=1` and confirm
     `protoagent X.Y.Z` landed. Note that `release.yml` silently skips this job when
     `HOMEBREW_TAP_TOKEN` is unset — report if skipped.
   - Verify the `sha256` values in `Casks/protoagent.rb` and `Formula/protoagent.rb` in
     `protoagent/homebrew-tap` match `SHA256SUMS.txt` on the GitHub Release.
6. **Verify & conditionally update website (`protoagent/protoagent.github.io`):**
   - Check `gh api repos/protoagent/protoagent.github.io/commits?per_page=3` to confirm the
     `release.yml` `website` job updated `index.html` (`#nav-version`), `download.html`
     (`#nav-version`, `#dl-version`, `#dl-macos`, `#dl-linux`, `#dl-node`, `#dl-sums`), and
     synced `install.sh` to `vX.Y.Z` (for stable releases). Report if skipped due to missing
     `WEBSITE_TOKEN`/`HOMEBREW_TAP_TOKEN`.
   - Assess whether user-facing release highlights warrant editorial updates on
     `protoagent/protoagent.github.io`:
     - `index.html`: supported agents table (`#agents`), architecture/feature spotlights, SSH
       fleet / GPU / daemon highlights.
     - `download.html`: fallback version/links (if CI skipped or new platform/artifact added) and
       install instructions.
     - `docs.html`: new CLI commands/flags, install options, env vars, troubleshooting.
     - `assets/`: updated screenshots if major UI screens changed.
   - If updates are warranted (e.g. new agents, major capabilities, CLI/install changes — like PR
     #1 for `v0.8.20`), clone `protoagent/protoagent.github.io` into a temp directory, create branch
     `docs/release-vX.Y.Z`, apply minimal factual edits, push, open a PR on
     `protoagent/protoagent.github.io`, and delete the temp directory.
   - For pure internal or bugfix patch releases with no site drift, skip opening a website PR and
     state why.
7. **Final report:** share clickable links to the Release PR, GitHub Release, `release.yml` run,
   `homebrew-tap` commit, and website commit/PR, plus any upgrade notes (`protoagent update`,
   `brew upgrade`, `protoagent daemon --restart`).

## Never

- Never push a `v*` tag on an unmerged branch commit.
- Never create a published (non-draft) GitHub Release without assets before `release.yml` finishes.
- Never force-push tags or rewrite an already-published tag's commit.
- Never bump `minor` or `major` unless the owner explicitly requested it.
- Never skip `Cargo.lock` regeneration when bumping `Cargo.toml`.
