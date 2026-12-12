# Компонент: `core` — задания, профили, детекторы, экстракция

Milestone: M2
Зависимости: protocol (синхронный клиент), serde/serde_json, toml, rusqlite (bundled, за
фичей `sqlite`), regex, libc; блокировка индекса — `std::fs::File::lock`

Фича `sqlite` (по умолчанию включена; daemon и ui включают её явно, CLI собирается с
`default-features = false` и SQLite не компилирует: CLI не вызывает функции за фичей, все чтения
этих хранилищ идут в демоне и UI): чтение хранилищ opencode (`detect/opencode.rs`)
и agy (`conversation_summaries.db` в `detect/agy.rs`). Без неё detect для `DetectKind::Sqlite`/`Agy`
деградирует явно: `discover`/`delete_session` (opencode) возвращают ошибку, остальные вызовы —
пустой результат и одно предупреждение в stderr; `agy_subagents`/`agy_summary_text`/export — пусто,
`agy_snapshot_db` — простое копирование файла.

## Назначение

Библиотека без tokio-зависимостей (работает и в CLI, и в демоне, и в UI, тестируется
синхронно): хранилища (assignments/index/recents/project), профили агентов,
детекторы session id, экстракция артефактов, учёт ресурсов, бюджеты, клиентские
хелперы демона.

Модули узла (рядом с демоном): `paths`, `store`, `project` (что демон отдаёт клиентам по `projects` / `project`), `profiles`, `detect`, `extract`, `stats`, `budgets`, `roles`, `menu`, `github`, `pipeline` (контракт pipelines: спецификация, `run.json`, чистый автомат `next`, trust, метрики — pipeline.md), `time`.
Клиентские (`client::`, говорят с демоном по сокету): `daemon`, `nodes`, `tunnel`. Модули узла не зависят от `client::` (см. `lib.rs`).

## Хранилища

| Сущность | Путь | Формат (заморожен v1) |
|---|---|---|
| Assignment | `<dir>/.protoagent/assignments/<id>.json` | `Assignment` (`store.rs`): id, name, agent, agent_session_id, workdir, status `created\|running`, adhoc, args, prompt, worktree, branch, mem_max, role, run (шаг какого run), title, таймстампы |
| Артефакты | `<dir>/.protoagent/assignments/<id>.extracted.json` | `{kind,text,url,first_seen,last_seen,count,hyper}`, cap 500 по last_seen |
| Статистика | `<dir>/.protoagent/assignments/<id>.stats.json` | `runs: [{started, finished, exit_code, peak_mem_kb, out_bytes, cpu_ms, reason}]`, cap 50 |
| Проект | `<dir>/.protoagent/project.json` | `{name, description}` |
| Роли | `<dir>/.protoagent/roles.json` | `roles.rs` |
| Pipelines | `<dir>/.protoagent/pipelines/*.toml` | спецификация, pipeline.md |
| Runs | `<dir>/.protoagent/runs/<run>/run.json` (+ `handoff-<step>.md` шагов) | `"v": 1`, пишет только движок демона; pipeline.md |
| Git | `<dir>/.protoagent/.gitignore` | пишется один раз (`store::ensure_gitignore`): `assignments/`, `runs/`, `worktrees/` — локальные; `project.json`, `roles.json`, `pipelines/`, `steps/`, `agents.d/` — в git |
| Recents | `~/.protoagent/recent.json` | cap 20, dedup по path |
| General | `$HOME` (задания — `~/.protoagent/assignments`); при нестандартном `PROTOAGENT_HOME` — `<home>/general` | та же схема |
| Ноды (M6) | `~/.protoagent/nodes.json` | `{version: 2, nodes: [{id, host, socket}]}` (`client/nodes.rs`): ssh-хост и абсолютный путь сокета демона ноды, без секретов; flock на `nodes.lock`. Пишут `protoagent node add/rm/rename` и UI, читает туннель; см. `fleet.md` |

Дом — `PROTOAGENT_HOME` или `~/.protoagent`, права 0700 (`paths::ensure_home`: там логи
и сокет).

