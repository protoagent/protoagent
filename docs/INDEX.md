# Карта проекта (для агентов и людей)

Точка входа: прочитай этот файл, затем [`ARCHITECTURE.md`](ARCHITECTURE.md) (правила разработки).
Дальше открывай только тот документ и те файлы, которые нужны задаче.
Документы в `docs/` первичны по отношению к коду: поменял поведение — поправь документ в том же PR.

## Что это

Нативное приложение (Rust, Linux + macOS) для управления сессиями CLI-агентов (Claude Code,
opencode): демон держит PTY-сессии, клиенты (окно iced, CLI) — виды поверх unix-сокета.
Поверх — конвейеры шагов (агент → проверка → решение человека) и план «фабрики» (тикет → PR → мёрж).

## Крейты

| Крейт | Бинарь | Роль | Документ |
|---|---|---|---|
| `crates/protocol` | — | wire-протокол v2: фрейминг, `enum Request`, блокирующий клиент | `components/protocol.md` |
| `crates/core` | — | хранилища, профили, детект session id, экстракция, бюджеты, конвейеры (чистая логика), GitHub, клиент демона/нод | `components/core.md` |
| `crates/daemon` | `protoagentd` | супервизор сессий: PTY, реестр, reaper/watchdog, сервер, движок конвейеров | `components/daemon.md` |
| `crates/cli` | `protoagent` | clap-клиент для скриптов и терминального attach | `components/cli.md` |
| `crates/sys` | — | весь OS-зависимый код (`linux.rs`, `macos.rs`) | `components/macos.md` |
| `crates/ui` | `protoagent-ui` | дашборд iced + GPU-терминал | `components/ui.md`, `components/terminal.md` |

Направление зависимостей: `sys` ← `protocol` ← `core` ← {`daemon`, `cli`, `ui`}. Клиенты не
зависят от `daemon`.

## Где что лежит в коде

**core** (`crates/core/src/`)
- `store.rs` — файлы заданий, индекс, recents; `project.rs` — снимок проектов для клиентов
- `agent.rs` — семейства CLI-агентов (`AgentKind`) и их доменные возможности (`AgentCaps`)
- `profiles.rs` — профили агентов (TOML, слои); `roles.rs` — роли проекта (`roles.json`)
- `detect/` — детект agent session id, история и живые сессии (`claude`, `agy`, `opencode`, `live`); `extract.rs` — артефакты из вывода (ANSI-strip + regex + OSC 8/9/99/777/7501)
- `activity/` — транскрипты Claude и `agy` ходами и заметными шагами (вкладка Activity); `summary.rs` — резюме сессии от Haiku
- `budgets.rs` — cgroups/prlimit; `stats.rs` — учёт ресурсов; `time.rs`, `paths.rs`, `menu.rs`
- `pipeline/` — `spec.rs` (TOML конвейера), `run.rs` (`run.json`), `next.rs` (чистая функция
  перехода), `trust.rs` (доверие командам), `metrics.rs`
- `github/` — `auth`, `query` (пакетный GraphQL + кэш), `status`, `poller`, `actions` (merge, лог CI), `target`
- `favicon.rs` — иконки сайтов для строк ссылок (кэш `~/.protoagent/favicons/`)
- `feed.rs` — лента headless-сессии Claude: строки stream-json → `Item` (сообщения, tool-вызовы, вопросы о разрешениях, конец хода); одна функция для живого потока и перечитанного лога
- `linear.rs` — статус задач Linear по ссылкам-артефактам (ключ — `LINEAR_API_KEY` в `<проект>/.env.proto`)
- `client/` — `daemon.rs` (подключение к свежему демону), `nodes.rs` (`nodes.json`), `tunnel.rs` (SSH-туннель), `moves.rs` (перенос сессии между нодами)

