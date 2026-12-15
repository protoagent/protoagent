# Ресерч: фабрика кода и мультиагентные воркфлоу в protoagent (2026-12-13)

Откуда: исследование, как построить «фабрику кода» и собирать воркфлоу из разных агентов внутри `protoagent`,
что делают аналоги на рынке (2025–2026) и как применить эти находки, чтобы кратно усилить продукт.

Основание: аудит кода `main` (`4501e34`) по крейтам `core`, `daemon`, `protocol`, `sys`, `ui`;
сверка с [`../ARCHITECTURE.md`](../ARCHITECTURE.md), [`../ui/SYSTEM.md`](../ui/SYSTEM.md),
[`../FACTORY.md`](../FACTORY.md) v0.3, [`../components/pipeline.md`](../components/pipeline.md),
[`../components/verification.md`](../components/verification.md), [`../components/orchestration.md`](../components/orchestration.md).

Статус: **исследование и предложения поверх `FACTORY.md` v0.3** (решения в план ещё не перенесены —
см. открытые вопросы в §7).

---

## 1. Рынок 2025–2026: аналоги и паттерны

Рынок мультиагентной разработки разделился на пять архетипов: автономные «тёмные/индустриальные фабрики»,
оркестраторы поверх issue-трекеров, локальные рои, облачные событийные раннеры и десктоп-воркспейсы.

### 1.1. Сравнительная таблица продуктов

| Продукт / проект | Архетип | Описание воркфлоу | Агенты / модели | Изоляция | Верификация и контроль | Что стоит взять себе |
|---|---|---|---|---|---|---|
| **StrongDM Software Factory / Attractor** | Dark Factory | **Graphviz DOT-граф** + NLSpecs (Markdown) | Multi-LLM | Облачные песочницы + **Digital Twin Universe (DTU)** | **Holdout-сценарии** вне доступа агента | Скрытые (holdout) проверки + поведенческая валидация |
| **Factory.ai (Droids & Missions)** | Enterprise Code Factory | **Orchestrator → Milestones → Workers → Validators** | Multi-model routing (`--worker-model`, `--validator-model`) | Свежие изолированные сессии на милстоун | **Validation Contracts** + adversarial-валидаторы + JSON-артефакты | Свежий контекст на фазу + контракт валидации до начала кода |
| **OpenAI Symphony** | Issue-Tracker Control Plane | `WORKFLOW.md` в репозитории + стейт-машина поверх Linear / GitHub | Codex / расширяемый harness | Изолированный workspace на тикет | Proof-of-work артефакты + PR-гейт | Трекер как control plane + **Proof-of-Work пакет в PR** |
| **Gas Town + Beads** (Steve Yegge) | Индустриальный рой (Local OSS) | **Formulas** (TOML) → **Molecules** → **Beads** (Git/Dolt) → **Convoys** | Claude Code / CLI-агенты | Git worktree на воркера | **Witness** (watchdog) и **Refinery** (очередь мёржа и ребейзов) | **Refinery** — серийный rebase + перепроверка очереди PR |
| **Warp Oz (Warp Factories)** | Гибридный оркестратор (Local + Cloud) | Parent/Child + асинхронный **Mailbox** + триггеры | **Harness-agnostic**: Warp, Claude Code, Codex | Локальный терминал + облако | Аудит-трейл, политики, cloud sandboxes | Кросс-машинная оркестрация (у нас — поверх своего SSH Fleet) |
| **GitHub Agentic Workflows (`gh-aw`)** | Event-driven CI-фабрика | Markdown → компиляция в `.lock.yml` Actions | Copilot, Claude, Codex, Gemini | Firewalled containers, read-only токены | **Safe Outputs**: агент заявляет намерение, пишет доверенный шаг | Разделение «песочница без секретов → доверенный шаг с токеном» |
| **Devin Playbooks & Dynamic Workflows** | Cloud Agent + Programmable Workflows | **Playbooks** (макросы) + **Dynamic Python Workflows** | Devin | Облачные VM | **Кэширование/replay** завершённых шагов | Кэш проверок по отпечатку состояния + библиотека пресетов |
| **Cursor Automations / OpenAI Codex App** | IDE / Desktop Command Center | Триггеры (PR, Slack, PagerDuty, cron) + worktree-треды | Cursor / Codex | Cloud sandboxes / Git worktrees | Self-verification, Bugbot, UI-проверки | Триггеры шире issue-трекера (ревью-комментарии, CI, cron) |
| **Paperclip AI** | Org Control Plane | Оргструктура, роли, **heartbeat-чеклисты** | Multi-agent | Внешние адаптеры | Жёсткие **бюджеты ($)**, approval rails | Дневные/проектные бюджеты `$` и рубильники |
| **Conductor / Superset (Paradev) / Vibe Kanban** | Multi-Agent Desktop Workspace | Канбан / список воркспейсов «1 задача = 1 worktree = 1 агент» | Claude Code, Codex, OpenCode | Git worktree (Conductor Cloud — microVM) | Встроенный **Diff Viewer**, PR-статус, ручное ревью | Удобный встроенный **Diff Viewer**; но у них нет конвейерного FSM |
| **LangGraph / Temporal / n8n / Dify** | Общие движки workflow | StateGraph (код) / визуальный канвас (n8n, Dify) | Любые LLM API | Нет нативной работы с worktree/PTY | `interrupt()`, `request_id`, typed reducers | `request_id` на запросах внимания; но drag-and-drop для кода проигрывает Git-файлам |

