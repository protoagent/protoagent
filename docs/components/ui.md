# Компонент: `ui` — нативный дашборд (iced)

Milestone: M3 (дашборд) / M4 (терминал) / M6 (fleet-рельс, план)
Зависимости: iced 0.14 (wgpu, canvas, advanced, tokio), alacritty_terminal, swash
(растр глифов терминала), arboard (буфер обмена), crossbeam-channel, tokio, core, protocol;
диалог папки — `zenity`, ссылки — `xdg-open`

## Назначение

Нативное окно уровня Warp: без DOM, GPU-рендер, keyboard-first. Один процесс
на окно (изоляция 4.5.1) — краш UI не трогает сессии.

Проекты, задания, артефакты, профили и роли UI получает у демона (`projects` раз в Tick и
по watch, `project` при открытии и обновлении проекта), а не из файлов; см. fleet.md, этап 2.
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
│ ноды(M6) │  home: карточки проектов        │  artifacts    │
│ проекты  │  проект: таблица сессий +       │  resources    │
│ сессии   │    история разговоров агента    │  events       │
│          │  терминалы: вкладки × сплиты    │               │
└──────────┴────────────────────────────────┴───────────────┘
```

- Экраны: `Screen { Home, Project(path), Terminal, Prs(path, id), Settings(SettingsPage) }`;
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
PR, `PrsUi`), `roles` (вкладка и редактор ролей), `drag` (перетаскивание в рельсе). Очередь и
peek — `handle_queue` в `views/queue.rs`.

Сгруппированные части состояния — своя структура и свой `Msg`:

| Состояние | Сообщение | Обработчик |
|---|---|---|
| `App.prefs: data::Prefs` (настройки, ключи верхнего уровня `ui.json`) | `Msg::Pref(PrefMsg)` | `Prefs::update` — видит только `Prefs`; `ui.json` пишет `App::update` после него |
| `App.drag: RailDrag` (перенос и hover в рельсе; порядок — `App::order` / `project_order`) | `Msg::Drag(DragMsg)` | `App::handle_drag` (`app/drag.rs`) |

Остальное (раскладка, рельс, peek, экран PR, роли) — пока поля `App`; план —
`components/refactor.md`, B1.

- IO — через `Task::perform` и потоки воркеров; в UI-поток только готовые `Msg`.
  Никаких блокирующих вызовов в update/view.
- Список сессий демон пушит (`watch`-поток, реконнект через 1.5с); проекты, задания,
  артефакты и `health` — запросы к демону по Tick раз в 2с (`data::load_home`).
- Каждый открытый терминал — свой воркер-поток (`termworker.rs`): attach, разбор вывода
  вне UI-потока, ввод/resize в PTY, реконнект по cursor (см. terminal.md). Воркер — машина
  фаз `Phase`: `Attach` → `Stream` → (`Backoff` → `Attach`) / `Exited` (ждёт клавишу) /
  `Gone` (сессия удалена — панель закрывается) / `Done` (подписка закрыта); каждая фаза
  возвращает следующую, `worker_loop` их диспатчит.
- Демон на старой сборке: `core::client::daemon::connect_fresh`; рестарт — кнопкой в шапке.

## Командная палитра

- Список `Item {section, label, msg}` собирается из состояния (`app/palette.rs`).
- Поиск — подстрока в названии или секции (fuzzy — не сделан).
- Секции: Attention (failed/oom — первыми, restart), Screens, Actions (new terminal,
  add project, sync, copy id, pin, restart daemon), Sessions, Earlier (разговоры агента
  в папке без задания → adopt), View.

## Диалог папки

Linux: `zenity --file-selection --directory` в `spawn_blocking` — не блокирует UI. Нет
zenity — ошибка в событиях. macOS: NSOpenPanel через `rfd` (см. macos.md, этап 4).

## Стиль/шрифт

- Бандл JetBrains Mono Regular/Bold/Italic (include_bytes), он же шрифт по умолчанию.
- Токены цвета/spacing — `theme.rs`.
- Пустые состояния и статусы-доты — как в прототипе.

## Производительность

- Терминал рисуется своим GPU-виджетом (см. terminal-render.md); скрытая панель не
  будит UI.
- Обновление файлового состояния — батчем раз в 2с; статусы — по пушу демона.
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
- Ручная приёмка M3: полный цикл без консоли (см. PLAN).