**daemon** (`crates/daemon/src/`)
- `server.rs` — коннекты и запросы; `server/dispatch.rs` — разбор управляющего запроса по доменам (сессии, fs, задания, проекты, GitHub/Linear, конвейеры, перенос): каждый обработчик отвечает на свои варианты `Request` и возвращает чужие; `fs.rs` — файловые хелперы файлового браузера и выбора проекта (`read_chunk`, `list_files`, `write_fs_file`, `find_files`, `search_files`, `replace_in_files`, `git_file_diff`, `git_repo_status`, `git_revert_file`, `list_dirs`, `create_project`, …); `registry.rs` — реестр сессий (порядок локов в doc-комментарии `Registry`, для локов `Session` проверяется в debug через `lock_order.rs`); `turn.rs` — занят / idle / ждёт: единственный владелец состояния, `SessionInfo` — его проекция; `hooks.rs` — JSON хуков агента → события `turn.rs`
- `manager/` — `mod.rs` (create/ensure/fork/stop), `spawn.rs`, `reader.rs` (PTY → log/screen/hub), `watchdog.rs` (subreaper, метрики)
- `assignments.rs` — единственный писатель файлов заданий; `pipelines.rs` — движок конвейеров; `moves.rs` — перенос сессии (пакет, распаковка); `summarizer.rs` — очередь резюме сессий
- `hub.rs` — fanout подписчикам; `log.rs` — ротируемый лог; `screen.rs` — зеркало экрана; `pty.rs` (PTY или pipes headless-сессии)

**ui** (`crates/ui/src/`)
- `main.rs`, `app/` — `App::handle` по доменам (`sessions` + `sessions/` (`moving` — перенос на другую ноду, `spawn` — создание, adopt, ensure), `nav`, `prs`, `runs`, `roles`, `fleet` + `fleet/` (`state`, `handlers` + `handlers/` (`node`, `new_session`, `projects`, `dialog`) — `FleetMsg` по диалогам, `queries`, `new_project`), `files` + `files/` (`state`, `handler` — `FilesMsg`, `helpers`, `editor` + `editor/` (`tabs`, `load`, `edit`, `disk`, `view` — обработчики `EditorMsg` по областям) — вкладки редактора, preview-вкладки, автообновление и Markdown-превью, `diff` — построчный diff конфликтов и Git, `lsp` — опциональные локальные LSP-серверы, `validate` — live-диагностика JSON/JSONC/TOML/YAML и форматирование, `tests`), `keys` (`KeysUi` — таблица клавиш, перенастройка, зажатые модификаторы) + `keys/dispatch` (нажатие → действие), `launch` (`LaunchUi` — агент и настройки запуска), `panes`, `term` + `term/` (`feed_compose`, `feed_control`, `feed_cards` — сообщения ленты; `clipboard`, `requests`), `subscription`, `ui_state` …)
- `views/` — экраны (`home`, `project` + `project/runs` (прогоны в таблице сессий), `rail`, `files` + `files/` (`chrome`, `listing`, `menu`, `search`), `files_editor` + `files_editor/` (`tabs`, `toolbar`, `body`, `status`), `inspector/`, `prs`, `run`, `queue` + `queue/state` (`QueueMsg`, `QueueUi`, обработчик), `settings`, `fleet` + `fleet/` (`node`, `dialogs`, `new_session`, `projects`), `terminal`); `views/adapt.rs` — данные → view-модели (без iced)
- `files_model.rs` — чистая модель файлового браузера (без iced): LRU-кэш каталогов, генерации загрузки, сортировка/фильтр, мультивыбор, плоское дерево, цепочка Miller-колонок и утилиты определения синтаксиса / бинарников / относительных путей Markdown
- `diff_model.rs` — чистая модель diff (без iced): unified/split-паринг, word-level emphasis, парсинг `git diff` и вычисление diff строк (переиспользуется в headless feed и редакторе файлов)
- `components/` — библиотека B4 (StateMark, SessionRow, PrRow, PipelineGraph, `diff` — общий рендер Unified/Split diff с подсветкой синтаксиса и word-level emphasis, `markdown` + `markdown/` (`highlight`, `parse`, `render`) — GFM-рендер с таблицами, интерактивными чекбоксами, outline, diff-блоками, SVG-картинками и подсветкой `syntect`/`two-face`, primitives, text — подписи, `fit`, `count` «N file/files»)
- `theme.rs` — токены дизайн-системы; `model.rs` — модель состояний B4; `keys_table.rs` + `keys_table/` (`action` — действия и контексты, `chord` — аккорды, `keymap` — активная таблица и конфиг) — таблица клавиш
- `daemon.rs` — единственное место, где UI открывает коннект к демону (`Daemon::for_node`)
- `termw.rs` + `termw/` (`metrics`, `shared`, `widget`, `gpu` + `gpu/` (`encode`, `atlas`, `pipeline`), `frame`, `boxdraw`, `input`, `color`, `prof`), `termworker.rs` — терминал; `workspace.rs` + `workspace/` (`ops` — открыть/переместить/закрыть/раскладка, `persist` — ui.json) — вкладки × панели; `strip.rs` — геометрия ленты вкладок (ширина имён, пиксельная прокрутка при переполнении); `app/windows.rs` — окна ОС (главное и окна групп, `iced::daemon`); `arrange.rs` — команды раскладки групп (пресеты, ровные размеры, фокус и перенос вкладки)
- `views/feed/` (`mod`, `items` — сообщения, `tool`, `permission` — карточки вопросов, `explore`, `init` — модели и команды из `initialize`, `composer` — строка ввода, `diff`, `highlight`, `markdown`) — лента headless-сессии Claude вместо терминала: сообщения, tool-вызовы с диффом, карточки разрешений (Allow / Always / Deny → `AnswerPermission`), строка ввода, Stop хода (`interrupt` через `Control`); данные — `TermShared::feed` (`core::feed`) из того же потока вывода
- `app/pr_viewer.rs` + `app/pr_viewer/` (`browse`, `review`, `agent`), `views/pr_viewer.rs` + `views/pr_viewer/` (`chrome`, `overview`, `files`, `checks`, `commits`) — встроенный PR Viewer: вкладка `:pr:<owner>/<repo>#<n>` в `Workspace` (diff, обсуждение, CI, действия ревью); спецификация — `components/pr-viewer.md`
- `modal.rs` + `modal/` (`session`, `project`, `launch`) — модалки: тела по экранам, ящик роли и запуск сессии
- `persist.rs` — `ui.json`; `ids.rs` — типизированные ключи `NodeId`/`ProjectKey`/`SessionKey`
- `examples/b4/` — галерея компонентов

