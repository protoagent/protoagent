# Research: Project Context on Input and Scoped Permissions for Selected Items (2026-11-13)

Origin: wanting the input bar (session launch, pipeline task, role prompt) to autocomplete
available project roles and commands, and having a selection immediately grant permission — and only for that item. Verified
with test runs of `claude -p` on Claude Code 2.1.310 (Haiku, ~$0.03), in a test folder with
`.claude/commands`, `.claude/skills`, `.claude/agents`. Marked **[verified]** — observed in a
run; **[hypothesis]** — needs verification. Related to `research/structured-output.md` §2 (headless).

## 1. Where to Get Context

| What | Source | Status |
|---|---|---|
| protoagent roles | `roles.json`, already in the daemon's project snapshot (`core/src/roles.rs`) | in code |
| Slash commands, skills, agents, tools, MCP | `system/init` of a headless run in the project folder | **[verified]** |
| Descriptions for autocomplete | file frontmatter: `.claude/commands/*.md` (`description`), `.claude/skills/*/SKILL.md`, `.claude/agents/*.md` — in project and `~/.claude` | `init` only has names |

Free context query:

```sh
claude -p "/cost" --output-format stream-json --verbose   # in the project folder
```

- `init` arrives only after the first message: a process with `--input-format stream-json` and no
  message hangs. **[verified]**
- `/cost` does not invoke the model: `total_cost_usd: 0`, `num_turns: 0`, `duration_api_ms: 0`. ~0.9 s,
  `init` ~5 KB. **[verified]**
- `init` is complete: `slash_commands` (project, user, plugins, built-in — 80 in the test),
  `skills`, `agents` (built-in and custom, e.g., `reviewer` from `.claude/agents`), `tools`,
  `mcp_servers`; interactive built-in commands separately — `terminal_slash_commands`
  (`doctor`, `color`, `focus`, `reload-plugins`). **[verified]**
- Interactive-only built-in commands are absent from the list altogether: `/login`, `/resume`, `/permissions`,
  `/hooks`, `/memory`, `/status`, `/help`, `/plan`, `/rewind`, `/export`, `/add-dir`, `/ide`.
  They are replaced by launch flags: `--model`, `--allowedTools`/`--permission-mode`, `--add-dir`,
  `--resume`, `--permission-mode plan`. **[verified]**

For protoagent: the daemon runs this query in the project folder, caches it, and refreshes when
files in `.claude/` change (project and `~/.claude`); the UI receives the list alongside roles.

## 2. Non-Interactive Slash Commands

| Commands | Work in `-p` | Test |
|---|---|---|
| Custom (`.claude/commands/*.md`) | yes, with arguments | `/magic 42` → `MAGIC-42` **[verified]** |
| Skills | yes | `/greet` → skill response **[verified]** |
| Non-interactive built-ins | yes | `/cost` answered; list includes `/compact`, `/clear`, `/init`, `/model`, `/effort`, `/context`, `/usage`, `/mcp`, `/config` |
| Interactive built-ins | no | see above |

The prompt itself is the command: `claude -p "/code-review high"`; in a pipeline — the step's `prompt` field.

## 3. Permission Only for What Was Selected

The session launches with `--permission-mode dontAsk`: anything not pre-authorized is rejected without
prompting. Permissions are granted narrowly:

| Selected | How It Is Granted | Test |
|---|---|---|
| Slash command | `allowed-tools:` in frontmatter | `/when` with `allowed-tools: Bash(python3:*)` → `42`; without the field → denied; same request in plain text → denied **[verified]** |
| Skill | `allowed-tools:` in `SKILL.md` | `/calc` → `42`; `/calc-bare` → denied **[verified]** |
| protoagent role | `--allowedTools` in role args | mechanism already exists: that's how a pipeline step gets `Bash(protoagent handoff:*)` |

Example command frontmatter:

```markdown
---
description: compute with python
allowed-tools: Bash(python3:*)
---
Run exactly `python3 -c "print(41+1)"` with Bash and reply with its output only.
```

Caveats:
- Invoking a skill (`Skill`) itself requires no permission: the model can invoke any skill, while what
  requires permission inside is bounded by its `allowed-tools`. **[verified]**
- Read-only commands (`date`) are allowed by Claude itself even in `dontAsk`. **[verified]**
- A command without `allowed-tools` in `dontAsk` cannot do anything requiring permission: the field must
  be set on the commands used (for project roles — `/issue-loop`, `/pr-merger`, …).
- A compound command (`a && b | c`) is checked piece by piece: every subcommand must be allowed (rejection
  `subcommandResults` in the headless-step experiment). **[verified]**
- A command's permission applies only to its turn: in the same session (`--input-format stream-json`),
  `/when` ran `python3`, while a subsequent plain-text request to run `python3` was denied.
  **[verified]**
- `--disallowedTools=Skill(greet)` forbids the skill **to the model** (`Skill` denied), while a rule for another
  skill does not affect it; a human-typed `/greet` still runs; the skill remains in the
  `init` list. So this restricts autonomous model calls, not human invocations.
  **[verified]**
- Gotcha: `--allowedTools` is variadic and eats a positional prompt — write `--allowedTools=…`
  or place the prompt before flags (which is what `cmd_suffix` does). **[verified]**

Other permission tools, in order of strictness: project `.claude/settings.json`
(`permissions.allow`/`deny`, works headlessly as well, stored in the repo);
`--permission-mode` (`acceptEdits`, `dontAsk`, `plan`, `auto`, `manual`, `bypassPermissions` —
from `--help`; in `auto` a normal command — `python3 -c` — passed without prompting, while `rm -rf <dir>/*`
was stopped by the built-in `safetyCheck`, the same one that triggers in
`bypassPermissions` — it is not specific to `auto` **[verified]**); `--permission-prompts host` with `--permission-prompt-tool` —
the prompt goes to a custom handler (future bridge to protoagent's gate).

## 4. How This Maps to protoagent

1. **Context:** the daemon serves per-project roles and `init` (commands, skills, agents) with descriptions from
   frontmatter; cached per project, refreshed when `.claude/` changes.
2. **Input:** in the input bar, `/` shows commands and skills with descriptions, `@` shows roles and agents; selection
   inserts `/command args` (live session — into PTY, headless — into prompt).
3. **Permissions:** such sessions get `--permission-mode dontAsk`; only the frontmatter of
   selected commands and skills and the role's args grant permissions.

Order: first the cached context query in the daemon, then autocomplete in the input bar, then
`dontAsk` for sessions.
