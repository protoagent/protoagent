# План: конвейеры (pipelines)

Версия: 0.2 (2026-11-05) · Статус: план, кода нет
Основание: обсуждение 2026-11-05 («software factories», «self-improving agents»); разбор кода
демона (reaper, хуки, `assign_lock`, `resume_on_start`); v0.1 этого файла.

**Изменения против 0.1:**
- шаги трёх видов (`agent` / `run` / `gate`) вместо одних ролей с `check`;
- `check` и его исполнитель удалены: проверка — это шаг `run`, то есть задание на встроенном профиле `sh`;
- переходы выполняет один поток движка, `Handoff` только ставит событие в очередь;
- двухфазный запуск шага (`Starting` → `Running`);
- у `handoff` нет `--file`: путь задаёт движок;
- `--add-dir <run_dir>` для агентов в worktree;
- `runs.json` в доме демона;
- в протоколе нет `cwd`;
- работа разбита на независимые задачи (§9).

---

## 1. Цель

Собирать в проекте **любой конвейер** из шагов: агент, команда или скрипт, решение человека.
Следующий шаг стартует сам, а человек вмешивается там, где нужен. Каждый шаг — живая сессия:
её видно во встроенном терминале, в неё можно войти, и она переживает рестарт демона.

**Не цели v1:**
- параллельные шаги (DAG);
- условия и выражения в TOML;
- библиотека шагов между проектами;
- автодеплой и автомерж;
- редактор конвейеров в UI;
- учёт стоимости;
- шаги на других нодах fleet;
- opencode в шаге `agent` (§11).

---

## 2. Что уже есть (опора)

| Нужно | Есть | Где |
|---|---|---|
| Сессия агента с настройками | `Role` → `Role::assignment()` → `NewAssignment` | `core/src/roles.rs` |
| Задание, resume, crash-only | `Manager::assignment_new` / `assignment_open` | `daemon/src/assignments.rs` |
| Команда как сессия | профиль с `detect.kind = "none"`; `prompt` при свежем старте уходит хвостом в командную строку (`Assignment::cmd_suffix`) | `core/src/store.rs`, `daemon/src/manager.rs` |
| Код выхода сессии | `SessionInfo.exit_code`; автоматического рестарта нет | `protocol/src/lib.rs` |
| Конец хода агента, «ждёт человека» | хуки `Stop` / `Notification` → `Manager::notify`; `idle`, `waiting_since` | `profiles.rs::claude_hooks` |
| Изменения сессий | `Registry::notify` / `wait_change(seen, timeout)` | `daemon/src/registry.rs` |
| Ввод в сессию | `Input` + `\r` (так отвечает очередь needs-me) | `ui/src/views/queue.rs` |
| Worktree | `add_worktree` / `remove_worktree` | `daemon/src/assignments.rs` |
| Внимание человека | очередь needs-me | `ui/src/views/queue.rs` |
| Тестовая обвязка демона | `tests/common`, фейковые агенты-профили на `sh` (`tests/waiting.rs`), kill -9 демона (`inv_daemon_kill9.rs`) | `daemon/tests` |

---

## 3. Модель

### 3.1. Конвейер — файл в проекте

`<проект>/.protoagent/pipelines/<name>.toml`:

```toml
name = "feature"
description = "plan → approve → code → lint/test → PR → CI"
worktree = true          # one worktree + branch pa/<slug> per run
max_minutes = 240        # the whole run; default 240

[[step]]
id = "plan"
role = "planner"         # agent step: a role from roles.json (id or name)

[[step]]
id = "approve-plan"
gate = "Approve the plan?"          # gate step: shows the previous handoff

[[step]]
id = "code"
agent = "claude"                    # agent step, inline: Role fields without roles.json
args = ["--model", "opus", "--permission-mode", "acceptEdits"]
prompt = "Implement the plan in {handoff}. Task: {task}"

[[step]]
id = "lint"
run = "cargo clippy --all-targets -- -D warnings"   # run step: any command
on_fail = "code"

[[step]]
id = "test"
run = ".protoagent/steps/test.sh"   # a project script is a custom step
timeout = "20m"
on_fail = "code"
max_attempts = 3                    # default 3 wherever on_fail is set

[[step]]
id = "pr"
role = "pr-writer"

[[step]]
id = "ci"
run = "gh pr checks --watch --fail-fast"
on_fail = "code"
```

Ровно одно из полей `role` / `agent` / `run` / `gate` задаёт вид шага.

