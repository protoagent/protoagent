# Компонент: `ui` — нативный дашборд (iced)

Milestone: M3 (дашборд) / M4 (терминал) / M6 (fleet-рельс, план)
Зависимости: iced 0.14 (wgpu, canvas, advanced, tokio), alacritty_terminal, swash
(растр глифов терминала), arboard (буфер обмена), rfd (диалог папки на macOS), crossbeam-channel,
tokio, core, protocol, sys (ссылки, уведомления); диалог папки на Linux — `zenity`

## Назначение

Нативное окно уровня Warp: без DOM, GPU-рендер, keyboard-first. Один процесс
на окно (изоляция 4.5.1) — краш UI не трогает сессии.

Проекты, задания, артефакты, профили и роли UI получает у демона (`projects` / `project`), а не
из файлов; перезагружает их, когда сдвинулся `projects_gen` в watch-потоке (protocol.md), см.
fleet.md, этап 2. Каждая нода (`nodes.json`) — свой `NodeView` в `App.nodes` и свой демон через
SSH-туннель; отказ ноды гасит только её карточки.
Ветки сессий и статус GitHub тоже считает демон своим `git` и своим токеном: ветки — в
`project`, PR/issue — запрос `github` раз в Tick (`app/gh.rs`), Merge и CI-лог — `github_pr` /
`github_merge` / `github_ci_log` (`app/prs.rs`); см. fleet.md, этап 3. Своего GitHub-клиента и
фолбэков на файлы у UI нет (убраны на этапе 4): демон недоступен — виды держат последний ответ
и показывают «демон недоступен».

## Каркас (layout)

```
┌───────────────────────────────────────────────────────────┐
│ header: logo · палитра (Ctrl+P) · [+ Terminal] · [Add project] · ↻ UI · ⚙ · ● daemon │
├──────────┬────────────────────────────────┬───────────────┤
│ рельс    │ центр:                          │ инспектор:    │
│ ноды     │  home: карточки проектов        │  artifacts    │
│ проекты  │  проект: таблица сессий +       │  resources    │
│ сессии   │    история разговоров агента    │  activity     │
│          │  терминалы: вкладки × сплиты    │               │
└──────────┴────────────────────────────────┴───────────────┘
```

- Экраны: `Screen { Home, Project(ProjectKey), Terminal, Prs(ProjectKey, SessionKey),
  Settings(SettingsPage), Node(NodeId), Run(ProjectKey, run_id) }`; вкладки проекта —
  `ProjectTab { Sessions, Roles, Pipelines, History }`;
  вкладки и панели терминалов — в
  `Workspace` (`workspace.rs`, `pane_grid`): одна сессия — не больше чем в одной панели;
  закрыть панель = отсоединиться, агент живёт в демоне.
- Рельс и инспектор сворачиваются (Ctrl+B / Ctrl+I), ширина тянется мышью; сессии в
  рельсе переставляются перетаскиванием.
- Вид окна (экран, вкладки, раскладка, ширины, порядок, плотность, масштаб) —
  `~/.protoagent/ui.json`, восстанавливается при старте (каждой вкладке — ensure).
- Темы через токены (`theme.rs`): тёмная палитра, плотности compact/comfortable,
  масштаб UI (по умолчанию 1.15, в настройках).

## Модель (Elm-архитектура iced)

`main.rs`: `Screen`, `Msg`, `App`, `update`/`view`/`subscription`. `App::handle`
раскидывает `Msg` по доменным обработчикам в `app/*.rs`: `daemon` (Tick, список сессий,
старт/рестарт демона), `view` (панели, плотность, вкладки инспектора), `keys` (ввод: клавиши
действий из `keys_table`, остальное — в терминал), `nav` (Home/проект/папка), `sessions`
(создание, adopt/fork разговора, stop/restart/pin/delete, бюджет), `term`
(вывод/ввод/копирование), `panes` (вкладки, сплиты, фокус), `palette`, `modal`, `window`
(буфер обмена, URL, рестарт UI, скриншоты), `gh` (статус GitHub от ноды, `Gh`), `prs` (экран
PR, `PrsUi`), `roles` (вкладка и редактор ролей), `runs` (вкладка Pipelines и экран run,
`RunsUi`), `fleet` (ноды: опрос, экран ноды, диалоги добавления — с полем Name — и удаления,
`FleetUi`), `layout`, `drag` (перетаскивание в рельсе), `subscription`, `ui_state` (`ui.json`).
Очередь и peek — `handle_queue` в `views/queue.rs`.

Сгруппированные части состояния — своя структура и свой `Msg`:

| Состояние | Сообщение | Обработчик |
|---|---|---|
| `App.prefs: persist::Prefs` (настройки, ключи верхнего уровня `ui.json`) | `Msg::Pref(PrefMsg)` | `Prefs::update` — видит только `Prefs`; `ui.json` пишет `App::update` после него |
| `App.drag: RailDrag` (перенос и hover в рельсе; порядок проектов — `project_order`; порядок сессий держит нода (`assignment_order`), `App::order` — копия до её ответа) | `Msg::Drag(DragMsg)` | `App::handle_drag` (`app/drag.rs`) |