### 1.2. Пять подтверждённых выводов рынка

1. **Декларативный файл в Git + детерминированный движок + визуальный инспектор** побеждают визуальные drag-and-drop редакторы (TOML, DOT, Markdown ревьюятся в PR и правятся агентами под контролем доверия).
2. **Creator-Verifier Split + кросс-модельное ревью**: одиночная модель склонна к reward hacking. Надёжнее связка: механический гейт + независимые ревьюеры **другого семейства моделей** (без рассуждений автора) + скрытые holdout-проверки.
3. **Узкое место фабрики — не генерация кода, а ревью и конфликты слияния.** Лечится серийной очередью мёржа (**Refinery**) и **Proof-of-Work** отчётом в PR.
4. **Свежие сессии + Filesystem-as-State** (`task.md`, `handoff-*.md`, `contract.json`) побеждают один бесконечный чат с деградацией контекста.
5. **Автономная фабрика без изоляции секретов и прав невозможна** (паттерн **Safe Outputs**: агенты без токенов, запись в GitHub — только в доверенном шаге).

---

## 2. Аудит `protoagent`: скрытые козыри и реальные разрывы

Аудит `main` (`4501e34`) показал, что в коде уже есть мощные примитивы, которые пока не сшиты с фабрикой:

### 2.1. Что уже есть в коде (недоиспользованные активы)

- **Интерактивный `stream-json` рантайм + богатый UI ленты** (`daemon/src/manager/{spawn.rs, reader.rs}`, `core/src/feed.rs`, `ui/src/views/feed.rs::feed_pane`):
  - `PtyChild::spawn_pipes`, `HeadlessStreamScanner` (`Init`, `TurnStart`, `TurnEnd`, `Ask`, `Cancel`, `Reply`), `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`.
  - Интерактивные карточки разрешений (`AnswerPermission`), управляющие запросы (`interrupt`, `set_model`, `set_permission_mode`, `rewind_files`), inline-диффы (`POS`/`NEG`), `Fork` по UUID.
  - **Разрыв:** в `core/src/pipeline/next.rs:464-467` шаг с `headless = true` не выставляет `NewAssignment.headless = true` — он запускается через PTY с одноразовым `-p` и не использует ни `spawn_pipes`, ни `feed_pane`, ни `rewind_files`.