| Поле | Виды | Смысл |
|---|---|---|
| `id` | все | уникален в конвейере, `[a-z0-9-]+` |
| `role` | agent | ссылка на роль; поля роли берутся при старте прогона |
| `agent`, `args`, `prompt`, `mem_max` | agent | встроенная роль, те же поля, что у `Role` |
| `run` | run | команда для `sh -c` в worktree прогона |
| `gate` | gate | текст вопроса человеку |
| `timeout` | agent, run | `"20m"`, `"2h"`; по умолчанию: agent 120m, run 30m |
| `on_fail` | agent, run, gate | id **более раннего** шага, куда вернуться |
| `max_attempts` | с `on_fail` | сколько раз можно вернуться, по умолчанию 3 |

**Что считается провалом шага:**
- agent: `protoagent handoff --blocked`, выход сессии без handoff, `timeout`;
- run: ненулевой exit code, `timeout`;
- gate: Reject.

Провал при `on_fail` возвращает прогон назад (attempt + 1). Без `on_fail`, или когда `max_attempts`
исчерпан, прогон встаёт на **паузу** (а не падает): человек выбирает retry, skip или abort.

### 3.2. Подстановки и окружение

Промпт agent-шага — шаблон. Подставляются **пути**, а не содержимое файлов:

| Подстановка | Значение |
|---|---|
| `{task}` | `<run_dir>/task.md` |
| `{handoff}` | handoff последнего завершённого шага (`<run_dir>/handoff-<step>.md`) или `""` |
| `{feedback}` | `<run_dir>/feedback-<step>-<attempt>.md` при возврате, иначе `""` |
| `{run_dir}` | папка прогона |

К промпту дописывается **договор шага** (константа в `core`):
> When the step is complete, write a summary for the next step to `<run_dir>/handoff-<step>.md`
> and run `protoagent handoff`. If you cannot complete it, run
> `protoagent handoff --blocked "<reason>"`.

К args agent-шага добавляются `--add-dir <run_dir>` и `--allowedTools 'Bash(protoagent handoff:*)'`:
агент работает в worktree, а `run_dir` лежит вне его, и без первого флага `acceptEdits` спросит
права на запись handoff, а без второго Claude спросит разрешения на `protoagent handoff` (§12).
Оба флага variadic, поэтому `cmd_suffix` ставит промпт **перед** args.

Окружение run-шага: `PROTOAGENT_RUN_DIR`, `PROTOAGENT_STEP`, `PROTOAGENT_ATTEMPT`,
`PROTOAGENT_TASK`, `PROTOAGENT_BRANCH`. Скрипт может написать `$PROTOAGENT_RUN_DIR/handoff-<step>.md`:
следующий шаг получит его как `{handoff}`.

### 3.3. Прогон на диске

`<проект>/.protoagent/runs/<run_id>/`. Единственный писатель — поток движка (§4).

```
run.json                 state (§5.2), "v": 1
task.md                  task text
handoff-<step>.md        written by an agent or a script
feedback-<step>-<n>.md   written by the engine on a loop: what failed + last 200 lines
```

`~/.protoagent/runs.json` — пути к `run.json` незавершённых прогонов. Его тоже пишет только
движок. Файл производный: если он потерян, прогоны находятся обходом проектов из `index.json`.

### 3.4. Шаги как задания

**Каждый** шаг agent и run — обычное задание с новым полем `run = <run_id>`:
- agent: `Role` (из `roles.json` или встроенная) → `assignment()`, плюс `run`, `worktree` и `branch` прогона;
- run: `agent = "sh"`, `prompt = <команда>`. Встроенный профиль `sh` (`launch = "sh -c"`,
  `detect.kind = "none"`) получает команду через `cmd_suffix`. Его вывод — обычный лог, его
  можно открыть в терминале. Бюджеты, группы процессов и reaper уже работают.

Задания с `run`:
- не подпадают под правило «одна живая сессия на роль»;
- не создают свой worktree и не удаляют его при удалении;
- не поднимаются `resume_on_start`: их поднимает движок.

---

## 4. Движок в демоне

```
conn thread: Handoff / RunStart / RunAction ──┐
Manager::notify (Stop, Wait) ─────────────────┤  bounded(256)
watcher thread: reg.wait_change → Changed ────┼──────────────▶ engine thread
                                              │                 │ next(run, event) (core, pure)
                                              │                 │ write run.json
                                              │                 └ execute Actions (outside locks)
```

- **Один поток движка** обрабатывает все прогоны. `run.json` пишет только он, поэтому своя
  блокировка не нужна. Задания он создаёт через `assignment_new` / `assignment_open`, которые
  сами берут `assign_lock` и `spawn_lock`.
