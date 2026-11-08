# protoagent

## Orientation

Start with `docs/INDEX.md` (map of crates, modules and docs) and `docs/ARCHITECTURE.md`
(mandatory development rules). Read further docs only as the task needs them.

## Language

- Code comments, commit messages, PR titles and PR descriptions: **English only**.
  Existing Russian comments stay as they are; new and edited comments are in English.
- Conversation with the user: Russian.

## Panics

- `lock().unwrap()` (and `RwLock`/`Condvar` waits) stay: a poisoned mutex means a thread already
  panicked mid-update — a bug. The daemon is crash-only (state on disk, sessions resume), so
  failing loudly is the intended outcome.
- Any other `unwrap()` in non-test code: use `?`, a default, or `expect("why it cannot fail")`.
- Every `unsafe` block has a `// SAFETY:` comment; prefer std / `nix` where they cover the call.
