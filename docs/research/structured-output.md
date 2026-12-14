# Ресерч: структурный вывод агентов вместо/рядом с PTY (2026-11-11)

Откуда: вопрос «а что если вывод не терминальный, а JSON, и рендерить его самим». Проверено на
Claude Code 2.1.310 и opencode 2.2.5 (macOS). Помечено **[проверено]** — видели в живом запуске;
**[гипотеза]** — надо проверить. Связано с открытым вопросом 2 в `components/orchestration.md` §11.

Сейчас агент живёт в PTY демона, UI рисует его терминал (`components/terminal.md`). Ниже три пути
получить тот же разговор структурно.

## 1. Transcript JSONL рядом с PTY

Claude пишет разговор в `~/.claude/projects/<cwd>/<session>.jsonl` (субагенты — в
`<session>/subagents/*.jsonl`). PTY остаётся, transcript читается сбоку.

- Записи `user` / `assistant` несут `message.content` — блоки Messages API (`text`, `tool_use`,
  `tool_result`), плюс `timestamp`, `cwd`, `uuid`/`parentUuid`, `isSidechain`, `gitBranch`. **[проверено]**
- Вокруг много внутренних типов: `attachment`, `api-request`, `api-request-blob`,
  `api-request-shape`, `cost-state`, `queue-operation`, `last-prompt`, `atis-latch`,
  `system/stop_hook_summary`. Их фильтровать; формат не стабилизирован между версиями. **[проверено]**
- В коде уже есть инкрементальное чтение: `core/src/extract.rs` (`Transcript::update` — смещение,
  смена inode, хвост без `\n`; разбор блоков в `Scan::lines`). Структурная лента строится на той же
  механике. `transcript_path` приходит и в хуках (`research/agent-signals.md`).

Плюсы: ничего не теряем из TUI, обратимо, работает для уже живых сессий.
Минусы: только чтение (ввод и разрешения — по-прежнему в терминале); только Claude.
Цена: парсер блоков → события в core + панель в UI (через `/design`).

## 2. `claude -p --output-format stream-json` (headless)

Запуск без TUI, NDJSON в stdout. Нужен `--verbose`.

```sh
echo "Run 'echo hi' with Bash, then reply 'done'." \
  | claude -p --output-format stream-json --verbose --max-turns 3 --allowedTools=Bash
```

- Поток живого запуска: `system/hook_started`, `system/hook_response` (хуки пользователя),
  `system/init`, `assistant` (`tool_use` Bash), `user` (`tool_result`), `assistant` (`text`),
  `rate_limit_event`, `result/success`. **[проверено]**
- `init`: `session_id`, `cwd`, `model`, `tools`, `slash_commands`, `agents`, `skills`,
  `mcp_servers`, `permissionMode`, `claude_code_version`. **[проверено]**
- `result`: `total_cost_usd`, `num_turns`, `usage`, `modelUsage`, `duration_ms`, `stop_reason`,
  `permission_denials`, `is_error`, `session_id`. **[проверено]**
- `message.content` той же формы, что в transcript: один разбор блоков на оба канала. **[проверено]**
- Сессия пишет и обычный transcript (`~/.claude/projects/-private-tmp-sj/<id>.jsonl` для cwd
  `/tmp/sj`). **[проверено]**
- Ловушка: `--allowedTools` вариативный и съедает позиционный промпт — писать `--allowedTools=Bash`
  или промпт через stdin. **[проверено]**
- Ещё флаги из `--help`: `--output-format json` (один объект в конце), `--input-format stream-json`
  (многоходовая сессия через stdin), `--include-partial-messages` (стрим по токенам),
  `--replay-user-messages`, `--json-schema` (структурный ответ), `--permission-prompts host|none`
  (`host` — вопрос уходит SDK-хосту или `--permission-prompt-tool`, `none` — запрет), `--resume`.
  Многоходовой режим и разрешения через host не пробовали. **[гипотеза]**
- Claude Agent SDK (TS/Python) — обёртка над этим же протоколом; управляющие сообщения
  (interrupt, callback разрешений) документированы хуже потока событий. Rust SDK нет. **[гипотеза]**

### Интерактивность и контекст

