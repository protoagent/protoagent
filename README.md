# protoagent

Нативное приложение для управления сессиями агентной разработки — менеджер заданий
(assignment) для CLI-агентов **opencode** и **Claude Code**. Ориентир по качеству и
ощущению — Warp.

```
protoagent/
├── docs/
│   ├── PLAN.md           ← видение, спецификация, архитектура, milestones (v1.5)
│   ├── CORE.md           ← статус ядра: бюджеты, артефакты, cursor, тесты
│   ├── ui/               ← SPEC.md (ТЗ экранов) и prototype.html (эталон вида)
│   └── components/       ← устройство компонентов (факт) и планы
│       ├── protocol.md  ├── daemon.md  ├── core.md
│       ├── cli.md       ├── ui.md      ├── terminal.md
│       ├── terminal-render.md  ← GPU-рендер терминала (сделан)
│       ├── fleet.md     ← M6: удалённые ноды
│       ├── refactor.md  ← план рефакторинга перед M6 этап 5
│       └── github.md    ← план: статусы PR/issue через GraphQL
├── scripts/ci.sh         ← CI: fmt/clippy/build/test
├── scripts/ci-linux.sh   ← те же шаги на Linux в Docker (с мака)
└── crates/               ← реализация (workspace: protocol, daemon, core, cli, ui)
```

Решение 2026-10-23: разработка полностью на **Rust**; Go-эталон удалён из
рабочего дерева и сохранён в истории git (коммит f8b7913). Поведенческая
спецификация живёт в `docs/` — она первична по отношению к любому коду.

## Статус

| Компонент | Состояние |
|---|---|
| Спецификация и план | ✅ `docs/` (PLAN v1.5, компоненты) |
| Ядро Rust (M1–M2) | ✅ демон+протокол+core+CLI, см. `docs/CORE.md` |
| Дашборд iced (M3) | ✅ по прототипу `docs/ui/prototype.html`: рельс, Home/General, таблица сессий, инспектор, палитра Ctrl+P, модалки; открывается там, где был |
| Встроенный терминал (M4) | ✅ alacritty_terminal + GPU-рендер (`shader`-виджет, атлас глифов): JetBrains Mono (вшит), 256/truecolor, bold/inverse, запасной шрифт для ⏺ ✻ ✔, рамки и блоки рисуются по ячейке, синхронизированный вывод (DEC 2026), реконнект по cursor, paste |
| Восстановление сессий | ✅ resume-on-start в демоне, авто-обновление устаревшего демона, discovery id в демоне |
| Полировка и упаковка (M5) | ✅ `.desktop`, иконка, `scripts/install.sh`, здоровье демона в шапке, тесты-инварианты 4.5.7 |
| Fleet (M6) | ✅ этапы 1–4 (ноды по SSH-туннелю, `protoagent node`, `--node`) и бэкенд статистики машины; UI нод (этап 5) — после `docs/components/refactor.md` |
| Порт на macOS (M7) | ✅ в коде, `.app` и `scripts/install-macos.sh`; ручная приёмка на маке не пройдена |
| Go-реализация | 🗄 удалена из дерева, сохранена в git-истории (f8b7913) |

## Установка

```sh
./scripts/install.sh   # release-сборка → ~/.local/bin, ярлык и иконка в ~/.local/share
```

Нужен Rust ≥ 1.89 (`rustup`), на Linux — заголовки `libxkbcommon` и `wayland`
(Ubuntu: `sudo apt install libxkbcommon-dev libwayland-dev`). `PREFIX` и `XDG_DATA_HOME`
меняют места установки. Три бинаря ставятся в одну папку: клиенты запускают демон
`protoagentd`, лежащий рядом с ними.

- **Окно:** `protoagent-ui` или ярлык «protoagent» в меню приложений.
- **CLI:** `protoagent init` в папке проекта, затем `protoagent new -a claude`,
  `protoagent ls`, `protoagent open <имя>`; `protoagent --help` — остальное.
- **Демон** поднимается сам при первом обращении; после обновления бинарей окно
  предложит перезапустить его (сессии продолжатся через resume).

### macOS

```sh
./scripts/install-macos.sh   # release-сборка → ~/Applications/protoagent.app, CLI → ~/.local/bin
```

Нужны Rust и Xcode Command Line Tools (`xcode-select --install`). Бандл подписывается
ad-hoc (`codesign -s -`), иконка собирается встроенными `sips` и `iconutil`. `APPS_DIR` и
`PREFIX` меняют места установки. Окно — «protoagent» в Launchpad, Spotlight или Finder;
запущенное не из терминала, оно берёт окружение login-shell (`PATH` с Homebrew и nvm, ключи
из `.zshrc`). Клавиши приложения на Cmd, Ctrl уходит агенту. Перенос `.app` в другое место
ломает хуки Claude у уже запущенных сессий до их рестарта.

### Проверки (CI локально)

GitHub CI не запускается, проверки — локально. `./scripts/ci.sh` — fmt, build, clippy, test на
текущей машине. `./scripts/ci-linux.sh` — те же шаги на Linux с мака: Docker-образ
`rust:1-bookworm`, репозиторий смонтирован только на чтение, `target` и реестр cargo — в
именованных томах (`protoagent-ci-target`, `protoagent-ci-registry`), clippy с `--all-targets`;
по каждому шагу печатает OK/FAIL, при ошибке выходит с ненулевым кодом. Нужен запущенный Docker:
`colima start --cpu 4 --memory 8` (или Docker Desktop).

Тяжёлые инварианты (`inv_flood`, `inv_many_sessions`, `inv_slow_client` — десятки секунд, под
нагрузкой упираются в таймауты) помечены `#[ignore]`, так что обычный `cargo test --workspace`
быстрый. Оба скрипта гоняют их отдельным шагом; вручную:
`cargo test -p protoagent-daemon --test inv_flood --test inv_many_sessions --test inv_slow_client -- --ignored`
(лучше на ненагруженной машине). `throughput` тоже `#[ignore]`, но это ручной замер, в CI его нет.

Скриншоты UI: `scripts/ui-shots.sh --out /tmp/a`, после правки —
`scripts/ui-shots.sh --out /tmp/b --compare /tmp/a`: список экранов, где отличаются пиксели
(подробности — `docs/components/ui.md`).

## Быстрые факты

- **Данные не мигрируют**: форматы `.protoagent/` в папках проектов и глобального
  индекса `~/.protoagent/` заморожены (v1) — Rust-версия читает их как есть.
- **Ядро отделено от UI**: демон держит PTY-сессии агентов и живёт независимо от
  любых окон; клиенты (CLI / GUI / внешние терминалы) — просто виды поверх сокета.
- **Сессии переживают всё**: закрытие приложения, перезапуск клиента — агент
  продолжает работать в демоне, повторное открытие подключается к живой сессии
  с полной историей вывода.
