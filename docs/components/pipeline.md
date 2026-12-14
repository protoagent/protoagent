# Конвейеры (pipelines)

Версия: 0.3 (2026-11-07) · Статус: движок влит (трекер #180); что не доделано — §9
Связи: [`../FACTORY.md`](../FACTORY.md) (§3.1 что есть, §4 разрывы G1–G19, §7 задачи A1–A10),
[`verification.md`](verification.md) (`requires`, `verdict`, задачи V1–V6),
[`orchestration.md`](orchestration.md) (§6.1 `ctl.sock` сессии и песочница: O1, O1b, O2).

**Изменения против 0.2:**
- документ описывает код, а не план; задачи T0–T11 сведены в таблицу (§9);
- `Handoff` — durable ack после записи `run.json`, а не `try_send` с немедленным ответом (§4);
- движок просыпается раз в 1 с, канал — `std::sync::mpsc::sync_channel` (§4);
- `Notify` — строка в логе демона; needs-me читает прогоны из снимка проекта (§4, §8; #177);
- сверки файла handoff на `Stop`, окружения run-шага и обхода проектов для восстановления `runs.json` в коде нет: отмечены
  как разрывы со ссылками на задачи A (§9);
- правило: run-шаги идемпотентны (§3.4, G8);
- поля `requires` и `verdict` — план (§3.1, verification.md).

---

## 1. Цель

Собирать в проекте **любой конвейер** из шагов: агент, команда или скрипт, решение человека.
Следующий шаг стартует сам, а человек вмешивается там, где нужен. Каждый шаг — живая сессия:
её видно во встроенном терминале, в неё можно войти, и она переживает рестарт демона.

**Не цели v1:**
- параллельные шаги (DAG);
- условия и выражения в TOML;
- библиотека шагов между проектами;
- автодеплой; автомёрж — не функция движка: его делает конвейер `pr-merge` (FACTORY §5.3);
- редактор конвейеров в UI;
- учёт стоимости;
- шаги на других нодах fleet;
- opencode в шаге `agent` (§11).

---

## 2. Карта кода

| Что | Где |
|---|---|
| Спецификация, разбор, `list`, `resolve_roles`, `duration_opt` | `core/src/pipeline/spec.rs` |
| `Run`, `StepRun`, `StepState`, `HistoryItem` | `core/src/pipeline/run.rs` |
| `Event`, `Action` | `core/src/pipeline/mod.rs` |
| Автомат `next`, `render_prompt`, `STEP_CONTRACT`, `HANDOFF_ALLOW` | `core/src/pipeline/next.rs` |
| Доверие | `core/src/pipeline/trust.rs` |
| Метрики ретро `aggregate` | `core/src/pipeline/metrics.rs` |
| Запросы, поток движка, watcher | `daemon/src/pipelines.rs` |
| Задания шагов (`assignment_new_step`), профиль `sh` | `daemon/src/assignments.rs`, `core/src/profiles.rs` |
| Протокол, CLI | `protocol/src/lib.rs`, `cli/src/main.rs` |
| UI: граф, экран прогона, needs-me | `ui/src/pipeline_view.rs`, `ui/src/views/run.rs`, `ui/src/app/runs.rs`, `ui/src/views/queue.rs` |
| Тесты | `core/tests/fixtures/pipeline/`, `core/tests/pipeline_metrics.rs`, `daemon/tests/pipeline.rs` |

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
gate = "Approve the plan?"          # gate step: a question to the human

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
| `role` | agent | роль из `roles.json` по id или имени; снимок ролей берётся при старте прогона |
| `agent`, `args`, `prompt`, `mem_max` | agent | встроенная роль, те же поля, что у `Role` |
| `run` | run | команда для `sh -c` в worktree прогона |
| `gate` | gate | текст вопроса человеку |
| `timeout` | agent, run | `"90s"`, `"20m"`, `"2h"`, больше 0; по умолчанию agent 120m, run 30m |
| `on_fail` | agent, run, gate | id **более раннего** шага, куда вернуться |
| `max_attempts` | с `on_fail` | сколько раз можно вернуться в цель `on_fail` (счётчик `attempt` цели), по умолчанию 3 |

**План (verification.md P2, P3; задачи V1, V3, V4), в коде нет:**
- `requires = ["gate", "review"]` — шаг стартует, только если перечисленные более ранние шаги
  завершены и их результат не устарел; ссылка вперёд — ошибка `BadRequires`; `Skip` человеком
  засчитывается;
- `verdict = true` — только у agent-шага: шаг закрывается `protoagent handoff --verdict ok|reject
  --finding "…"`, `handoff` без вердикта — провал `no verdict`. Вердикт приходит через `ctl.sock`
  шага (orchestration.md §6.1), поэтому V4 ждёт A2 и A5.

**Что считается провалом шага:**
- agent: `protoagent handoff --blocked`, выход сессии без handoff, `timeout`;
- run: ненулевой exit code, выход без кода, `timeout`;
- gate: Reject;
- любой шаг: ошибка действия движка (`CreateStep`, `OpenStep`, …) становится `Event::Blocked`.

Провал при `on_fail` возвращает прогон назад (attempt цели + 1). Без `on_fail`, или когда
`max_attempts` исчерпан, прогон встаёт на **паузу** (а не падает): человек выбирает retry, skip или
abort. Превышение `max_minutes` (плюс время удержания, §4) — прогон `Failed`, текущий шаг
останавливается.

### 3.2. Подстановки и окружение

Промпт agent-шага — шаблон. Подставляются **пути**, а не содержимое файлов:

| Подстановка | Значение |
|---|---|
| `{task}` | `<run_dir>/task.md` |
| `{handoff}` | `<run_dir>/handoff-<step>.md` ближайшего более раннего `Done`-шага с сессией (gate пропускается) или `""`. Если это run-шаг, файла может не быть (G3 → A1) |
| `{feedback}` | `<run_dir>/feedback-<step>-<attempt>.md` при `attempt > 0`, иначе `""` |
| `{run_dir}` | `<workdir>/.protoagent/runs/<run_id>` |

К промпту дописывается **договор шага** (`STEP_CONTRACT`):
> When the step is complete, write a summary for the next step to `<run_dir>/handoff-<step>.md`
> and run `protoagent handoff`. If you cannot complete it, run
> `protoagent handoff --blocked "<reason>"`.

Агентам с `AgentCaps::user_prompt` (Claude и `agy`) рендерится промпт шага и добавляется
`--add-dir <run_dir>` (`pipeline_add_dir`), а для Claude ещё `--allowedTools 'Bash(protoagent handoff:*)'`
(`pipeline_allowed_tools`): агент работает в worktree, а `run_dir` лежит вне его; без `--add-dir`
режим `acceptEdits` / `accept-edits` спросит права на запись handoff, а для `agy` в ролях/шагах
конвейера нужен `--mode auto` или `--dangerously-skip-permissions` для запуска `protoagent handoff`.
Оба флага variadic, поэтому `cmd_suffix` ставит промпт **перед** args (для `agy` — `-i` или `-p`
в headless-шаге). Другим агентам (opencode) промпт и договор не рендерятся (§11, вопрос 1).

**Окружение run-шага — план (G2 → A1, V5), в коде нет:** `PROTOAGENT_RUN_DIR`, `PROTOAGENT_STEP`,
`PROTOAGENT_ATTEMPT`, `PROTOAGENT_TASK`, `PROTOAGENT_BRANCH`, ставятся в `manager/spawn.rs` по
`Assignment.step` (решение #175). Пока их нет, скрипт не знает папку прогона: не прочтёт
`task.md` и feedback (G4) и не напишет свой handoff.

### 3.3. Прогон на диске

`<проект>/.protoagent/runs/<run_id>/` (в `.gitignore` проекта, его пишет `store.rs`). Единственный
писатель `run.json` — поток движка (§4); `RunStart` пишет первый `run.json` до того, как движок
узнал путь.

```
run.json                 state (§5), "v": 1
task.md                  task text
handoff-<step>.md        written by an agent (a script once A1 lands)
feedback-<step>-<n>.md   written by the engine on a loop: what failed + last 200 lines
```

`~/.protoagent/runs.json` — пути к `run.json` незавершённых прогонов, пишет только движок; прогон
уходит из него на `Done` / `Failed` / `Aborted` и при удалении. Если файл потерян, незавершённые
прогоны после рестарта **не поднимаются**: обхода проектов нет (`pipelines.rs::recover`).

### 3.4. Шаги как задания

**Каждый** шаг agent и run — обычное задание с полем `run = <run_id>`:
- agent: `Role` (из снимка ролей или встроенная) → `assignment()`, плюс `run`, `worktree` и
  `branch` прогона;
- run: `agent = "sh"`, `prompt = <команда>`. Встроенный профиль `sh` (`launch = "sh -c"`,
  `resume = ""`, `detect.kind = "none"`) получает команду через `cmd_suffix`; человеку для своих
  сессий он не предлагается. Вывод — обычный лог, его можно открыть в терминале. Бюджеты, группы
  процессов и reaper работают как у любой сессии.

Имя задания шага: `"{pipeline}·{run_id[..4]}: {step}"`.

Задания с `run`:
- не подпадают под правило «одна живая сессия на роль»;
- не создают свой worktree и не удаляют его при удалении;
- не поднимаются `resume_on_start`: их поднимает движок (§4).

**Run-шаги идемпотентны (G8).** После краха демона run-шаг выполняется заново с нуля: у `sh` нет
resume. Команда или скрипт run-шага обязаны выдерживать повтор: `gh pr view || gh pr create`,
повторный push безопасен, деплой сверяет версию. Кодом это не закрывается; так написаны
`steps/*.sh` фабрики (`pr.sh`, FACTORY §5.2).

### 3.5. Headless-шаги

`headless = true` у шага `agent`/`role` агента с `AgentCaps::headless` (Claude и `agy`): движок ставит
`spec.headless = true` у задания шага — демон запускает процесс через `PtyChild::spawn_pipes` с
`AgentKind::headless_interactive_args` (у Claude — `-p --input-format stream-json --output-format
stream-json --verbose --replay-user-messages --include-partial-messages --permission-prompt-tool stdio`,
у `agy` — `--input-format stream-json --output-format stream-json`), отправляет промпт в stdin и
пишет NDJSON в лог сессии. Бюджеты, reaper и правила завершения (handoff — `Done`, выход без
handoff — провал, timeout) те же, что у обычного шага. `parse` отклоняет флаг у неподдерживаемых
агентов и у `run`/`gate`.

- **Согласие.** Включено по умолчанию (`prefs.headless_steps = true`, можно отключить в Settings);
  согласие `RunStart { headless }` пишется в `Run.headless` и переживает рестарт демона; без него
  шаг идёт в терминале, как обычный.
- **Разрешения и UI.** Вопросы `can_use_tool` перехватывает `HeadlessStreamScanner` и кладёт в
  `Session::asks` → очередь внимания (`needs_me` / peek) и `feed_pane`, где оператор отвечает
  кнопками, а открытие сессии шага показывает полную headless-ленту. Для автономных шагов без
  участия человека роли по-прежнему можно дать `--permission-mode acceptEdits` или `dontAsk` с
  явным `--allowedTools` (`research/context-permissions.md`).
- **Итог шага.** `step_result` читает последнее событие `result` из хвоста лога (стоимость,
  ходы, длительность, `is_error`, число `permission_denials`); `step_results` собирает их для
  headless-шагов показанных прогонов, снимок проекта несёт `step_results` по id задания. Итог
  считается при чтении, а не пишется в `run.json`: `result` приходит после `handoff`, а писатель
  `run.json` — только движок. Экран прогона дописывает итог к последнему `handoff`/`failed`
  шага в History: `handoff · $0.0054 · 7 turns · 1 denied`.

Проверено экспериментом (Haiku, конвейер из одного шага): 15 с от старта до `done`, $0.005;
провал без handoff ставит прогон на паузу; составная команда с неразрешённой частью отклонена.

---

## 4. Движок в демоне

```
conn thread: Event (RunStart→Recover, RunAction) ──┐
conn thread: Durable(Handoff, ack) ────────────────┤
conn thread: Delete(reply) ────────────────────────┤  bounded(256)
pipeline-watch: reg.wait_change → Wake ────────────┼────────────────────▶ engine thread
                                                   │                       │ next(run, event) (core, pure)
worker completions (Done, internal) ───────────────┼───────────────────────▶ write run.json if changed
1 s select timeout ────────────────────────────────┘                       ├─ inline: Notify, Input, WriteFeedback
                                                                           ├─ step pool (4): CreateWorktree, CreateStep, OpenStep
                                                                           └─ cleanup pool (2): Stop, Delete
```

- **Один поток движка — единственный писатель `run.json` и `runs.json`**, своя блокировка для них
  не нужна. Блокирующие действия вынесены в два ленивых пула воркеров с ограниченными очередями
  (`bounded(256)`): `engine-step-*` (4 потока: `CreateWorktree`, `CreateStep`, `OpenStep`) и
  `engine-clean-*` (2 потока: `Stop`, `Delete`). Воркеры не пишут `run.json` — они возвращают
  результат движку по внутреннему каналу `Done`, так что медленный `git worktree add`, `Stop`
  (до 5–13 с) или `RunDelete` одного прогона не блокируют тики и `handoff` других прогонов.
  Задания создаются через `assignment_new_step` / `assignment_open`, которые сами берут
  `assign_lock` и `spawn_lock`. Внешняя очередь создаётся в `Manager::new`, поэтому запросы,
  пришедшие до старта потока, ждут в ней.
- **Сериализация внутри прогона:** для одного `run.json` одновременно исполняется не более одного
  шагового действия (`in_flight`); последующие действия цепочки (`CreateWorktree` → `CreateStep` →
  `OpenStep`) и отложенный `RunDelete` ждут его завершения, а дубликаты (`Recover`) отбрасываются.
  Если прогон был прерван (`Abort`) или шаг пропущен пока шёл `OpenStep`, движок сразу отправляет
  `Stop` открытой сессии по приходу `Done::StepOpened`.
- **Очередь полна** → `try_send` возвращает ошибку «pipeline engine is busy» (тест
  `inv_pipeline_queue_flood`). Watcher при полной очереди пробуждение пропускает: движок и так
  посмотрит на сессии.
- **Ответы:** `RunStart` и `RunAction` — сразу после постановки в очередь. `RunDelete` ждёт
  результата до 120 с. **`Handoff` — durable ack:** демон отвечает, когда новый `run.json` записан,
  но до исполнения действий, и ждёт до 30 с. Подтверждённый handoff переживает `kill -9`. CLI
  `handoff` ждёт ответа 1 с и всегда выходит с кодом 0: медленный ответ или ошибку агент не видит
  (G6 → A2).
- **Пробуждения:** сообщение, изменение реестра (`Wake` от `pipeline-watch`) или тик 1 с. На
  каждом пробуждении `tick()` отдаёт каждому активному прогону `Event::Now` и `Event::Session`
  текущего `Running`-шага (`alive`, `idle`, `waiting`, `exit_code`). Запись на диск — только если
  изменилось что-то кроме `now`.
- **Таймеры** решает `next` по `Run.now`: шаг — `since + timeout`, прогон —
  `created_at + max_minutes + held_secs`. Пауза и открытый gate «держат» часы (`held_since`); при
  `Resume` / `Approve` / `Reject` / `Retry` / `Skip` время удержания прибавляется к `held_secs` и
  сдвигает `since` текущего шага. Время, пока сессия `waiting`, в `timeout` шага идёт (G7 → A6).
- **Двухфазный старт шага:** `CreateStep` → `assignment_new_step` → исполнитель пишет
  `Starting { assignment }` → `OpenStep` → `assignment_open` → `Running`. Повторно открываемое
  задание (возврат, `Retry`) переводит в `Starting` сам `next`. `OpenStep` исполняется, только если
  шаг всё ещё `Starting` с тем же заданием. Крах между файлом задания и `Starting` оставляет лишнее
  задание (G17 → A7).
- **Завершение agent-шага** — только событием `Handoff` (или `Blocked`). Сверки
  `handoff-<step>.md` на `Stop` нет: агент, забывший `protoagent handoff`, держит шаг до таймаута
  (G5 → A2). Выход сессии agent-шага без handoff — провал.
- **`Input`** (feedback при возврате) `next` выпускает только на `Session { alive, idle, !waiting }`;
  исполнитель перепроверяет `idle && !waiting` прямо перед отправкой, иначе возвращает текст в
  `pending_input`.
- **`Notify`** — только строка в логе демона. Needs-me берёт gate и паузу не отсюда, а из
  прогонов в снимке проекта (§8); отметка внимания на уровне ноды — план O4
  (`orchestration.md` §7.1, #343).
- **Восстановление:** поток движка стартует **после** `resume_on_start` (`server.rs`), читает
  `runs.json`, заново открывает `Running`-шаги, чья сессия остановлена крахом (`Stopped`, код −1),
  и отдаёт каждому прогону `Event::Recover`. Прогон стартует тем же `Recover` сразу после
  `RunStart`.
- **Сессии шагов** движок останавливает только у текущего шага: при `Abort`, `Skip` и таймауте.
  Сессии завершённых шагов живут (нужны для возвратов) и после конца прогона (G9 → A3).

---

## 5. Типы (`core::pipeline`)

Источник правды — код: `spec.rs`, `run.rs`, `mod.rs`. Здесь — то, что нужно, чтобы читать
`run.json`.

- `Pipeline { name, description, worktree, max_minutes, steps }`, `Step { id, kind, timeout,
  on_fail, max_attempts }`, `StepKind::{Role, Agent, Run, Gate}` (`untagged`).
- `parse(toml, roles)` — два прохода: сначала `toml::Table` (ошибки называют шаг и поле), потом
  serde и дефолты. `SpecError`: `Toml`, `NoSteps`, `BadId`, `DuplicateId`, `NoKind`, `ManyKinds`,
  `OnFailForward`, `UnknownRole`, `BadTimeout`.
- `Run { v: 1, id, pipeline (снимок), roles (снимок), workdir, worktree, branch, state, cursor,
  steps, history (≤ 500), created_at, now, held_secs, held_since }`.
- `RunState`: `running`, `paused`, `done`, `failed`, `aborted`.
- `StepRun { attempt, state, pending_input, prev_assignment }`; `StepState` (тег `state`):
  `pending`, `starting`, `running`, `gate`, `done`, `failed`.
- `HistoryItem { at, step, attempt, event, detail }`; события: `started`, `handoff`, `exited`,
  `failed`, `gate`, `approved`, `rejected`, `returned`, `retry`, `skipped`, `paused`, `resumed`,
  `aborted`, `done`.
- `Event`: `Handoff`, `Blocked`, `Session`, `Approve`, `Reject`, `Retry`, `Skip`, `Pause`, `Resume`,
  `Abort`, `Now`, `Recover`. `Action`: `CreateWorktree`, `CreateStep`, `OpenStep`, `Input`, `Stop`,
  `WriteFeedback`, `Notify`.
- `next(&Run, &Event) -> (Run, Vec<Action>)` — чистая функция: без IO и часов. Событие не для
  текущего шага — no-op; повтор события даёт тот же результат, что одно событие.

Возврат по `on_fail`: `WriteFeedback`, шаги между целью и текущим сбрасываются в `Pending`, их
задание запоминается в `prev_assignment`, и повторный старт открывает его, а не создаёт новое.
Цель — agent-шаг → текст «Step `x` failed … Read feedback, fix it, then run `protoagent handoff`»
кладётся в `pending_input`.

---

## 6. Протокол и CLI

Ответы — JSON `core::pipeline::Run`; протокол от `core` не зависит, как с `ProjectSnapshot`.

| Запрос | Ответ |
|---|---|
| `Pipelines { workdir }` | список конвейеров проекта с ошибками разбора |
| `RunStart { workdir, pipeline, task, trust, headless? }` | `Run`; без доверия — `ERR_UNTRUSTED` (§7); `headless` — согласие на headless-шаги (§3.5) |
| `Runs { workdir }` | `Vec<Run>` (CLI; UI берёт прогоны из снимка проекта) |
| `RunAction { workdir, run, verb, reason }` | `ok`; verb: `approve`, `reject`, `retry`, `skip`, `pause`, `resume`, `abort`; `reason` для `reject` |
| `RunDelete { workdir, run }` | `ok`: удаление заданий шагов (и `prev_assignment`), worktree по правилам `remove_worktree`, папки |
| `Handoff { name, blocked }` | `ok` после записи `run.json` (§4) |

`Assignment.run: String` (`serde(default, skip_serializing_if)`); в `NewAssignment` поля нет: шаги
создаёт только движок.

CLI:
- `protoagent pipelines`;
- `protoagent run <pipeline> "<task>" | --task-file F [--trust]`;
- `protoagent runs`;
- `protoagent run <approve|reject|retry|skip|pause|resume|abort|rm> <run>`;
- `protoagent handoff [--blocked "<reason>"]` — сессия из `PROTOAGENT_SESSION`, выход всегда 0,
  ожидание 1 с.

Любой клиент сокета, в том числе сессия шага, может выполнить `run approve` своего gate или
`run … --trust`: сокет не различает человека и агента (G10 → A5 = orchestration.md §6.1).

---

## 7. Доверие к конвейерам

Шаг `run` — произвольная команда из файла репозитория. Поэтому:
- команды выполняются только по явному `RunStart`;
- `RunStart` сравнивает текст TOML и `.protoagent/steps/`-скриптов, упомянутых в `run`, с копией,
  которую человек подтвердил: `~/.protoagent/trusted/<FNV-1a пути TOML>.json`. Хранится весь текст,
  сравнение побайтное;
- не совпало → `ERR_UNTRUSTED`, команды и скрипты перечислены в тексте ошибки. UI показывает их в
  модалке и по подтверждению шлёт `RunStart { trust: true }`; CLI — `--trust`.

Не входят в снимок: проектные профили `.protoagent/agents.d` (могут задать произвольный `launch`) и
args ролей из `roles.json` (G11 → A4).

---

## 8. UI

Сделано по макету `docs/ui/mockup/pipeline.html` (#177, U1–U6):
- прогоны и конвейеры приходят в `ProjectSnapshot`, отдельного запроса `Runs` UI не делает;
- вкладка **Pipelines**: список с ошибками разбора, превью графа, запуск с задачей, модалка
  доверия;
- **экран прогона**: граф шагов (узлы — виджеты в `row!`, рёбра и дуги возвратов — canvas под
  ними), панель шага, действия `RunAction`;
- прогон — **одна строка** в таблице сессий;
- **needs-me из двух источников**: сессии и прогоны (`RunState::Paused` или текущий `Gate`) с
  кнопками Approve / Reject или Retry / Skip / Abort;
- без анимации: перерисовка, только когда прогон изменился.

Показа метрик `aggregate` в UI нет. Итог headless-шага (§3.5) — в History экрана прогона.

---

## 9. Статус и что осталось

Задачи v0.2 (трекер #180):

| T | Что | Issue → PR | Статус |
|---|---|---|---|
| T0 | проверки на живом Claude | #169 | результаты в §12; доверие к папке worktree → A8 |
| T1 | типы и фикстуры | #170 → #184 | влито |
| T2 | разбор и валидация | #171 → #186 | влито |
| T3 | автомат `next` (+ удержание часов, `pending_input`, повтор задания) | #172, #190 → #187, #199 | влито |
| T4 | задания шагов, профиль `sh` | #173, #191 → #188, #202 | влито |
| T5, T9 | протокол, CLI, `handoff` | #174 → #189 | влито; `ERR_NOT_IMPLEMENTED` не понадобился |
| T6 | движок | #175 → #204 | влито; окружение шага → A1, сирота в `CreateStep` → A7 |
| T7 | доверие | #176 → #200, #204 | влито; снимок неполон → A4 |
| T8 | UI | #177 (U1–U6) → #205, #207–#211 | влито; метрик в UI нет |
| T10 | e2e и `kill -9` | #178 → #206 | влито (`daemon/tests/pipeline.rs`) |
| T11 | метрики ретро | #179 → #201 | влито; потребитель — только тесты |

Разрывы кода (подробно — FACTORY §4, задачи — FACTORY §7):

| G | Что | Задача |
|---|---|---|
| G2, G3, G4 | нет окружения run-шага; `{handoff}` может указывать на несуществующий файл; run-шаг не получает feedback | A1 (verification.md V5) |
| G5, G6 | нет сверки handoff-файла; CLI молчит о сбое handoff | A2 |
| G9 | сессии завершённых шагов и прогона не останавливаются | A3 |
| G11 | доверие не покрывает `agents.d` и args ролей | A4 |
| G10, G18 | сокет не различает человека и агента; агент наследует секреты окружения | A5 = orchestration.md §6.1 (O1, O1b, O2) |
| G7 | `waiting` съедает `timeout` шага | A6 |
| G17 | лишнее задание после краха в `CreateStep` | A7 |
| G13 | диалог доверия Claude к папке worktree | A8 |
| G12 | два прогона в одном checkout без worktree | A10 |
| G8 | повтор run-шага после краха | правило §3.4, кодом не закрывается |

Новые поля шага `requires`, `verdict` и метрики вердиктов — verification.md V1–V6.

**Ретро** — agent-шаг в конвейере пользователя, отдельной функциональности нет. `aggregate(runs)`
считает только по `run.json`, часов не читает: `states` по состоянию; `steps[id].attempts` /
`max_attempts`; `steps[id].secs` от `started`/`gate` до следующей записи шага; `failures` —
`detail` записей `failed` с подсчётом (отклонённый gate пишет `rejected` и `failed` — считается один раз); `pauses` / `paused_secs`. Защита от правки
агентом `.protoagent/` — run-шаг после ретро:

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
| Агент говорит «готово», а сделал не то | run-шаги проверки, решает exit code; gate; позже `requires` и `verdict` (verification.md) |
| Бесконечный цикл | `max_attempts` (по умолчанию 3), `timeout` шага, `max_minutes` прогона |
| Handoff потерян (крах) | durable ack: ответ после записи `run.json`; `Recover` |
| Handoff не дошёл (очередь полна, агент забыл вызвать) | **открыто**: CLI выходит 0 молча, сверки файла нет — шаг висит до таймаута (G5, G6 → A2) |
| Двойной старт шага | двухфазный `Starting`; `next` игнорирует события не текущего шага; `ensure` под `spawn_lock` |
| Двойной побочный эффект run-шага после краха | правило «run-шаги идемпотентны» (§3.4, G8) |
| Ввод попал в диалог прав | `Input` только при `idle && !waiting`, проверка прямо перед отправкой |
| Чужой репозиторий с командами | подтверждённая копия текста (§7); дыра через `agents.d` и роли — A4 |
| Агент сам одобряет свой gate | **открыто**: сокет не различает клиента (G10 → A5) |
| Путь от агента | у `handoff` нет путей, движок знает их сам |
| Reaper забирает код выхода | команд в обход сессий нет: run-шаг — задание и сессия |
| Процессы копятся | **открыто**: сессии завершённых шагов живут (G9 → A3) |

## 11. Открытые вопросы

1. opencode в agent-шаге: сейчас не-Claude агенту промпт и договор шага не передаются. Старт без
   промпта и первое сообщение через `Input` после старта — делать в v1?
2. Результат прогона — PR, который открывает шаг конвейера (как в примере), или ветка?

Закрыт: `.protoagent/runs/` не попадает в git — `store.rs` пишет `.protoagent/.gitignore` с `/runs/`.

## 12. Результаты T0

Проверено 2026-11-06 на Claude Code 2.1.310 (macOS), `--model haiku`. Пункты 1–3 и 6 — через
`claude -p` (там вопрос о правах становится отказом), 4–5 — в интерактивной сессии в PTY, ввод как
у `Action::Input` (текст, затем отдельно `\r`), события снимались хуками `Stop` / `Notification` /
`UserPromptSubmit`. У каждой проверки прав был контрольный прогон.

| # | Проверка | Результат |
|---|---|---|
| 1 | `--add-dir <run_dir>` + `acceptEdits`, запись `handoff-x.md` вне worktree | **Да**, без вопроса. Контроль без `--add-dir`: запись отклонена. |
| 2 | `protoagent handoff` при `--allowedTools 'Bash(protoagent handoff:*)'` | **Да**, без вопроса. Контроль без allowlist: «This command requires approval». Allowlist добавлен в args agent-шага (§3.2). |
| 3 | Промпт 7,8 КБ (`'`, `"`, `$`, `` ` ``, `\`, `;`, `&&`, переводы строк) через `sh -c` в кавычках `shell_quote` | **Да**: argv совпадает побайтово (`cmp`), Claude видит маркеры в начале и в конце. |
| 4 | `Input` + `\r` в `idle`-сессию / в `waiting` (диалог прав) | `idle`: уходит сообщение (`UserPromptSubmit`, затем `Stop`). `waiting`: текст теряется, а `\r` **выбирает подсвеченный «1. Yes» и одобряет команду**. Ограничение `idle && !waiting` обязательно. |
| 5 | `Stop` после прерывания по Esc | **Не приходит** (12 с после Esc только `UserPromptSubmit`). Сессия остаётся не `idle` до следующего хода, и `pending_input` ждёт. Это безопасная сторона: Esc нажимает человек у терминала, его следующий ход закончится `Stop`. |
| 6 | `--add-dir` перед позиционным промптом | **Ошибка подтвердилась**: `claude -p --add-dir /r 'prompt'` → «Input must be provided…», промпт ушёл в каталоги. С промптом перед args всё работает. Исправлено в `Assignment::cmd_suffix`: промпт идёт перед args во всех сессиях. |

Не проверено: диалог доверия к новой папке по умолчанию стоит на «No, exit», и `\r` закрывает
Claude. Наследует ли worktree прогона доверие репозитория — неизвестно; если нет, agent-шаг встанет
на этом диалоге (G13 → A8).