Так же сгруппированы `Layout`, `PrsUi`, `RolesUi`, `QueueUi`, `RunsUi`, `FleetUi`; узлы и
проекты адресуются типизированными ключами `NodeId` / `ProjectKey` / `SessionKey` (`ids.rs`), к
демону любой ноды UI ходит только через `daemon.rs` (`Daemon::for_node`).

Pipelines: вкладка Pipelines проекта, экран run (граф шагов, панель шага, действия
approve/reject/…; `pipeline_view.rs`, `views/run.rs`, `components/pipeline.rs`); ответ
`untrusted` на старт — окно подтверждения команд. Модель и запросы — pipeline.md.

Уведомления (`notify.rs`): сессия завершилась/упала, закончила ход или начала ждать пользователя
(`waiting_since` от демона); отправка — `protoagent_sys::notify`.

- IO — через `Task::perform` и потоки воркеров; в UI-поток только готовые `Msg`.
  Никаких блокирующих вызовов в update/view.
- Список сессий демон пушит (`watch`-поток, реконнект через 1.5с). Tick — раз в 2с в фокусе и
  раз в 10с в фоне: GitHub, хвост инспектора, peek; проекты (`data::load_home`) — по сдвигу
  `projects_gen`, плюс страховочная перезагрузка раз в 15 тиков в фокусе (`app/daemon.rs`);
  доступный демон без `projects_gen` — каждый Tick; недоступный узел не опрашивается (его watch
  при переподключении присылает поколение), а watch-поток шлёт «узел недоступен» раз за сбой.
- Каждый открытый терминал — свой воркер-поток (`termworker.rs`): attach, разбор вывода
  вне UI-потока, ввод/resize в PTY, реконнект по cursor (см. terminal.md). Воркер — машина
  фаз `Phase`: `Attach` → `Stream` → (`Backoff` → `Attach`) / `Exited` (ждёт клавишу) /
  `Gone` (сессия удалена — панель закрывается) / `Done` (подписка закрыта); каждая фаза
  возвращает следующую, `worker_loop` их диспатчит.
- Демон на старой сборке: `core::client::daemon::connect_fresh`; рестарт — кнопкой в шапке.

## Командная палитра

- Список `Item {section, label, msg}` собирается из состояния (`app/palette.rs`).
- Поиск — подстрока в названии или секции (fuzzy — не сделан).
- Секции: Nodes, Attention (failed/oom — первыми, restart), Screens, Actions (new terminal,
  add project, sync, copy id, pin, restart daemon), Sessions, Earlier (разговоры агента
  в папке без задания → adopt), View.

## Диалог папки и ссылки

Linux: `zenity --file-selection --directory` в `spawn_blocking` — не блокирует UI. Нет
zenity — ошибка в событиях. macOS: NSOpenPanel через `rfd` (macos.md). Ссылки —
`protoagent_sys::open_url` (`xdg-open` / `open`).

## Стиль/шрифт

- Бандл JetBrains Mono Regular/Bold/Italic (include_bytes), он же шрифт по умолчанию.
- Токены цвета/spacing — `theme.rs`.
- Пустые состояния и статусы-доты — как в прототипе.

## Производительность

- Терминал рисуется своим GPU-виджетом (см. terminal-render.md); скрытая панель не
  будит UI.
- Данные проектов — по `projects_gen` (см. выше); статусы — по пушу демона.
- Профайлер: `PROTOAGENT_UI_PROF=1`; трассировка ввода: `PROTOAGENT_UI_DEBUG=1`;
  снимок окна: `PROTOAGENT_UI_SHOT` (пишет PPM), состояние перед снимком — `PROTOAGENT_UI_SHOT_DO`
  (список в `app/window.rs`).
- Регрессия скриншотов: `scripts/ui-shots.sh [--out DIR] [--compare PREV_DIR]` — фикстура
  (два проекта, сессии фейкового агента `[detect] kind = "none"`) во временном
  `PROTOAGENT_HOME`, ~15 экранов в PNG (`ui-shots/` по умолчанию, не коммитится); `--compare`
  печатает, какие экраны и на сколько пикселей отличаются (маска: «daemon · N MB» в верхней
  панели), код выхода 1 при отличиях. На Linux окно рисуется в приватном
  `gnome-shell --headless` (нужны `gnome-shell`, `dbus-run-session`), рабочий стол не трогается;
  на macOS — в текущей сессии. Нужен `python3`.

## Тесты

- Unit (`main.rs`): палитра, тогглы и вкладки, навигация Home/Project/Terminal, модалки,
  Apply бюджета в проектный слой; таблица хоткеев (`app/keys.rs`); раскладка вкладок
  (`workspace.rs`); ui.json (`data.rs`).
- Терминал: ввод, sync output, выделение, мышь, атлас, boxdraw (`termw*`).
- A large unit-test module lives next to its file as `<name>_tests.rs`
  (`#[cfg(test)] #[path = "<name>_tests.rs"] mod tests;`), as `workspace_tests.rs` does.
  `main.rs` tests: `main_tests.rs` + `main_tests/` (`tests` — handlers, `view_bench`, `snapshots` +
  `snapshots/` by screen: `terminal`, `screens`, `files`, `remote`).
- `tests/pure_modules.rs`: модули, чей doc обещает «no iced» (`model`, `pipeline_view`,
  `files_model`, `views/adapt`), не используют iced; новый такой модуль — в список `PURE`.
- Ручная приёмка M3: полный цикл без консоли (см. PLAN).
