# go/ — эталонная реализация (заморожена)

Это первая рабочая версия protoagent на Go. Находится здесь как **референс
поведения и спецификации** для Rust-переписывания (`../docs/PLAN.md`).

## Что здесь работает

- Демон (`protoagent daemon`): PTY-сессии агентов, unix-сокет, JSON-протокол v1
- CLI (`protoagent ctl`, `new/open/ls/rm/set-id/id/sync/attach`)
- TUI-дашборд (bubbletea)
- Web-shell (Chrome `--app`) — эксперимент, заменён нативным UI в Rust-плане

## Сборка

```bash
cd go && go build -o protoagent .
```

## Как использовать как референс

- `internal/protocol` — wire-протокол v1 (типы, экшены, события)
- `internal/session` — жизненный цикл сессий, PTY, kill-стратегия, логи
- `internal/agent` — автодетект session id (claude/opencode), resume-команды
- `internal/assignment` — хранилища заданий/индекса (форматы данных v1)
- `internal/attach` — интерактивный attach (raw stdin, SIGWINCH)
- Интеграционные сценарии smoke-тестов — переносятся в Rust-тесты

Новые фичи сюда НЕ добавляются. Багфиксы — только если блокируют работу.