- **Обработчик соединения не ждёт перехода.** `Handoff` делает `try_send` и сразу отвечает:
  у хука CLI есть 1 с (`cli/src/main.rs`). Очередь полна → ответ-ошибка. Handoff при этом не
  теряется: файл лежит на диске, и движок сверяет его при следующем `Stop` или `Changed`.
- **Таймеры:** `recv_timeout(до ближайшего дедлайна)`; дедлайны считаются из `run.json`
  (`since + timeout`, `created_at + max_minutes + held_secs`). Пауза и открытый gate «держат»
  часы прогона (`held_since`): при `Resume` / `Approve` / `Reject` / `Retry` / `Skip` время
  удержания прибавляется к `held_secs` и сдвигает `since` текущего шага.
- **Выходы сессий:** watcher-поток ждёт `reg.wait_change` и отправляет `Event::Changed`. Движок
  сверяет `status` и `exit_code` сессий своих прогонов. Поллинга нет.
- **Двухфазный старт шага:**
  1. `CreateStep`: `assignment_new(start = false)` → в `run.json` записывается `Starting { assignment }`;
  2. `OpenStep`: `assignment_open` → `Running`.

  После краха шаг в `Starting` снова получает `OpenStep`. Это идемпотентно: `ensure` под
  `spawn_lock` не поднимет второй процесс.
- **Восстановление:** поток движка стартует **после** `resume_on_start` (`server.rs`), читает
  `runs.json` и кладёт каждому прогону `Event::Recover` в очередь.

---

## 5. Контракт типов (замораживается задачей T1)

`crates/core/src/pipeline/` (`mod.rs`, `spec.rs`, `run.rs`, `next.rs`). Типы — общий
контракт: после T1 задачи T2–T12 опираются на них и друг от друга не зависят.

### 5.1. Спецификация

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pipeline {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default = "default_max_minutes")]
    pub max_minutes: u32,
    #[serde(rename = "step")]
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub id: String,
    #[serde(flatten)]
    pub kind: StepKind,
    /// minutes; None: the kind's default
    #[serde(default, with = "duration_opt")]
    pub timeout: Option<Duration>,
    #[serde(default)]
    pub on_fail: Option<String>,
    #[serde(default)]
    pub max_attempts: Option<u32>,
}

/// Exactly one of `role` / `agent` / `run` / `gate`; validated by `parse`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StepKind {
    Role { role: String },
    Agent {
        agent: String,
        #[serde(default)] args: Vec<String>,
        #[serde(default)] prompt: String,
        #[serde(default)] mem_max: String,
    },
    Run { run: String },
    Gate { gate: String },
}

/// Parses and validates: unique ids, one kind per step, `on_fail` names an earlier step,
/// `role` exists in `roles`, timeouts > 0. Fills defaults.
pub fn parse(toml: &str, roles: &[Role]) -> Result<Pipeline, SpecError>;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum SpecError { /* Toml(String), DuplicateId(String), NoKind(String), ManyKinds(String),
                        OnFailForward { step, target }, UnknownRole { step, role }, ... */ }
```

`untagged` плохо объясняет ошибки («data did not match any variant»). Поэтому `parse` сначала
читает `toml::Table` и проверяет, что задано ровно одно поле вида, с понятной ошибкой
`SpecError`, и только потом десериализует.

### 5.2. Прогон

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub v: u32,                       // 1
    pub id: String,
    pub pipeline: Pipeline,           // snapshot: editing the TOML does not touch a live run
    /// role ids resolved at start, so a later roles.json edit does not either
    pub roles: Vec<Role>,
    pub workdir: String,
    #[serde(default)] pub worktree: String,
    #[serde(default)] pub branch: String,
    pub state: RunState,
    pub cursor: usize,                // index into pipeline.steps
    pub steps: Vec<StepRun>,          // same length as pipeline.steps
    pub history: Vec<HistoryItem>,    // capped at 500
    pub created_at: String,
    #[serde(default)] pub now: String,          // the last Event::Now; next reads no clock
    #[serde(default)] pub held_secs: i64,       // time held (paused / at a gate) so far
    #[serde(default)] pub held_since: String,   // start of the current hold; empty: none
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState { Running, Paused, Done, Failed, Aborted }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepRun {
    /// returns into this step so far; checked against max_attempts
    pub attempt: u32,
    #[serde(flatten)]
    pub state: StepState,
    /// feedback for the session; sent as Input on the first idle && !waiting Session, then cleared
    #[serde(default)] pub pending_input: Option<String>,
    /// assignment of an earlier pass; a return resets the step to Pending, start reopens it
    #[serde(default)] pub prev_assignment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StepState {
    Pending,
    Starting { assignment: String },
    Running { assignment: String, since: String },
    Gate { since: String },
    Done { assignment: Option<String>, ended_at: String },
    Failed { assignment: Option<String>, reason: String },
}
```

