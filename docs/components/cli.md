# Компонент: `cli` — консольный клиент

Milestone: M1
Зависимости: clap (derive), crossterm (raw mode, события клавиш), anyhow, serde_json, core, protocol

## Назначение

Консольный клиент для скриптов/CI и терминального attach. Бинарь
`protoagent`; демон — отдельный бинарь `protoagentd` рядом, UI —
`protoagent-ui`. Задания меняет только демон (запросы `assignment_*`);
`ls --all` получает проекты у демона (`projects`); остальное чтение (`ls`, `id`, `attach`,
`log`) — из файлов задания в cwd через `core::store`, до `--node` (M6, этап 4).

## Команды (`crates/cli/src/main.rs`)

```
protoagent init [-n name] [-d description]
protoagent new  [-a agent=claude] [-n name] [-d dir] [--no-attach]   # нужен init; имя по умолч. <agent>-<4 символа>
protoagent open <name|id> [--no-attach]          # ensure + attach
protoagent attach <name|id> [--workdir dir]      # интерактивный raw-attach
protoagent ls [-a|--all] [--json]                # --all — проекты из глобального индекса
protoagent rm <name|id>
protoagent set-id <name|id> <session-id>
protoagent id   <name|id>
protoagent log <name|id>                         # поток вывода без raw-режима, до завершения сессии
protoagent signal <name|id> [sig=15]             # сигнал группе процессов сессии
protoagent sync                                  # сверка глобального индекса
protoagent daemon [--restart]                    # protoagentd в foreground / перезапуск с resume
```

`new` для claude-профилей добавляет `SKIP_PERMISSIONS` (как UI по умолчанию).
Запланировано: `pair` / `unpair` (M6).

Коды выхода: 0 ok, 1 ошибка операции (`error: …` в stderr), 2 usage (clap).
`--json` — только у `ls` (serde, задания или проекты индекса).

## Attach (интерактивный)

- crossterm: raw mode включается перед потоком и выключается после выхода из
  цикла; Drop-guard нет — паника оставит терминал в raw.
- Ввод — события клавиш crossterm, переведённые в байты: символы, Ctrl+буква,
  Enter/Backspace/Tab/Esc, стрелки, Home/End; прочие клавиши и Ctrl+Shift
  не передаются. Resize терминала → `resize`.
- Детач: `Ctrl-]`; статус сессии от демона → печатаем и выходим; `Gap` → очистка экрана.
- Разрыв коннекта → реконнект с cursor раз в секунду, пока не `Ctrl-]`.

## Автостарт демона

`core::daemon::connect_fresh()` → `client::connect_or_spawn()`: сокет не
отвечает → spawn `protoagentd` рядом с бинарём (своя группа процессов,
stdin/stdout → null, stderr → `~/.protoagent/daemon.err`) → poll до 4с.
Демон со старого бинаря: без running-сессий — перезапускается сам, иначе
предупреждение про `protoagent daemon --restart`. Коннекты короткие, на
команду; attach — отдельный выделенный коннект.

## Вывод

- Таблицы `ls` — `println!` с фиксированной шириной колонок, без цветов и спиннеров.

## Тесты

- Своих тестов у CLI нет. Запросы, которые он шлёт, покрыты
  `crates/daemon/tests/` (`assignments.rs`, `e2e.rs`, `error_codes.rs`) и
  `crates/core/tests/core_tests.rs` (store, индекс).
- Запланировано: снапшоты help/ошибок clap; сценарии create→log→stop→restart→delete
  против реального демона в temp-доме (`PROTOAGENT_HOME`); pty-тест attach.