- Интерфейса Claude нет: ни slash-команд, ни пикеров, ни plan mode, ни вопросов о разрешениях в
  терминале. Разрешения — заранее флагами (`--permission-mode`, `--allowedTools`) или своим
  обработчиком (`--permission-prompt-tool`, `--permission-prompts host`). Attach терминалом нет.
- Писать по ходу можно: с `--input-format stream-json` процесс живёт долго, сообщения идут
  JSON-строками в stdin. Поле ввода, разрешения и отмену тогда делает клиент. **[гипотеза]**
- Контекст сам не меняется: в одном долгом процессе разговор копится как обычно (с
  автосжатием); отдельные вызовы с `--resume <id>` продолжают тот же разговор; только вызов
  `-p` без `--resume` начинает с чистого листа.

### Как читать и извлекать артефакты

- **Transcript — основной источник.** Headless-сессия пишет обычный `<session>.jsonl`
  **[проверено]**, поэтому `extract::Transcript::update` (PR, issue, ссылки, файлы) и
  `activity::read` (ходы, стоимость, субагенты) работают без изменений; нужен только
  `agent_session_id` задания.
- **stdout — живые сигналы.** `system/init` сразу даёт `session_id` (детект по новым файлам в
  `detect.rs` не нужен); `result` — шаг закончен: `subtype`, `is_error`, `total_cost_usd`,
  `num_turns`, `permission_denials`, `stop_reason` — готовое «шаг завершён / упал» для движка
  без хуков и разбора экрана. `assistant`/`user` несут те же блоки `message.content`.
- Есть ли в событиях `user` из потока поля `toolUseResult` (`structuredPatch`, `gitOperation`,
  `bashEditDiff`), как в transcript, — не смотрели. **[гипотеза]** На план не влияет: артефакты
  и ленту берём из transcript.
- В демоне: второй режим запуска рядом с PTY (`manager/reader.rs` сейчас ведёт лог, зеркало
  экрана и рассылку) — процесс с pipe и разбор NDJSON из stdout. Зеркала экрана у шага нет; в
  UI вместо терминала — вкладка Activity.

Где применить: неинтерактивные шаги конвейера — шаг получает задачу, работает сам и сдаёт
результат. Сейчас шаг агента — полноценная сессия демона (`daemon/src/pipelines.rs`);
headless-шаг — новый вид шага в движке, `run.json` и UI прогона.

## 3. ACP (Agent Client Protocol, Zed)

Протокол Zed, чтобы редактор говорил с любым агентом одинаково: JSON-RPC 2.0 по stdio, клиент
(у нас — UI или демон) запускает агента дочерним процессом. Отложено; к этому разделу
собирались вернуться.

### Сообщения

По спецификации; гоняли только `initialize`. **[гипотеза]** для остального.

- `initialize` — версия и возможности сторон;
- `session/new`, `session/load` — новая сессия или продолжение; `list`, `fork`, `close` — как
  расширения (`sessionCapabilities`), у агентов разные;
- `session/prompt` — сообщение пользователя; `session/cancel` — остановить ход;
- `session/update` — поток от агента: куски текста, план, вызовы инструментов с видом (чтение,
  правка, команда), файлами, диффом и статусом;
- `session/request_permission` — агент спрашивает разрешения, клиент отвечает выбранным
  вариантом;
- обратные вызовы к клиенту, если он их объявил: `fs/read_text_file`, `fs/write_text_file`,
  `terminal/*` — агент читает, правит и запускает через клиента, а не сам.

### Кто поддерживает

| Агент | Как | Статус |
|---|---|---|
| agy | встроен, `agy acp` | **[проверено по `--help`]** (`agy 1.5.30`) |
| opencode | встроен, `opencode acp` | **[проверено]** — ответ на `initialize` ниже |
| Claude Code | адаптер `claude-code-acp` (Node, поверх Agent SDK) | **[гипотеза]**, не нужен: есть нативный `stream-json` |
| Gemini CLI | встроен | **[гипотеза]** |
| Codex | `codex exec --json`, `codex app-server` (свой JSON-RPC) | **[гипотеза]**, не установлен |