- **Нативный GitHub + Linear в демоне** (`core/src/github/`, `core/src/linear.rs`, `ui/src/components/pr.rs`):
  - Пакетный GraphQL, `pr_detail`, `mergePullRequest` с `expectedHeadOid`, скачивание лога упавшего CI (`ci_log`), `LINEAR_API_KEY` из `<проект>/.env.proto`, готовые виджеты `pr_row`, `pr_bar`, `issue_row`, `linear_row`, `verdict`.
  - **Разрыв:** опрос только pull-driven (по ссылкам существующих сессий); нет `list_issues` / `list_prs` по лейблам и проактивного intake-потока.
- **Парсер стоимости и токенов** (`core/src/activity/{mod.rs, agy.rs}`, `core/src/pipeline/run.rs::step_result`):
  - Для Claude `cost-state` уже даёт точный `totalCostUSD` и `modelUsage`; для `agy` токены по моделям уже извлекаются, но `cost_usd` захардкожен в `0.0` (нет таблицы цен).
- **Готовый стоп-кран `Halt`** (`Request::Halt`, `spawn.rs::refuse_if_halted`, `views/fleet/node.rs`).
- **Workspace `pane_grid` + Файл-браузер + `CodeEditor` (с Vim) + Markdown `Preview|Split|Source`** (`views/{terminal,files,files_editor}.rs`).
  - **Разрыв:** нет отдельного встроенного **Git/PR Diff Viewer** (главный UX-пробел против Conductor / Superset / Vibe Kanban).
- **SSH Fleet + `MoveSession` (`git bundle` + deflate-чанки по 2 МБ)** (`core/src/client/moves.rs`).
- **Повторная проверка доверия worktree перед `run`-шагом** (`trust.rs::snapshot_in`, `daemon/src/pipelines/workers.rs::reverify_run_trust`).

### 2.2. Главные разрывы прямо сейчас

1. В самом репозитории `protoagent` до сих пор нет `.protoagent/pipelines/` — автоматизация крутится через ad-hoc роли `Issue Loop` и `PR Merger` в `.protoagent/roles.json` (`/loop 15m` с `--dangerously-skip-permissions`).
2. Гетерогенность агентов в `core/src/agent.rs` несимметрична: `claude` и `agy` полноценно работают в конвейерах; `codex` не имеет `headless`, `pipeline_add_dir` и автодетекта session id (`DetectKind::None`); `opencode` имеет `user_prompt = false`.
3. В `crates/sys` нет песочницы ОС (нет Seatbelt / bubblewrap), а в `server.rs` нет `ctl.sock` и разделения ролей клиента (`ERR_DENIED` зарезервирован в `protocol/src/lib.rs:1158`, но не используется).
4. Метрики `core/src/pipeline/metrics.rs` написаны, но нигде не отображаются в UI/CLI; `needs-me` видит гейты/паузы только уже загруженных проектов.

---

## 3. Позиционирование: как это усиливает продукт

Ниша «менеджер терминальных сессий / worktree для агентов» быстро становится коммодити (Conductor, Superset/Paradev, Vibe Kanban, Codex App). Комбинация активов `protoagent` позволяет занять более сильную и почти свободную позицию:

> **Local-First Heterogeneous Code Factory & Fleet Control Plane** — нативная система на Rust, где разработчик собирает верифицируемые конвейеры из **разных** семейств агентов (`claude` + `codex` + `agy` + `opencode`), гоняет их на **своём железе** (локаль + SSH Fleet), свободно переключается между `Headless Feed` и живым `PTY` и принимает PR с криптографической верификацией (`tree fingerprint`, `requires`, кросс-модельные `verdict`, встроенный `Diff Viewer`).

Почему это устойчивый ров:
- вендорские клиенты (Codex App, Claude Code) не станут равноправно оркестрировать конкурентов;
- облачные фабрики (Factory.ai, Warp Oz, Devin) требуют облака и не работают поверх локального SSH Fleet;
- локальные UI-обёртки (Conductor, Superset, Vibe Kanban) не имеют crash-only конечного автомата, tree-hash верификации и двустороннего `stream-json` control-протокола.

---

## 4. Семь продуктово-архитектурных рычагов применения к `protoagent`