Инварианты: валидация путей (canonicalize/is_dir/есть `.protoagent`), id = 8 hex, имена
уникальны в папке (демон добавляет ` (2)`, если `unique_name`); запись — атомарная
(уникальный tmp + fsync + rename); глобального индекса заданий нет — их список читается
из папок проектов. Непарсящийся JSON-файл состояния не затирается — уходит в
`<file>.bad` (`read_json_or_set_aside`). Пишет assignment-файлы только демон; клиенты
читают `Store` и меняют через `core::client::daemon`.

## Профили агентов (TOML, слои)

```
builtin (в бинаре: claude, agy, codex, opencode, shell, sh)
  ← ~/.protoagent/agents.d/*.toml
  ← <dir>/.protoagent/agents.d/*.toml
```

```rust
struct Profile {
  name: String, description: String,
  launch: String, resume: String, fork: String, // шаблоны: {session_id}, {workdir}
  env: BTreeMap<String,String>, shell: Option<String>,
  detect: DetectCfg,                       // kind: DetectKind {Sqlite|FileGlob|Agy|None}, db, dir
  budgets: Budgets,                        // memory_max/memory_high: Option<String> ("none" = учёт без лимита), pids_max
  extract: ExtractCfg,                     // enabled, доп. регэкспы {regex,label}
}
```

Доменные возможности семейств CLI-агентов (способ передачи промпта, флаги разрешений, поддержка
`--model`/`--effort`, headless, OSC 7501) сосредоточены в `agent.rs` (`AgentKind` / `AgentCaps`).

`agy` — Antigravity CLI (`launch = "agy"`, `resume = "agy --resume {session_id}"`, `AGY_CLI_OSC7501=on`,
detect `agy` по `conversation_summaries.db`). `codex` — OpenAI Codex CLI (`launch = "codex"`, detect `none`:
id разговора при запуске неизвестен; `resume = "codex resume {session_id}"` работает после привязки
id через `protoagent set-id`, id вида `--last` отклоняется; первый промпт идёт после флагов и `--`); effort уходит как `-c model_reasoning_effort=<v>`. `shell` — login-шелл пользователя (`exec "${SHELL:-/bin/sh}" -l`, detect `none`, рестарт
открывает новый шелл). `sh` — только шаги-команды pipeline (`sh -c`), его не выбрать для сессии или
роли (`profiles::pickable`).

Merge-семантика: домашний слой заменяет профиль с тем же именем целиком (или добавляет
новый). Проектный слой (чужой репозиторий) не может подменить команды известного
профиля — только `Overlay`: budgets (поля заменяются) и extract (паттерны — union);
новый профиль добавить может. Ошибки слоёв (невалидный TOML, неизвестный `detect.kind`)
не валят демона — файл исключается + warning.
Валидация: обязательны name, launch и секция `[detect]`; file-glob требует dir,
sqlite — db. Наследования нет.
`{session_id}` подставляется только в кавычках (`shell_quote`). `launch` с
`{session_id}` (claude `--session-id`) = id назначает клиент (`preassigned_id`, UUID v4),
детект не нужен. «Apply» бюджета из UI — `write_project_budget` →
`agents.d/budget-<agent>.toml`.

## Детекторы session id (`detect/`)

| Kind | Snapshot | Discover |
|---|---|---|
| FileGlob (claude) | список `*.jsonl` в `~/.claude/projects/<enc>/` (`CLAUDE_CONFIG_DIR` учитывается) | новый файл, которого не было в снимке и который не открыт в другом приложении |
| Sqlite (opencode) | `MAX(time_created)` по directory | id с `time_created > snapshot` (read-only, busy_timeout 5с) |
| Agy (agy) | список `conversation_id` в `conversation_summaries.db` по `workspace_uris` | новый `conversation_id`, отсутствующий в снимке и не занятый другим хостом (read-only, busy_timeout 2с) |

