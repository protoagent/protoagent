# Компонент: `cli` — консольный клиент

Milestone: M1
Зависимости: clap (derive), core, protocol, crossterm (raw mode), anyhow

## Назначение

Полный parity по командам с удалённым Go-референсом + инструменты для
скриптов/CI. Единственный консольный клиент: все интеграционные приёмки
M1 — «Rust-CLI ↔ Rust-демон» с фейковыми агентами.

## Команды

```
protoagent init [-n] [-d]
protoagent new  -a <profile> -n <name> [-d dir] [--no-attach] [--env K=V]… [--budget-override?]
protoagent open <name|id> [--no-attach]          # ensure + attach
protoagent attach <name|id> [--workdir dir]      # интерактивный raw-attach
protoagent ls [--all] [--json]                   # --json для скриптов
protoagent rm <name|id>
protoagent set-id <name|id> <session-id>
protoagent id   <name|id>
protoagent sync
protoagent log <name|id> [--follow]              # tail без raw-режима
protoagent ctl …                                 # низкоуровневые raw-экшены демона (parity Go)
protoagent daemon
protoagent pair / unpair                         # M6
protoagent gui                                   # (M3) запуск iced
```

Коды выхода: 0 ok, 1 ошибка операции, 2 usage. `--json` — машиночитаемый
вывод всех списочных команд (стабильная схема, serde).

## Attach (интерактивный)

- crossterm: raw mode + restore через RAII-guard (паника не оставляет
  сломанный терминал — guard в Drop).
- stdin → protocol::Input (бинарные фреймы), SIGWINCH → Resize.
- Детач: `Ctrl-]`; статус сессии от демона → печатаем и выходим.
- Передача ECHOnства: в attach-режиме НЕ читаем stdin строками — только байты.

## Автостарт демона

`ensure_daemon()`: dial → fail → spawn себя `daemon` (setsid, stdio → log
файл `~/.protoagent/daemon.err`) → poll dial 4с. Не держим лишних коннектов:
одна команда = один коннект (Go-гонка shared-conn не повторяется по построению).

## Вывод

- таблицы: `comfy-table`-подобный рендер руками (без зав. крейта — 30 строк),
  цвета — owo-colors, отключение при `!isatty`.
- Прогресс/спиннеры: только в интерактиве (indicatif), в CI — plain.

## Тесты

- clap: полный парсер снапшот-тесты help/ошибок.
- Интеграция: каждый сценарий из Go-дымовых (create→log→stop→restart→delete)
  против реального демона в temp-доме (`PROTOAGENT_HOME`/`SESSMGR_DIR`
  аналоги: `PROTOAGENT_HOME` единый).
- Attach: pty-тест через `portable-pty` (спавним `script`-подобный harness).