Все предложения ниже спроектированы с соблюдением правил [`ARCHITECTURE.md`](../ARCHITECTURE.md) (без `tokio` в `daemon`/`core`, чистый `next`, замороженный `"v": 1` только через `#[serde(default)]`, `#[cfg(target_os)]` только в `crates/sys`) и [`SYSTEM.md`](../ui/SYSTEM.md) (ноль HTML, без анимаций, оттенок = только состояние).

### 4.1. Сшить конвейеры с `spawn_pipes` + `feed_pane` + Human Takeover
- Перевести `headless = true` шаги на `NewAssignment.headless = true` (`spawn_pipes`) вместо PTY + `-p`:
  - мгновенное детектирование `TurnEnd` / `Result` / `cost_usd` / `denials` из `HeadlessStreamScanner`;
  - возврат `on_fail` через структурированный `headless_user_message` в stdin вместо хрупкого `\r` в PTY;
  - автозакрытие шага при наличии `handoff-<step>.md` на `TurnEnd` (закрывает G5/A2 для headless-шагов).
- В `views/run.rs` встроить `feed_pane` (живая лента с tool-диффами вместо 8-строчного хвоста) и кнопку **«Take over in terminal»**: мягкая остановка pipe-процесса → открытие той же сессии (`agent_session_id`) в обычном PTY через `--resume` во вкладке `pane_grid`.
- Для Claude (`control_requests = true` + file checkpointing) — опция «Retry clean» с откатом файлов (`rewind_files`).

### 4.2. Гетерогенность (`AgentCaps` parity) + `parallel_group` + `StepCache`
- **Выравнивание агентов (`core/src/agent.rs`)**:
  - `codex`: поддержать `codex exec --json` (`headless = true`), автодетект session id из события `init` потока, парсер в `HeadlessStreamScanner` и `step_result`.
  - `opencode`: поддержать `user_prompt = true` и `opencode run --format json` (`headless = true`).
  - `core/src/activity/pricing.rs`: таблица цен по моделям (`~/.protoagent/pricing.toml` override) → единый учёт USD для Claude + Agy + Codex и лимит `max_usd` на прогон.
- **Прагматичный параллелизм без ломки `"v": 1` (`parallel_group`)**:
  - Новое опциональное поле `#[serde(default)] parallel_group: Option<String>` у `Step` (`spec.rs`).
  - Подряд идущие шаги с одной группой (например, `review-codex` и `review-agy` с `verdict = true` и `requires = ["gate"]`) образуют read-only фазу на замороженном `Run.tree` (нулевые конфликты файлов).
  - `Run.cursor: usize` сохраняется; `next.rs` работает с диапазоном `active_group() -> Range<usize>`, `Engine` меняет `in_flight` с `HashMap<PathBuf, Flight>` на `HashMap<(PathBuf, usize), Flight>`. Замечания всех упавших/отклонённых шагов группы склеиваются в один `feedback`.
  - В UI (`pipeline_view.rs` + `components/pipeline.rs`): шаги одной группы рендерятся вертикальным стеком в одной колонке графа `136×76` с fork/join дугами в `Wires`.
- **Кэш проверок (`StepCache`)**:
  - Если `(step_spec_hash, tree_fingerprint, base_sha)` уже получил `Done` (и `verdict = ok`) в доверенном прогоне, шаг с `cacheable = true` может переиспользовать результат (`cached from run <id>`). Снимает двойную стоимость гейта/ревью между `issue` и `pr-merge` (вопрос `FACTORY.md` §5.3).

### 4.3. Граница безопасности: `crates/sys/src/sandbox.rs` + `ctl.sock` (`Safe Outputs`)
- `crates/sys/src/sandbox.rs` (весь OS-код внутри `sys`):
  - `SandboxPolicy` → `bwrap` на Linux, `sandbox-exec` (Seatbelt) на macOS: read-only `/`, rw только на `worktree`, `run_dir` и кэши сборки, скрыты `~/.ssh`, `~/.config/gh`, `~/.protoagent` (кроме своего `ctl.sock` и `run_dir`), allowlist окружения без секретов.
  - Поле `sandbox: Option<bool>` в профиле и шаге: `true` по умолчанию для `agent` и `run`, явно `sandbox = false` для доверенных `pr.sh`/`merge.sh` (подсвечивается в модалке доверия).