Discovery: poll 500мс; общий таймаут 10 мин — поток демона (`Manager::spawn_discovery`).
Запускается, только если id неизвестен и профиль его не назначает (opencode, форки);
resume переиспользует известный id. Найденный id, уже занятый другой сессией, пропускается.
Enc-правило claude: `path.replace('/', "-")`.

Ещё в модуле: `session_exists` (есть ли что resume-ить — иначе launch), `list_sessions`
(история разговоров агента в папке, заголовки claude с кэшем по mtime),
`session_titles` (заголовки заданных разговоров по `(cwd, id)`: stat на транскрипт claude, один
запрос к opencode — для `titles` в snapshot),
`live_sessions` (обход процессов через `protoagent_sys`: какие разговоры открыты и в каком
приложении, кэш 2с).

## Экстракция артефактов (`extract.rs`)

```
байты PTY → OSC 8-гиперссылки (stateful, хвост между кусками) → link | pr | issue
         → strip_ansi (своя state machine) → буфер строк (cap 4КБ)
         → RegexSet: TODO/FIXME с file:line + паттерны профиля
  → дедуп (обрезка хвостовой пунктуации) → upsert; flush сразу при новом артефакте,
    иначе раз в 5с и при завершении сессии
```

Ссылки берутся только из гиперссылок терминала (OSC 8); голые URL из текста — шум,
отбрасываются (и чистятся из старых файлов при загрузке). Вид PR/issue — по URL.
Компиляция: один `RegexSet`; длина строки ограничена → ReDoS-безопасно.