**Тесты**: `crates/*/tests/`; инварианты изоляции — `crates/daemon/tests/inv_*.rs`; фикстуры — `crates/core/tests/fixtures`.

## Документы по темам

| Тема | Документ |
|---|---|
| Установка и быстрый старт (англ. / рус.) | `../README.md`, `../README.ru.md` |
| Видение, принципы, спецификация, форматы данных, milestones | `PLAN.md` |
| Правила разработки (сводно) | `ARCHITECTURE.md` |
| Фабрика (план) | `FACTORY.md` |
| Протокол, демон, core, CLI | `components/{protocol,daemon,core,cli}.md` |
| UI: устройство кода | `components/ui.md` |
| UI: экраны и ТЗ | `ui/SPEC.md` |
| UI: дизайн-система (обязательна для кода) | `ui/SYSTEM.md`, эталон `ui/mockup/b4.html` |
| UI: правила iced, решения редизайна | `ui/REDESIGN.md` |
| Терминал и его GPU-рендер | `components/terminal.md`, `components/terminal-render.md` |
| Клавиши | `components/keys.md` |
| Удалённые ноды (fleet) | `components/fleet.md`, `ui/FLEET-DESIGN.md` |
| macOS, крейт `sys` | `components/macos.md` |
| GitHub | `components/github.md`, `components/pr-viewer.md` |
| Конвейеры | `components/pipeline.md` |
| Верификация, оркестрация (планы) | `components/verification.md`, `components/orchestration.md` |
| Исследования | `research/` (сигналы, права, структурный вывод, рендер, `research/code-factory.md` — фабрика кода и мультиагентные воркфлоу) |

## Команды

```sh
./scripts/ci.sh                      # fmt, build, clippy -D warnings, test, сборка без sqlite, тяжёлые инварианты
cargo test --workspace               # быстрый прогон (тяжёлые инварианты #[ignore])
./scripts/ci-linux.sh                # те же шаги на Linux в Docker (с мака)
scripts/ui-shots.sh --out /tmp/a     # скриншоты экранов; --compare /tmp/a — дифф пикселей
./scripts/install.sh                 # release-сборка и установка
cargo deny check                     # лицензии, advisories, дубли версий, источники (deny.toml; нужна сеть)
```

`cargo deny check` не входит в CI: проверка advisories тянет базу RustSec из сети, и новое advisory
роняет сборку без изменений в коде. Запускать вручную (`cargo install cargo-deny --locked`).

GitHub Actions (`.github/workflows/ci.yml`) запускает `fmt`, `clippy --all-targets`, `cargo test --workspace`, а также clippy `protoagent-core --no-default-features` и `cargo test -p protoagent-cli` (сборка без `sqlite`) на Linux и macOS.