opencode 2.2.5 на `initialize` (`protocolVersion: 1`): `loadSession`, `promptCapabilities`
(image, embeddedContext), `mcpCapabilities.http`, `sessionCapabilities` — `list`, `resume`,
`fork`, `close`, `delete`, `additionalDirectories`; `authMethods` — `opencode auth login`.

```sh
echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}}}' \
  | opencode acp
```

У opencode есть и свои каналы: `opencode run --format json`, `opencode serve` (HTTP API).
**[проверено по `--help`]**

### Чем отличается от пути 2

ACP сделан для интерактивной работы (так устроена панель агента в Zed): писать по ходу,
отвечать на вопросы разрешений, останавливать ход; контекст живёт в сессии и продолжается
через `session/load`. Но интерфейс целиком свой: ввод, кнопки разрешений, рендер диффов и плана,
отмена. Родного интерфейса Claude нет — что-то адаптер прокидывает, что-то нет.

### Плюсы

- Один рендер на claude и opencode (Activity сейчас только для Claude: читает его transcript).
- Артефакты из самого протокола: вызовы инструментов уже размечены (вид, файлы, дифф), без
  догадок по командам, как в `extract.rs`.
- Разрешения кнопками в UI, а не через терминал или режим bypass.
- Файлы и команды через клиента: демон видит каждую правку и команду и может применять к ним
  свою песочницу.

### Минусы

- Свой интерфейс целиком — самый большой объём из трёх путей.
- Claude через адаптер: лишний Node-процесс, зависимость от Agent SDK, новые возможности Claude
  появляются в адаптере с задержкой. Пишет ли такая сессия обычный transcript — не проверяли
  **[гипотеза]**; если пишет, Activity и Artifacts работают как есть.
- Нет attach терминалом, как и в пути 2.
- Протокол молодой: версия 1, часть возможностей — расширения (`_meta`,
  `sessionCapabilities`), у агентов разные.

### Когда вернуться (бэклог после v0.8.2)

Нативная headless-лента (`views/feed/*`: GFM Markdown, `syntect`-диффы, Focus View, Plan Mode,
Split diff, composer с `/` и `@`, интерактивные разрешения и headless-шаги конвейеров) уже
построена для Claude и `agy` (`v0.8.2`, PR #674–#680). ACP становится третьим транспортом в
демоне рядом с PTY и `stream-json`, реиспользуя тот же UI `feed_pane`:

- **Для `agy` (`agy acp`):** закрывает ограничения `agy --output-format stream-json` —
  интерактивные разрешения кнопками (`session/request_permission`), чистый `session/cancel`,
  смена режима и модели без перезапуска.
- **Для `opencode` (`opencode acp`) и новых агентов:** подключает их к той же нативной ленте
  `feed_pane` и кнопкам разрешений без отдельного NDJSON-парсера под каждый CLI.

Что потребуется при возврате:
1. JSON-RPC 2.0 транспорт поверх `PtyChild::spawn_pipes` в `daemon/src/manager/` (`initialize` →
   `session/new` / `session/load`, `session/prompt`, `session/cancel`, ответы на
   `session/request_permission`).
2. Маппинг `session/update` в существующие `core::feed::Feed` / `Item` (как сейчас делает
   `core/src/feed/agy.rs`).
3. Поддержка в `AgentCaps` (`acp: bool`) и выбор транспорта при старте headless-сессии.

## Что теряем без PTY (пути 2 и 3)

- Родной TUI: slash-команды, пикеры, plan mode, меню `/resume`, `!`-команды.
- Attach к сессии из CLI-терминала (модель демона «живая сессия»).
- Стабильность: stream-json и transcript — не публичный стабильный API, поля меняются.

## Рекомендация и статус

1. Лента из transcript рядом с PTY — **сделано**: вкладка Activity инспектора
   (`core/src/activity.rs`, запрос `activity`, `ui/SPEC.md` §4.5).
2. Интерактивный headless (`stream-json`) и headless-шаги конвейеров — **сделано** для Claude и
   `agy` (`v0.8.2`, `views/feed/*`, `components/pipeline.md` §3.5).
3. **ACP (`agy acp`, `opencode acp`) — отложено в бэклог**: вернуться, когда понадобятся
   интерактивные разрешения / смена модели на лету для `agy` или нативная лента для `opencode`
   (подробности в §3).
