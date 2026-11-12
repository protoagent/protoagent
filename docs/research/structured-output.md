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

Где применить: неинтерактивные шаги конвейера. Сейчас шаг агента — полноценная сессия демона
(`daemon/src/pipelines.rs`); headless-шаг — новый вид шага в движке, `run.json` и UI прогона.
Минус: в такой шаг нельзя войти терминалом. Самый крупный по объёму путь.

## 3. ACP (Agent Client Protocol, Zed)

JSON-RPC 2.0 по stdio: сессии, стрим сообщений, tool calls, запросы разрешений, диффы. Один
клиент на разных агентов.

- opencode: встроен, `opencode acp`. Ответ на `initialize` (`protocolVersion: 1`):
  `loadSession`, `promptCapabilities` (image, embeddedContext), `mcpCapabilities.http`,
  `sessionCapabilities` — `list`, `resume`, `fork`, `close`, `delete`, `additionalDirectories`;
  `authMethods` — `opencode auth login`. **[проверено]**

  ```sh
  echo '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false}}}' \
    | opencode acp
  ```

- Claude Code: только через адаптер `claude-code-acp` (Node, поверх Agent SDK); на машине не
  установлен. **[гипотеза]**
- Codex: `codex exec --json`, `codex app-server` (JSON-RPC); не установлен. **[гипотеза]**
- У opencode есть и свои каналы: `opencode run --format json`, `opencode serve` (HTTP API). **[проверено по `--help`]**

Плюсы: один рендер для claude и opencode. Минусы: свой ввод, разрешения и диффы целиком; для Claude
лишний Node-процесс. Отложено.

## Что теряем без PTY (пути 2 и 3)

- Родной TUI: slash-команды, пикеры, plan mode, меню `/resume`, `!`-команды.
- Attach к сессии из CLI-терминала (модель демона «живая сессия»).
- Стабильность: stream-json и transcript — не публичный стабильный API, поля меняются.

## Рекомендация

1. Лента из transcript рядом с PTY — первой: дёшево, обратимо, база уже в `extract.rs`.
   Сделано: вкладка Activity инспектора (`core/src/activity.rs`, запрос `activity`, `ui/SPEC.md` §4.5).
2. Headless stream-json — для неинтерактивных шагов конвейера, когда дойдут руки до движка.
3. ACP — когда понадобится полностью свой рендер для нескольких агентов.
