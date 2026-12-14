# Делегирование задач и запуск субагентов на другой ноде

## Цель

Дать агенту, работающему в одной сессии `protoagent` (например, на ноутбуке), возможность нативно делегировать задачу/план на другую подключённую ноду `protoagent` (например, мощный Linux-сервер): создать там headless-сессию, передать промпт/план, отслеживать статус и получить итоговый результат.

## Что уже есть в кодовой базе

- `crates/protocol` — wire-протокол v2 (`Request` / `Response`) и клиент.
- `crates/core/src/client/` — `nodes.rs` (`nodes.json`), `tunnel.rs` (SSH-туннель), `daemon.rs`, `moves.rs`.
- `crates/daemon` — `hub.rs`, `manager/spawn.rs` (создание headless-сессий), `turn.rs` (состояние `busy` / `idle` / `waiting`), `server/dispatch.rs`.
- `crates/cli` — CLI-клиент `protoagent`.
- `crates/core/src/feed.rs` — парсер потока headless-сессии.

## Интерфейсы (два взаимодополняющих слоя)

### 1. CLI-команда `protoagent delegate` (базовый слой)

Работает из любого агента, умеющего запускать команды в терминале, а также из скриптов и конвейеров:

```sh
protoagent delegate \
  --node <node-name> \
  --project <path-or-key> \
  --agent <claude|agy|opencode> \
  --prompt-file <path/to/plan.md> \
  [--worktree <branch>] \
  [--wait] \
  [--json]
```

Поведение:
- Подключается к целевой ноде через существующий `crates/core/src/client/` (`nodes.json` + SSH-туннель при необходимости).
- Создаёт headless-сессию (`CreateSession` / `spawn`) в указанном проекте (опционально в новом git worktree).
- Отправляет начальный промпт (из `--prompt` или `--prompt-file` / stdin).
- Без `--wait`: сразу печатает `session_id` (и JSON при `--json`).
- С `--wait`: подписывается на события сессии (`turn.rs` / `feed`), ждёт перехода в `idle` или завершения, выводит финальный ответ агента и exit code.

Вспомогательные подкоманды:
- `protoagent nodes` — список подключённых нод, их статуса и проектов.
- `protoagent status --node <node> --session <id>` — текущее состояние сессии (`busy` / `idle` / `waiting`), последнее резюме/ответ.
- `protoagent send --node <node> --session <id> --prompt ...` — дослать сообщение/уточнение в удалённую сессию.

### 2. Встроенный MCP-сервер `protoagent mcp` (нативный слой для агентов)

Лёгкий stdio MCP-сервер внутри `crates/cli` (подкоманда `protoagent mcp`), который можно автоматически пробрасывать в headless-сессии (`agy`, `claude`, `codex`):

Инструменты MCP:
- `list_nodes()` — список доступных нод, проектов и поддерживаемых агентов.
- `spawn_remote_session(node, project, agent, prompt, worktree?)` — запускает удалённую сессию и возвращает `{ node, session_id }`.
- `get_session_status(node, session_id)` — статус хода (`busy` / `idle` / `waiting`), количество шагов, последний ответ или запрос разрешения.
- `send_to_session(node, session_id, message)` — отправить продолжение/уточнение в сессию.
- `wait_session(node, session_id, timeout_sec?)` — дождаться завершения текущего хода и вернуть итоговый текст ответа.

### 3. Отображение в UI (`crates/ui`)

- Делегированная сессия сразу появляется на целевой ноде в списке сессий и открывается в обычном `feed`-режиме.
- Опционально: метаданные `parent_session: Option<(NodeId, SessionKey)>` в `SessionInfo`, чтобы в UI можно было показать связь «делегировано из сессии X» и переходить между родителем и дочерней сессией в один клик.

## План реализации по этапам

1. **Этап 1 — CLI (`crates/cli`)**:
   - Реализовать `protoagent nodes`, `protoagent delegate`, `protoagent status`, `protoagent send` поверх `crates/core/src/client/`.
   - Поддержать `--prompt-file` / stdin (чтобы передавать длинные планы без проблем с экранированием) и `--json`.
2. **Этап 2 — Протокол и метаданные (`crates/protocol`, `crates/daemon`)**:
   - При необходимости добавить опциональное поле `parent: Option<SessionRef>` в создание сессии и `SessionInfo`.
   - Убедиться, что `wait` корректно отслеживает завершение хода (`turn.rs`) и отдаёт финальный `Item::Text` из `feed`.
3. **Этап 3 — MCP-сервер (`crates/cli`)**:
   - Добавить подкоманду `protoagent mcp` (JSON-RPC 2.0 over stdio) поверх тех же функций клиента, что и CLI.
   - Добавить опцию авто-подключения MCP-сервера в профилях агентов (`crates/core/src/profiles.rs`).
4. **Этап 4 — UI (`crates/ui`)**:
   - Показать бейдж/ссылку на родительскую/дочернюю делегированную сессию в `feed` и инспекторе.

## Валидация

- Unit-тесты парсинга CLI-аргументов и JSON-RPC фрейминга MCP.
- Интеграционный тест с локальным `protoagentd`: `delegate --wait` → проверка создания сессии, доставки промпта и получения ответа.
- Проверки:
  ```sh
  cargo fmt --check
  cargo clippy --all-targets --all-features
  cargo test --workspace
  ```
