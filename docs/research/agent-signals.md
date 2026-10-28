# Ресерч: сигналы агента — протокол Warp `cli-agent` и хуки Claude Code (2026-10-28)

Откуда: разбор бага «две одинаковые сессии, одна waiting, другая running» (PR #61). Проверено на
Claude Code 2.1.311 и плагине `claude-code-warp` 2.4.0 (`~/.claude/plugins/cache/claude-code-warp`).
Помечено **[проверено]** — видели в коде/логах/живой сессии; **[гипотеза]** — надо проверить.

## 1. Как устроен плагин Warp

Плагин — обычный набор хуков Claude Code (`hooks/hooks.json`) + bash-скрипты на `jq`.
Ничего своего у Claude для Warp нет: всё, что видит Warp, идёт через хуки. **[проверено]**

| Хук Claude | Матчер | Событие `warp://cli-agent` | Поля сверх общих |
|---|---|---|---|
| `SessionStart` | `startup\|resume` | `session_start` | `plugin_version` |
| `UserPromptSubmit` | — | `prompt_submit` | — |
| `PostToolUse` | — | `tool_complete` | `tool_name` |
| `PermissionRequest` | — | `permission_request` | `summary` («Wants to run Bash: cargo test»), `tool_name`, `tool_input` |
| `Notification` | `idle_prompt\|agent_needs_input` | `idle_prompt` / … | `message` |
| `Stop` | — | `stop` | `query` (последний промпт), `response` (≤200 симв.), `transcript_path`, `background_task_count`, `session_cron_count` |
| `StopFailure` | — | `stop_failure` | ошибка API |

Общие поля: `{v, agent:"claude", event, session_id, cwd, project}`.

**Доставка** — OSC 777 в терминал: `ESC ] 777 ; notify ; warp://cli-agent ; {json} BEL`.
- Claude ≥ 2.1.141: хук печатает в stdout `{"terminalSequence": "<OSC>"}`, Claude сам выводит
  последовательность в свой терминал (разрешены только OSC уведомлений/заголовка: 0, 1, 2, 9, 99, 777).
- Старее — скрипт пишет прямо в `/dev/tty`.

**Включение** — только по окружению, без проверки терминала:
`WARP_CLI_AGENT_PROTOCOL_VERSION` (версия протокола; плагин берёт `min(свою, Warp)`) и
`WARP_CLIENT_VERSION` (отсекает сломанные сборки Warp). Legacy-ветка смотрит `TERM_PROGRAM=WarpTerminal`.

**Что Warp из этого строит**: системные уведомления («задача готова: промпт → ответ», «ждёт ввода»,
«просит разрешение») и индикатор статуса во вкладке (Running / Blocked / Done).

### Почему сломало нас

Демон, запущенный из Warp, отдавал агентам `TERM_PROGRAM` и `WARP_*` → плагин включался внутри
нашего терминала → каждое событие (≈300 за сессию, из них 180 `tool_complete`) приходило как OSC 777,
а `OscNotify` считал любое OSC 777 «агент ждёт». Исправлено в PR #61: окружение терминала-родителя
не передаётся агентам, `warp://` — не уведомление. **[проверено]**

## 2. Что вообще отдают хуки Claude (2.1.311)

Это шире, чем использует Warp и мы сейчас (`Stop`, `UserPromptSubmit`, `Notification`). **[проверено по схемам в бинарнике]**

- **События**: `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PostToolBatch`, `PermissionRequest`,
  `PermissionDenied`, `Notification`, `UserPromptSubmit`, `SessionStart`, `SessionEnd`, `Stop`,
  `StopFailure`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `TaskCreated`,
  `TaskCompleted`, `TeammateIdle`, `CwdChanged`, `FileChanged`, …
- **Типы `Notification`** (матчер): `permission_prompt`, `worker_permission_prompt`, `idle_prompt`,
  `elicitation_dialog`, `elicitation_url_dialog`, `agent_needs_input`, `agent_completed`,
  `auth_success`, `push_notification`, `quota_auto_resume_*`, …
- **`Stop` / `SubagentStop`**: `last_assistant_message`, `background_tasks` (фоновая работа в полёте),
  `session_crons` (CronCreate / ScheduleWakeup / `/loop`, которые разбудят сессию позже).
  Схема прямо говорит: это чтобы отличать «сессия закончила» от «сессия на паузе до фоновой работы».
- **`SessionStart`**: `source` = `startup|resume|clear|compact|fork`, `model`, `session_title`,
  `seconds_since_last_response`, `context_tokens`, `prompt_cache_likely_expired`.
- **`PermissionRequest`**: `tool_name`, `tool_input`, `permission_suggestions`. Ответ хука может
  **решить за пользователя**: `{"hookSpecificOutput": {"hookEventName": "PermissionRequest",
  "decision": {"behavior": "allow"|"deny", "message"?, "updatedInput"?}}}`.
- **`PostToolUse`**: `tool_name`, `tool_input`, `tool_response`, `duration_ms`.
- **`StopFailure`**: `error`, `error_details` — ход оборвался ошибкой (API, лимит), процесс жив.
- **`SubagentStart/Stop`**: `agent_id`, `agent_type`, `agent_transcript_path`.

## 3. Как мы могли бы это использовать

От дешёвого к дорогому. Везде — наши хуки через `--settings` (`{hooks}` в профиле) и
`protoagent notify` в сокет демона, а не OSC через терминал: прямой канал, без `jq`, без плагинов.

### 3.1 Точные переходы статуса — S, высокая ценность
Сейчас waiting снимается любым нажатием клавиши — эвристика.
- `PostToolUse` / `PermissionDenied` после `permission_prompt` → разрешение дано/отклонено →
  снова running. Так делает Warp (Blocked → Running по `tool_complete`).
- `StopFailure` → новое состояние «ошибка хода» (красная точка, текст ошибки) при живом процессе.
- `SessionEnd` → агент вышел сам (а не упал).

### 3.2 «На паузе», а не «ждёт» — S
`Stop` с непустыми `background_tasks` / `session_crons` = агент сам проснётся. Показывать
«paused · 2 bg» серо-синим, а не жёлтым waiting: тебе туда идти не надо.

### 3.3 Текст для очереди внимания и peek (фаза C) — S–M
Вместо разбора экрана:
- `PermissionRequest` → «Wants to run **Bash**: `cargo test --workspace`» прямо в карточке;
- `Stop` → последний промпт и ответ (`last_assistant_message` уже приходит в `waiting_msg`).

### 3.4 Одобрение из UI — L, самая сильная фича
Блокирующий хук `PermissionRequest`: `protoagent notify` ждёт ответа демона (пользователь нажал
Allow / Deny в очереди внимания) и печатает `decision`. Сессии не надо открывать вообще.
Риски: таймаут хука (что отвечать, если UI закрыт — ничего, пусть Claude спросит в терминале);
гонка с ответом в самом терминале; безопасность — одобрять может только локальный пользователь.
**[гипотеза]**: поведение Claude, когда хук не дал решения, — проверить.

### 3.5 Субагенты без опроса файлов — S
`SubagentStart` / `SubagentStop` вместо подсчёта `subagents/agent-*.jsonl` по mtime (фаза A, #53):
точные `active/total`, тип субагента, без 10-секундного окна.

### 3.6 Текущее действие во второй строке рельса — S
`PreToolUse` → «Bash: cargo test», «Edit: rail.rs». Чем занят агент, видно без открытия терминала.

### 3.7 Надёжная привязка session id — S
`SessionStart` даёт `session_id` + `source`. После `/clear` или `compact` id у Claude меняется —
сейчас мы это ловим по файлам; хук скажет сразу.

### 3.8 Протокол Warp как универсальный адаптер — M, **[гипотеза]**
Warp продвигает `cli-agent` как общий протокол (поле `agent`). Если у других CLI-агентов
(opencode, codex, gemini) есть такие же интеграции, демон может выставлять агенту
`WARP_CLI_AGENT_PROTOCOL_VERSION=1` + `WARP_CLIENT_VERSION` и разбирать `warp://cli-agent` JSON
из вывода — статусы для агентов без наших хуков (у opencode их сейчас нет вовсе).
Минусы: зависит от установленного плагина и `jq`; фальшивое окружение Warp может включить у агента
другое Warp-поведение; версия протокола — их, не наша. Сначала проверить, кто ещё это шлёт.

### 3.9 Мелочь: заголовок вкладки через `terminalSequence`
Наш хук может вернуть OSC 2 — Claude выведет заголовок (например, тему сессии) в свой терминал.

## 4. Предложение

1. Сразу после PR #61 — 3.1 + 3.2 + 3.5 одним PR: новые хуки в `claude_hooks()`, новые
   `NotifyKind` (`ToolDone`, `Failure`, `Subagent{start,stop}`), поля `SessionInfo`.
2. 3.3 + 3.6 — вместе с фазой C (очередь внимания, peek).
3. 3.4 — отдельный дизайн после фазы C.
4. 3.8 — только проверка: какие агенты шлют `warp://cli-agent`.