`transcript_artifacts` collects the whole conversation of a Claude or `agy` session from its
transcript (`~/.claude/projects/<dir>/<session>.jsonl` or
`~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`), live or not:
URLs from user/assistant text and WebFetch targets, PR/issue URLs from tool results (`gh` output
via `Bash` or `agy`'s `run_command`), files changed by Write/Edit/MultiEdit/NotebookEdit /
`write_file`/`edit_file` (`file`), and top-level `brain/<id>/*.md` artifacts for `agy`. The UI
merges them with `extracted.json` and re-parses a transcript only when its mtime changes.

## Резюме сессии (`summary.rs`)

Одно-два предложения от `claude-haiku-5-5` (или `agy -p --model "Gemini 3.8 Flash (Low)"` для
сессий `agy` и как fallback, если `claude` недоступен; при сбое CLI для `agy` — fallback к
`title`/`preview` из `conversation_summaries.db`) по выжимке ленты Activity (`digest`: промпты,
правки, PR, вопросы, упавшие команды, первые строки ответов; длинная лента — последние ~30 КБ).
Пора делать (`due`), когда transcript изменился с прошлого резюме и молчит `QUIET` (60 с):
работающий агент пишет в transcript каждые несколько секунд. Хранится в `<id>.summary.json` вместе
с отметкой transcript (mtime, размер), входит в `data_files`. `project::summary_jobs` — задания
проекта, которым пора; снимок проекта несёт `summaries`. Запуск (`make`) — `claude -p` с
`--no-session-persistence`, `--max-turns 1`, `dontAsk` (либо `agy -p --output-format json
--disable-slash-commands --print-timeout 30s` с последующей очисткой служебного `conversation_id`),
из временной папки (CLAUDE.md и хуки проекта ни при чём). Промпт запрещает утверждать то, чего нет
в ленте: без этого модель придумывала статусы PR.

## Activity (`activity/`)

`read_for(kind, text)` reads a Claude or `agy` transcript into `Activity`: turns, and the
session's `Usage` (cost, input / output / cache tokens) summed from the last `cost-state` of each
Claude process (a resume keeps the process start and its totals, a fresh process starts from zero)
or from `PLANNER_RESPONSE` token counts for `agy`. A turn: who started it (person, slash command,
background task), the steps that matter — edits with `+N −N` from `toolUseResult.structuredPatch`,
commands with duration and failure, AskUserQuestion / `ask_question` with the answer and wait,
subagents, PRs from `toolUseResult.gitOperation` — the last answer, and its duration (Claude's
`system/turn_duration` when present). Runs of reads (Read/Grep/Glob and shell reads by a word list)
fold into one `Explore` step; subagent lines are skipped. Also read: interruptions, refusals
(`permissionDecision`), skills, WebFetch, edits made by shell commands (`bashEditDiff`), per-turn
tokens (usage once per `message.id`), and Claude's session lines — `system/away_summary` (recap),
`permission-mode`, `pr-link`, `queue-operation`, per-model cost and API / tool time from
`cost-state`, the context of the latest call.
`subagents_for(kind, path)` sums each `<session>/subagents/*.jsonl` with its `.meta.json` (Claude)
or child conversations by `parent_conversation_id` and `/swarm` sibling workers by `group_id` from
`conversation_summaries.db` (preserving `agent_name`) and their
`brain/<child_id>/.system_generated/logs/transcript.jsonl` (`agy`).
`detect::refresh_agy_models` / `load_cached_agy_models` cache deduplicated model families from
`agy models` (`~/.protoagent/cache/agy-models.json`), and `detect::agy_custom_agents` discovers
custom `--agent <name>` profiles from `~/.gemini/antigravity-cli/agents/*.md` and
`<workdir>/.gemini/agents/*.md`.
`project::activity(home, workdir, key)` serves the `activity` request: the assignment's
transcript through its profile's `detect.dir`, re-parsed when its (mtime, size) changes.

## Ресурсы и бюджеты (`stats.rs`, `budgets.rs`)

- `usage_by_session(sids)`: один проход по pid — `live_sid` у каждого, полный `proc_info`
  (rusage/io) только у членов запрошенных сессий; суммы RSS/pids/cpu/disk по sid (агент —
  лидер своей сессии). `own_scope` + `cgroup_usage`: если у сессии свой `run-*.scope` —
  учёт по cgroup (ловит ушедших через setsid и tmpfs).
- Режим бюджетов (`detect_mode`, один раз): `Cgroup` (memory+pids и `systemd-run`) →
  обёртка `systemd-run --user --scope -p MemoryMax/MemoryHigh/PIDsMax` (high по
  умолчанию 0.8·max); `Prlimit` (только pids); `None`.

## Resume-движок

Живёт в демоне (`Manager::ensure`, `assignment_open`); core даёт клиентам `client/daemon.rs`:
`connect_fresh` (поднять демона; старую сборку перезапустить, только если ничего не
running → `DaemonBuild::{Current,Updated,Stale}`), `new_assignment`, `open_assignment`,
`update_assignment`, `delete_assignment`; обёртки чтения `projects`, `project`, `assignments`,
`machine`, `github*`.

`ensure(assignment)`:
1. профиль = resolve(agent) по слоям папки
2. сессия демона running → ok
3. stopped → рестарт (O_APPEND — история живёт); resume, если `session_exists`, иначе launch
4. отсутствует → create
5. agent_session_id пуст → discovery в фоне → записывается в assignment

## Тесты

- Unit: parse_size/wrap_command.
- Интеграция (`tests/core_tests.rs`): слои профилей и запрет подмены проектом, detect
  kinds, file-glob discovery, CRUD, экстракция (классификация,
  OSC 8 на границе кусков, длинная кириллица), заголовки claude, live_sessions,
  usage/cgroup; `damaged_state.rs` — битый файл состояния уходит в `.bad`; `home_perms.rs` — 0700;
  `nodes.rs` — `nodes.json`, имена и rename; `pipeline_*.rs` — разбор, фикстуры, автомат, метрики.
- `core_tests::live_sessions_sees_parent_claude` выполняется только внутри Claude Code (ищет
  родительский `claude` в таблице процессов) и изредка падает в полном прогоне; отдельно проходит.

## Перф (цели, не замерялись)

- ANSI-strip: > 500 МБ/с на ядро (state machine; строки < 8 байт не сканируются).
- Регэкспы: RegexSet single-pass; бюджеты: < 2% ядра на поток 10 МБ/с.
- SQLite-запросы: только по необходимости (create/discovery), не в горячем пути.