### 5.3. События и действия

```rust
pub enum Event {
    Handoff { assignment: String },
    Blocked { assignment: String, reason: String },
    /// session state the engine read from the registry
    Session { assignment: String, alive: bool, idle: bool, waiting: bool, exit_code: Option<i32> },
    Approve, Reject { reason: String },
    Retry, Skip, Pause, Resume, Abort,
    Now(String),                     // RFC 3339; timeouts are decided against it
    Recover,
}

pub enum Action {
    CreateWorktree,
    CreateStep { step: usize, spec: NewAssignment },   // engine fills run, worktree, branch
    OpenStep { step: usize, assignment: String },
    Input { assignment: String, text: String },        // only when idle && !waiting
    Stop { assignment: String },
    WriteFeedback { step: usize, attempt: u32, from: String, reason: String },
    Notify(String),                                    // a line for the UI / needs-me
}

/// Pure: no IO, no clock. Same (run, event) → same result.
pub fn next(run: &Run, ev: &Event) -> (Run, Vec<Action>);
```

Действие возвращает результат через новое событие: например, `CreateStep` → движок вызывает
`assignment_new` → записывает id в `Starting` (это делает исполнитель, а не `next`) →
`OpenStep`. Ошибка действия становится `Event::Blocked`, и прогон уходит на паузу.

---

## 6. Протокол и CLI

Новые `Request` (старый демон их отвергает, клиенты показывают «обновите демон»). Ответы
идут как JSON `core::pipeline::Run`, протокол от `core` не зависит, как с `ProjectSnapshot`.

| Запрос | Ответ |
|---|---|
| `Pipelines { workdir }` | список конвейеров проекта с ошибками разбора |
| `RunStart { workdir, pipeline, task }` | `Run` |
| `Runs { workdir }` | `Vec<Run>` |
| `RunAction { workdir, run, verb, reason }` | `ok`; verb: `approve`, `reject`, `retry`, `skip`, `pause`, `resume`, `abort`; `reason` для `reject` (поле не `action`: это тег запроса) |
| `RunDelete { workdir, run }` | `ok`: стоп и удаление заданий шагов, worktree по правилам `remove_worktree`, папка |
| `Handoff { name, blocked: Option<String> }` | `ok` сразу (§4) |

`Assignment` получает `run: String` (`serde(default, skip_serializing_if)`): формат v1 читается
как прежде. В `NewAssignment` поле `run` не добавляется: шаги создаёт только движок, через
внутреннюю функцию.

CLI:
- `protoagent pipelines`;
- `protoagent run <pipeline> "<task>" | --task-file F`;
- `protoagent runs`;
- `protoagent run <approve|reject|retry|skip|pause|resume|abort|rm> <run>`;
- `protoagent handoff [--blocked "<reason>"]` (как `notify`: сессия из `PROTOAGENT_SESSION`,
  выход всегда 0, не дольше 1 с).

---

## 7. Доверие к конвейерам

Шаг `run` — произвольная команда из файла репозитория. Поэтому:
- команды выполняются только по явному `RunStart`;
- `RunStart` сравнивает текст TOML и подключённых `run`-скриптов из `.protoagent/steps/` с
  копией, которую человек подтвердил: `~/.protoagent/trusted/<sha of path>.json`. Хранится
  весь текст, не хеш: криптографического хеша в зависимостях нет, а побайтное сравнение
  нескольких КБ дешевле новой зависимости;
- не совпало → ошибка `ERR_UNTRUSTED`, команды перечислены в тексте ошибки. UI показывает их
  и по подтверждению отправляет `RunStart { trust: true }`. CLI — `--trust`.

---

## 8. UI

- Вкладка **Pipelines** проекта: список конвейеров (ошибки разбора видны), Run и поле задачи,
  подтверждение доверия.
- **Прогон в таблице сессий**: группа с полосой `plan ✓ → approve ✓ → code ⟳2 → lint ✗1 → …`.
  Клик по шагу открывает его задание.
- **Gate и пауза — в очереди needs-me**: вопрос, предпросмотр handoff, Approve / Reject (gate) или
  Retry / Skip / Abort (пауза).
- Инспектор прогона: handoff и feedback по шагам, история, ветка, PR (артефакты заданий шагов).

---

## 9. Задачи

Каждая задача — отдельная ветка и отдельный PR, проверка — `./scripts/ci.sh`. После T1
(контракт типов) остальные задачи друг от друга **не зависят**. Где задача использует то, чего
ещё нет, стоит заглушка, указанная в задаче.