- `ctl.sock` на сессию (`daemon/src/server.rs`):
  - `serve(..., role: ClientRole::{Human, Step { .. }, Supervisor { .. }})`.
  - `Step` имеет право только на `Handoff` (с `verdict`/`blocked`), `RunLink`, `Notify` своего шага; `Approve`/`Skip`/`Trust`/`GithubMerge` → `ERR_DENIED`.
- Полный снимок доверия (`A4`): включить в `trust.rs::Trusted` роли и профили `agents.d` + показ diff против доверенной копии в модалке UI.

### 4.4. Встроенный Run/PR Diff Viewer + Proof-of-Work PR
- Запрос `Request::GitDiff { workdir, base, head }` в демоне (работает и по SSH Fleet).
- Вкладка `Diff` в `pane_grid` (и на шаге `Gate` в `views/run.rs`): сплит как в `views/files_editor.rs` (дерево файлов с `+N −N` + unified diff на базе `feed::diff_lines` и токенов `POS`/`NEG`), панель вердиктов ревьюеров и кнопки `Approve` / `Request Changes` (с возвратом по `on_fail`) / `Merge`.
- Генератор Proof-of-Work (`protoagent run report <id> --markdown`): таблица шагов и моделей, вердикты, отпечаток дерева, стоимость `$`, длительность, ссылки на скриншоты (`ui-shots.sh`) — вставляется в тело PR шагом `pr.sh`.

### 4.5. Событийный Intake (`triggers.toml`) + «Refinery» (серийная очередь мёржа)
- Расширить `core/src/github/` и `core/src/linear.rs` запросами очереди (`list_issues`, `list_prs`, `pr_review_comments`).
- Декларативный `.protoagent/triggers.toml` (под доверием `trust.rs`) + поток `trigger-loop` (`std::thread`) в демоне:
  - триггеры: `github.issues`, `linear.issues`, `github.prs`, `github.pr_changes_requested`, `cron`;
  - глобальные лимиты: `max_concurrent_runs`, `daily_max_usd`, `max_consecutive_failures` (circuit breaker); уважает `Halt` и `.protoagent/PAUSE`;
  - режим `serial = true` (**Refinery**) для `pr-merge`: обрабатывает PR строго по одному — `rebase origin/main` → `gate` → `policy` → `review` (или `StepCache`) → `--match-head-commit` merge, устраняя конфликты параллельных PR.

### 4.6. Распределённые конвейеры по SSH Fleet (`node = "..."`)
- Опциональное поле `#[serde(default)] node: Option<String>` на шаге (`spec.rs`).
- Исполнитель (`workers.rs`) перебрасывает состояние worktree на целевую ноду через `git bundle` по существующему SSH-туннелю `~/.protoagent/nodes/<node>.sock` (переиспользование механики `moves.rs`), выполняет шаг (`cargo test` на Linux-сервере, `ui-shots` на Mac) и возвращает результат.

