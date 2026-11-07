# Компонент: `cli` — консольный клиент

Milestone: M1
Зависимости: clap (derive), crossterm (raw mode, события клавиш), anyhow, serde_json, core, protocol

## Назначение

Консольный клиент для скриптов/CI и терминального attach. Бинарь
`protoagent`; демон — отдельный бинарь `protoagentd` рядом, UI —
`protoagent-ui`. Задания меняет только демон (запросы `assignment_*`);
всё чтение (`ls`, `id`, `attach`, `log`, `signal`) — у демона (`projects` / `project`), файлов
задания CLI не читает. `--node <id>` направляет любую команду, которая говорит с демоном, в демон
ноды через SSH-туннель (fleet.md, «Транспорт»); `--workdir` — папка проекта (на ноде — путь ноды).

## Команды (`crates/cli/src/main.rs`)

```
protoagent init [-n name] [-d description]
protoagent new  [-a agent=claude] [-n name] [-d dir] [--no-attach]   # нужен init; имя по умолч. <agent>-<4 символа>
protoagent open <name|id> [--no-attach]          # ensure + attach
protoagent attach <name|id>                      # интерактивный raw-attach
protoagent ls [-a|--all] [--json]                # --all — проекты из глобального индекса
protoagent rm <name|id>
protoagent set-id <name|id> <session-id>
protoagent id   <name|id>
protoagent log <name|id>                         # поток вывода без raw-режима, до завершения сессии
protoagent signal <name|id> [sig=15]             # сигнал группе процессов сессии
protoagent sync                                  # сверка глобального индекса
protoagent daemon [--restart]                    # protoagentd в foreground / перезапуск с resume
protoagent node add <id> <ssh-host>              # проверка по шагам (ssh, protoagent, версия, сокет) и запись в nodes.json
protoagent node rm <id>                          # туннели к ноде во всех процессах закрываются за ~1с
protoagent node rename <id> <new-id>             # новое имя ноды; туннель переоткрывается под ним, на ноде ничего не меняется
protoagent node ls
protoagent node info <id>                        # те же шаги для известной ноды
protoagent node-info                             # JSON {socket, proto, version}; зовёт `node add` по ssh
```

Общие флаги: `--node <id>` (не у `init`, `sync`, `daemon`, `notify`, `node*`) и `--workdir <dir>`.
С `--node` CLI держит свой процесс `ssh` на время команды и гасит его на выходе.

`new` для claude-профилей добавляет `SKIP_PERMISSIONS` (как UI по умолчанию).

Коды выхода: 0 ok, 1 ошибка операции (`error: …` в stderr), 2 usage (clap).
`--json` — только у `ls` (serde, задания или проекты индекса).

## Attach (интерактивный)

- crossterm: raw mode включается перед потоком и выключается после выхода из
  цикла; Drop-guard нет — паника оставит терминал в raw.
- Ввод — события клавиш crossterm, переведённые в байты: символы, Ctrl+буква,
  Enter/Backspace/Tab/Esc, стрелки, Home/End; прочие клавиши и Ctrl+Shift
  не передаются. Resize терминала → `resize`.
- Детач: `Ctrl-]`; статус сессии от демона → печатаем и выходим; `Gap` → очистка экрана.
- Разрыв коннекта → реконнект с cursor раз в секунду, пока не `Ctrl-]`. Клавиши, нажатые во время
  реконнекта, отбрасываются, а не копятся до возврата (решение по FLEET-DESIGN: ввод блокируется).

## Автостарт демона

`core::client::daemon::connect_fresh()` → `client::connect_or_spawn()`: сокет не
отвечает → spawn `protoagentd` рядом с бинарём (своя группа процессов,
stdin/stdout → null, stderr → `~/.protoagent/daemon.err`) → poll до 4с.
Демон со старого бинаря: без running-сессий — перезапускается сам, иначе
предупреждение про `protoagent daemon --restart`. Коннекты короткие, на
команду; attach — отдельный выделенный коннект.

## Вывод

- Таблицы `ls` — `println!` с фиксированной шириной колонок, без цветов и спиннеров.

## Тесты

- `crates/cli/tests/cli.rs` — реальный бинарь `protoagent` против реального `protoagentd` в
  temp-доме (свои `PROTOAGENT_HOME` и `HOME` на тест, через `Command::env`): `init`,
  `new -a <fake> --no-attach` → `ls` / `ls --json` → `rm`, `new` без `init`, `--node` у локальной
  команды, `node ls` на пустом доме, `sync`. Агент — фейковый профиль (`[detect] kind = "none"`,
  `sleep`). Демон тест собирает (`cargo build -p protoagent-daemon`, рядом с CLI) и запускает сам;
  guard `Cleanup` гасит его SIGTERM. `tests/recent.rs` — `init` пишет проект в `recent.json`.
- Запросы, которые CLI шлёт, покрыты и в `crates/daemon/tests/` (`assignments.rs`, `e2e.rs`,
  `error_codes.rs`) и `crates/core/tests/core_tests.rs` (store, индекс).
- Запланировано: снапшоты help/ошибок clap; `log`/`signal`/рестарт демона; pty-тест attach.