```
T0 (spike) ─ no deps, findings may adjust §3.2

T1 types ──┬─ T2 parse/validate
           ├─ T3 next() automaton
           ├─ T6 engine ──────── (stubs: next = identity until T3)
           ├─ T8 UI           ── (fixtures: run.json samples from T1)
           └─ T11 retro metrics
T4 Assignment.run + sh profile ─ independent
T5 protocol + CLI ───────────── independent (daemon answers "not implemented" until T6)
T7 trust ───────────────────── independent
T9 handoff CLI ─────────────── part of T5
T10 e2e ─────────────────────── after T2–T6
```

### T0. Проверки на живом Claude (полдня, без кода в репозитории)

Проверить и записать результат в §12:
1. `--add-dir <dir вне worktree>` и `acceptEdits`: запись `handoff-x.md` проходит без
   вопроса о правах.
2. `protoagent handoff` при allowlist `Bash(protoagent handoff:*)` проходит без вопроса о
   правах. Если нет, договор шага рекомендует allowlist в args.
3. Промпт около 8 КБ (договор плюс шаблон) проходит через `sh -c '<…>'` и `claude` целиком.
4. `Input` + `\r` в `idle`-сессию Claude отправляет сообщение, а в `waiting` попадает в диалог
   (подтвердить, что ограничение `idle && !waiting` нужно).
5. `Stop` после прерывания по Esc: приходит или нет (влияет на `idle`).

**Готово:** §12 заполнен; если результаты требуют, правки §3.2 вносятся в этот файл.

### T1. Типы конвейера (контракт)

- `crates/core/src/pipeline/{mod,spec,run}.rs`: все типы §5.1–5.3 и `SpecError` (`thiserror`
  добавить в `core/Cargo.toml` как `workspace = true`, демон его уже использует). Также
  заглушки `parse` и `next`.

  Исключение из правил CLAUDE.md: заглушки — `unimplemented!("T2")` / `unimplemented!("T3")` с
  номером задачи. Тесты их не вызывают.
- `duration_opt`: `"20m"`, `"2h"`, `"90s"` ↔ `Duration`; сериализуется обратно в минимальную единицу.
- Фикстуры `crates/core/tests/fixtures/pipeline/`: `feature.toml`, `run-*.json` (по одному на
  каждый `StepState` и `RunState`). Ими пользуются T2, T3, T8.

**Тесты:** serde round-trip каждой фикстуры `run-*.json` (`from_str` → `to_string` →
`from_str` == исходное); `duration_opt` на граничных значениях; doctest на `Run` с минимальным
JSON.

**Готово:** типы публичны и документированы, фикстуры лежат в репозитории, `ci.sh` зелёный.

### T2. Разбор и валидация

- `spec.rs::parse(toml, roles)`: двухпроходный разбор (§5.1). Сначала `toml::Table` — проверка
  вида шага, id и ссылок `on_fail`/`role`; потом десериализация и дефолты (`max_attempts = 3`
  при `on_fail`, таймауты по виду шага).
- `pub fn list(workdir) -> Vec<(String, Result<Pipeline, SpecError>)>` — по
  `.protoagent/pipelines/*.toml`, по алфавиту.
- `pub fn resolve_roles(&Pipeline, &[Role]) -> Vec<Role>` — снимок ролей для `Run.roles`.

**Тесты:** по одному на каждый вариант `SpecError` (табличный тест: TOML → ожидаемая ошибка);
`feature.toml` из фикстур разбирается в ожидаемый `Pipeline`; роль по имени и по id;
`on_fail` на самого себя или вперёд — ошибка.

**Готово:** `parse` без `unimplemented!`; ошибки называют шаг и поле.

### T3. Автомат `next`

- `next.rs`: переходы §3.1 и §5.3; рендер промпта (§3.2) — `fn render_prompt(run, step) -> String`,
  договор шага — константа `STEP_CONTRACT`.
- Идемпотентность: `Handoff` / `Session` для задания, которое не является текущим `Running`
  шагом, — no-op без действий. Поэтому повтор события после краха безопасен.
- Возврат: `on_fail` → `WriteFeedback` + шаг назад. Шаги между целью и текущим сбрасываются в
  `Pending`, их прежнее задание запоминается в `prev_assignment`, и повторный старт открывает его
  (`OpenStep`), а не создаёт новое. Цель — agent с живой сессией → текст «check failed, read
  {feedback}» кладётся в `pending_input`; `next` отдаёт его `Input` на первом
  `Session { alive, idle, !waiting }` этого шага. Своей очереди у движка нет, крах её не теряет.