### 4.7. «Первые 5 минут» (Init Factory) + Fleet Attention Inbox + Метрики
- **Мастер «Init Factory»** (`protoagent pipelines init` + кнопка в пустой вкладке `Pipelines`): автодетект стека (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`) и установленных CLI-агентов → генерация готовых пресетов (`Solo Safe PR`, `Cross-Model Review`, `Autonomous Issue Factory`) + `steps/gate.sh` в один клик.
- **Глобальная очередь внимания (`NeedItem` с `request_id`, `orchestration.md` `O4`)** в демоне по всему флоту + отчёт «Пока меня не было» (`protoagent report --since 12h`).
- **Полоса метрик фабрики** в инспекторе `Pipelines` (из `metrics::aggregate` + `pricing` + `P7/V8`): `Merged rate`, `Avg cost / PR`, `Today spend / cap`, `Top failure`, запуск `Retro`.

---

## 5. Матрица приоритетов и план внедрения

| Приоритет | Блок | Продуктовый эффект | Сложность |
|---|---|---|---|
| **P0** | `A1–A3` (`env`, надёжный handoff, cleanup) + `V1–V3` (`tree` + `requires`) | Надёжное ядро без зависаний, утечек процессов и устаревших проверок | Низкая–средняя |
| **P0** | `A5` (`ctl.sock` + `sys/src/sandbox.rs`) + `A4` (полное доверие) | Настоящая изоляция секретов и прав («Safe Outputs») | Средняя |
| **P0** | `V4` (`verdict`) + dogfood `.protoagent/pipelines/{issue,pr-merge}.toml` | Живая фабрика на самом `protoagent`, вывод ad-hoc `/loop` | Низкая |
| **P1** | Сшивка headless-шагов с `spawn_pipes` + `feed_pane` + Human Takeover | Главный UX-скачок (90% кода уже написано!) | Средняя |
| **P1** | `AgentCaps` parity (`codex`, `opencode`, `pricing.rs`) + `parallel_group` | Киллер-фича: кросс-модельные конвейеры и параллельный review council | Средняя |
| **P1** | Встроенный Run/PR Diff Viewer + Proof-of-Work PR | Закрывает главный UX-пробел; ревью PR за 30 секунд | Средняя |
| **P1** | Пресеты «Init Factory» + метрики в UI + `NeedItem` по флоту (`O4`) | Порог входа 2 минуты + управляемый Mission Control | Низкая–средняя |
| **P2** | `triggers.toml` (GitHub + Linear) + `Refinery` + `StepCache` | Автономная фабрика 24/7 без merge-конфликтов | Средняя |
| **P2–P3** | Fleet-шаги (`node = "..."`) + Holdout-тесты (`B8`) + `Retro`-петля | Уникальный ров: распределённая самонастраивающаяся фабрика | Средняя–высокая |

### Рекомендуемый первый вертикальный срез
1. Закрыть `A1–A3`, `V1–V3` в `core::pipeline` и `daemon::pipelines`.
2. Подключить `spawn_pipes` + `feed_pane` + «Take over in terminal» для headless-шагов конвейера.
3. Реализовать `ctl.sock` + `crates/sys/src/sandbox.rs` (`A5`) и `verdict = true` (`V4`).
4. Завести `.protoagent/pipelines/issue.toml` и `pr-merge.toml` в этом репозитории и прогнать первые 10 реальных тикетов.
5. По собранным метрикам (`runs --stats`) наращивать `AgentCaps` parity + `parallel_group`, `Diff Viewer`, `triggers.toml` + `Refinery`.

---

## 6. Антицели (чего не делаем)

1. **Без визуального drag-and-drop конструктора графов** — TOML + пресеты + `Edit TOML` + статический `pipeline_graph`.
2. **Без переписывания `run.json` в произвольный DAG (`v: 2`)** — пока хватает `parallel_group` + дочерних прогонов (`Run.parent`) + серийного `Refinery`.
3. **Без контейнерного раннера в ядре** — песочница ОС в `crates/sys/src/sandbox.rs`; Docker остаётся выбором конкретного `steps/gate.sh`.
4. **Без ACP прямо сейчас** — дешевле и надёжнее расширить уже готовый `stream-json` на `codex` / `opencode`.

---

## 7. Открытые решения (точка возврата)

Когда вернёмся к этой теме, нужно утвердить три решения (дальше — перенос в `FACTORY.md` v0.4 и нарезка issues):
1. **Порядок P1 после P0:** что ставим первым — сшивку `spawn_pipes`/`feed_pane` + Takeover, кросс-модельность (`codex` + `parallel_group`) или встроенный `Diff Viewer`?
2. **Формат `triggers.toml`:** хранить правила триггеров отдельным файлом `.protoagent/triggers.toml` или секцией `[trigger]` прямо внутри `.protoagent/pipelines/<name>.toml`?
3. **Песочница на Linux/macOS (`O0`):** проверяем `bwrap` (требует установленный пакет или fallback-предупреждение) и доступ к Keychain на macOS для логина Claude vs токена `gh`.