- Имя задания шага: `"{pipeline}·{run_id[..4]}: {step}"`.
- Время приходит только через `Event::Now`; `next` часы не читает.

**Тесты** (таблица «события → ожидаемые состояния и действия», без IO):
- линейный прогон agent → gate → run до `Done`;
- run-шаг упал 2 раза и прошёл на третий;
- `max_attempts` исчерпан → `Paused`, затем `Retry` → снова `Starting`;
- `Blocked` → `Paused`;
- `waiting` → прогон не трогается (человек отвечает в терминале);
- `Now` после дедлайна → `Stop` + провал шага;
- **повтор любого события дважды даёт тот же результат, что одно событие** — цикл по всем
  событиям таблицы;
- `Recover` в каждом `StepState` → корректное действие (`Starting` → `OpenStep`, `Running` → ничего).

**Готово:** `next` без `unimplemented!`, покрыт таблицей, ни одного вызова IO или часов
(проверяется ревью: в `next.rs` нет `std::fs`, `SystemTime`, `now_rfc3339`).

### T4. Задания шагов и профиль `sh`

- `Assignment.run: String` (`serde(default, skip_serializing_if = "String::is_empty")`).
- `Manager`: внутренняя `assignment_new_step(workdir, spec, run_id, worktree, branch)`, которая:
  - пропускает проверку «одной живой сессии на роль»;
  - не вызывает `add_worktree`;
  - пишет `run`, `worktree`, `branch`.

  Общая часть с `assignment_new` выносится, а не копируется.
- `assignment_delete`: при `!a.run.is_empty()` worktree не трогать.
- `resume_on_start`: задания с `run` пропускать (их поднимает движок).
- Встроенный профиль `sh` в `Profile::builtin`: `launch = "sh -c"`, `resume = ""`,
  `detect.kind = "none"`.
- `add_worktree` становится `pub(crate)`, его вызывает движок (T6).

**Тесты** (`daemon/tests/assignments.rs`, `roles.rs`):
- два задания одной роли с разными `run` живут одновременно;
- удаление задания с `run` оставляет worktree;
- задание `agent = "sh"`, `prompt = "exit 3"` → сессия выходит с `exit_code == 3`;
- `prompt` со спецсимволами (`'`, `$`, `;`) выполняется буквально (кавычки `shell_quote`);
- демон рестартует → задание с `run` не поднято, обычное поднято.

**Готово:** формат старых `assignments/*.json` читается (тест на фикстуре без поля `run`).

### T5. Протокол и CLI

- `protocol/src/lib.rs`: запросы §6 с doctest JSON-формы каждого, как у `Request::Stop`.
- `protocol/src/client.rs`: методы `pipelines`, `run_start`, `runs`, `run_action`,
  `run_delete`, `handoff`. Ответы — `serde_json::Value`, типизирует вызывающий через `core`.
- `daemon/src/server.rs`: маршрутизация в `Manager::pipelines` / `run_*` / `handoff`. До T6 эти
  методы возвращают ошибку `ERR_NOT_IMPLEMENTED` (новый код в `error_codes`, тест в
  `tests/error_codes.rs`).
- `cli/src/main.rs`: команды §6; `handoff` по образцу `notify` (поток плюс `recv_timeout(1s)`,
  выход 0).

**Тесты:** doctests протокола; `handoff` без `PROTOAGENT_SESSION` выходит 0 и ничего не
шлёт; `handoff` при мёртвом демоне выходит 0 не дольше чем за 1,5 с.

**Готово:** `protoagent run x "y"` против нового демона даёт понятную ошибку
«pipelines are not implemented in this daemon».

### T6. Движок в демоне

- `daemon/src/pipeline.rs`:
  - `Engine { tx: Sender<(String /*run path*/, Event)> }` в `Manager`;
  - поток `engine` (цикл `recv_timeout` → `next` → атомарная запись `run.json`
    через `paths::atomic_write` → исполнение `Action`);
  - поток `pipeline-watch` (`reg.wait_change` → `Event::Session` по сессиям прогонов).
- Исполнитель действий:
  - `CreateWorktree` → `add_worktree`;
  - `CreateStep` → `assignment_new_step` → запись `Starting` → `OpenStep`;
  - `Input` с проверкой `idle && !waiting` прямо перед отправкой;
  - `WriteFeedback`: хвост 200 строк лога задания через существующее чтение логов, ANSI вырезается
    `extract::strip_ansi`;
  - `Stop`;
  - `Notify` → `waiting_msg` задания шага, чтобы событие попало в needs-me без новой
    сущности в UI.
- `Manager::run_start` / `run_action` / `run_delete` / `runs` / `handoff`: проверка,
  `try_send`, ответ.
- `runs.json`: добавить при старте прогона, убрать при `Done`/`Failed`/`Aborted`/удалении.
- Запуск движка в `server::run` в потоке `resume_on_start`, **после** него; затем
  `Event::Recover` каждому прогону.
- Пока T3 не влит, `next` — `unimplemented!`, и тесты T6 используют тестовый `next`
  через `cfg(test)`-параметр движка: `Engine::with_next(fn)`. Это единственная точка
  расширения, и она нужна для тестов.

**Тесты** (`daemon/tests/pipeline.rs`; фейковые агенты — профили на `sh`, как в `waiting.rs`;
handoff — прямым `manager.handoff(..)`):
- прогон из двух run-шагов (`true`, `true`) доходит до `Done`, `run.json` и `runs.json` верны;
- agent-шаг: фейковый агент пишет `handoff-x.md` и шлёт `Handoff` → следующий шаг стартует
  ровно один раз, даже если `Handoff` отправлен дважды;
- `Abort` во время шага → ноль живых процессов прогона (как в `inv_kill9.rs`);
- `try_send` при полной очереди → ответ-ошибка, движок не заблокирован.

**Готово:** `cargo test -p protoagent-daemon` зелёный при T3 и при тестовом `next`.

### T7. Доверие

- `core/src/pipeline/trust.rs`:
  - `fn snapshot(workdir, name) -> Trusted` — текст TOML и файлов, на которые указывают
    `run`-шаги внутри `.protoagent/steps/`;
  - `trusted(home, &Trusted) -> bool`;
  - `trust(home, &Trusted)` — атомарная запись в `~/.protoagent/trusted/`; одна запись на
    конвейер, ключ — путь к TOML.
- `RunStart` без `trust` и с несовпадением → `ERR_UNTRUSTED` (новая константа рядом с
  `ERR_NOT_FOUND`).

**Тесты:** изменение скрипта в `steps/` снимает доверие; изменение файла вне `steps/` доверие
не снимает; повторное `trust` идемпотентно.

### T8. UI

- Вкладка Pipelines (`ui/src/views/`), группа прогона в таблице, полоса шагов, gate и пауза в
  needs-me, инспектор прогона; доверие — модалка со списком команд.
- Данные: `Runs` при загрузке проекта и при каждом обновлении watch. Новых потоков не нужно.
- До T5 и T6 UI разрабатывается на фикстурах `run-*.json` из T1 (`examples/` по образцу
  `crates/ui/examples/b4`).

**Тесты:** чистые функции вида (полоса шагов по `Run`, какие кнопки в needs-me) — unit-тесты
на фикстурах.

### T9. `protoagent handoff`

Входит в T5 (одна команда CLI). Вынесена отдельным пунктом, чтобы T0 мог проверять её
вручную на ветке T5.

### T10. Сквозной сценарий

После T2–T6: `daemon/tests/pipeline_e2e.rs` и ручной прогон с настоящим Claude.
- Тест: TOML `plan(фейк) → gate → code(фейк) → test(run: скрипт падает, пока нет файла FIXED) → done`.
  Фейковый code-агент на Input создаёт `FIXED`. Ожидание: test падает → feedback →
  Input в code → handoff → test проходит → `Done`.
- **Kill -9 демона** в состояниях `Starting`, `Running` и между `Handoff` и следующим шагом.
  После рестарта ровно один живой процесс на шаг, прогон дошёл до `Done`
  (образец — `inv_daemon_kill9.rs`).
- Вручную: `feature.toml` из §3.1 на этом репозитории, задача «добавь флаг `--json` к `runs`».

### T11. Метрики для ретро

- `core/src/pipeline/metrics.rs`: `fn aggregate(runs: &[Run]) -> Metrics`: попытки и
  длительность по шагам, причины провалов, паузы по `waiting`.
- Ретро как таковое — это agent-шаг в конвейере пользователя, отдельной функциональности не
  нужно. Защита от правки агентом `roles.json` и `pipelines/` — run-шаг
  `git diff --quiet -- .protoagent/` после ретро. Это пример в документации, а не код.
- Показ в инспекторе конвейера — после T8.

**Тесты:** на фикстурах T1.

Что считает `aggregate` (только из `run.json`, часов не читает):
- `states` — число прогонов по состоянию;
- `steps[id].attempts` / `max_attempts` — `StepRun.attempt + 1` для шагов, вышедших из `pending`;
- `steps[id].secs` — от `started`/`gate` до следующей записи истории шага
  (`handoff`, `exited`, `approved`, `rejected`, `failed`, `skipped`);
- `failures` — `detail` записей `failed`/`rejected`, с подсчётом; `steps[id].failures` — их число на шаг;
- `pauses` / `paused_secs` — записи `paused` и время до `resumed`/`aborted`
  (открытая пауза — до `Run.now`).

Пример ретро-шага с защитой `.protoagent/`:

```toml
[[step]]
id = "retro"
agent = "claude"
prompt = "Прочитай метрики прогонов и предложи улучшения конвейера в {handoff}. Не правь .protoagent/."

[[step]]
id = "retro-guard"
# падает, если агент тронул roles.json, pipelines/ или что-то ещё в .protoagent/
run = "git diff --quiet -- .protoagent/ && test -z \"$(git ls-files --others --exclude-standard -- .protoagent/)\""
```

---

## 10. Риски

| Риск | Митигация |
|---|---|
| Агент говорит «готово», а сделал не то | run-шаги проверки, решает exit code; gate |
| Бесконечный цикл | `max_attempts` (по умолчанию 3), `timeout` шага, `max_minutes` прогона |
| Handoff потерян (очередь полна, крах) | файл на диске сверяется по `Stop` и `Changed`; `Recover` |
| Двойной старт шага | двухфазный `Starting`; `next` игнорирует события не текущего шага; `ensure` под `spawn_lock` |
| Ввод попал в диалог прав | `Input` только при `idle && !waiting`, проверка прямо перед отправкой |
| Чужой репозиторий с командами | подтверждённая копия текста (§7) |
| Путь от агента | у `handoff` нет путей, движок знает их сам |
| Reaper забирает код выхода | команд в обход сессий нет: run-шаг — задание и сессия |
| Хук дольше 1 с | `Handoff` — `try_send`, переход в потоке движка |

## 11. Открытые вопросы

1. opencode в agent-шаге: старт без промпта и первое сообщение через `Input` после старта. Делать в v1?
2. Результат прогона — PR, который открывает шаг конвейера (как в примере), или ветка?
3. Место прогонов: `.protoagent/runs/` в проекте (как задания). `init` не добавляет
   `.protoagent/` в `.gitignore` — добавлять?

## 12. Результаты T0

Проверено 2026-11-06 на Claude Code 2.1.310 (macOS), `--model haiku`. Пункты 1–3 и 6 проверены
через `claude -p`: там вопрос о правах становится отказом. Пункты 4–5 проверены в интерактивной
сессии в PTY, ввод шёл как у `Action::Input` (текст, затем отдельно `\r`), события снимались
хуками `Stop` / `Notification` / `UserPromptSubmit`. У каждой проверки прав был контрольный прогон.

| # | Проверка | Результат |
|---|---|---|
| 1 | `--add-dir <run_dir>` + `acceptEdits`, запись `handoff-x.md` вне worktree | **Да**, без вопроса. Контроль без `--add-dir`: запись отклонена. |
| 2 | `protoagent handoff` при `--allowedTools 'Bash(protoagent handoff:*)'` | **Да**, без вопроса. Контроль без allowlist: «This command requires approval». Allowlist добавлен в args agent-шага (§3.2). |
| 3 | Промпт 7,8 КБ (`'`, `"`, `$`, `` ` ``, `\`, `;`, `&&`, переводы строк) через `sh -c` в кавычках `shell_quote` | **Да**: argv совпадает побайтово (`cmp`), Claude видит маркеры в начале и в конце. |
| 4 | `Input` + `\r` в `idle`-сессию / в `waiting` (диалог прав) | `idle`: уходит сообщение (`UserPromptSubmit`, затем `Stop`). `waiting`: текст теряется, а `\r` **выбирает подсвеченный «1. Yes» и одобряет команду**. Ограничение `idle && !waiting` обязательно. |
| 5 | `Stop` после прерывания по Esc | **Не приходит** (12 с после Esc только `UserPromptSubmit`). Сессия остаётся не `idle` до следующего хода, и `pending_input` ждёт. Это безопасная сторона: Esc нажимает человек у терминала, его следующий ход закончится `Stop`. |
| 6 | `--add-dir` перед позиционным промптом | **Ошибка подтвердилась**: `claude -p --add-dir /r 'prompt'` → «Input must be provided…», промпт ушёл в каталоги. С промптом перед args всё работает. Исправлено в `Assignment::cmd_suffix`: промпт идёт перед args во всех сессиях. До исправления каждый agent-шаг конвейера стартовал без промпта. |

Попутно: диалог доверия к новой папке по умолчанию стоит на «No, exit», и `\r` закрывает Claude.
Если Claude спросит о доверии к worktree прогона, агент-шаг встанет на этом диалоге (не проверялось:
наследует ли worktree доверие репозитория).
