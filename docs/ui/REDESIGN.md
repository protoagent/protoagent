# План: перенос дизайна B2 в приложение (2026-10-27)

Эталон — `docs/ui/mockup/b2.html`, обоснование — `docs/ui/mockup/research.html`.
Каждый пункт — отдельный PR. План сверен с кодом на `main` (`5ddf320`).

## До начала

- **Слить #47 и #48.** `ProjectState::working`, `dot_status`, `refresh_working` (#48) и
  «уведомления выключены по умолчанию» (#47) — основа для пунктов 2, 3, 5.
- **PR 0: разрезать `views.rs` (1752 строки)** без изменений на
  `views/{mod,header,rail,home,project,terminal,inspector}.rs`. Почти все пункты трогают
  `views.rs`; после разреза агенты работают параллельно без конфликтов. `main.rs` (`Msg`,
  поля `App`) и `data.rs` (`UiState`) остаются общими, но правки там — только добавления.
- Ветка `ui-redesign` (WIP, 24.10) удалена.

Найдено при проверке кода:
- Перетаскивание в рельсе уже есть для сессий (`Msg::SessPress/Enter/Release/Exit`,
  `App::sess_drag`, `order`) на `mouse_area` — для проектов тот же приём, новый виджет не нужен.
- В iced 0.14 нет многоточия в тексте: `fit_text`/`short()` считают ширину как моноширинный
  шрифт (0.6 em на символ). С Geist оценку надо поменять (пункт 1).
- `extract.rs::tidy()` оставляет только гиперссылки OSC 8, ссылки текстом теряются — многих PR
  в артефактах нет (пункт 6).
- `Assignment` — один разговор, а не шаблон: хранит `name`, `agent`, `args`, `prompt`,
  `worktree`/`branch`, но не звезду, не лимит памяти и не «worktree на каждый запуск».
  Лимит памяти сейчас есть только у профиля агента (`profile.budgets.memory_max`), у проектов
  бюджетов нет (пункты 7, 8).
- Хоткеи конфликтуют: Alt ↑↓ уже фокус панелей в терминале, Ctrl J в терминале — перевод строки.

## 1. Токены и шрифты — M, ~2 дня

- `theme.rs`: палитра Radix slate S1–S12 и шкалы blue/green/amber/orange/red/violet по 4 значения
  (точка, текст `-t`, фон `-b`, рамка `-e`), значения из `:root` в `b2.html`. Старые имена
  (`BG`, `FG_DIM`, `BORDER`, `EDGE_*`…) остаются псевдонимами — `views.rs` в этом PR не меняется.
  ANSI-цвета терминала не трогаем.
- Шрифты: статические Geist TTF (Regular, Medium, SemiBold, Bold) в `crates/ui/assets/fonts/` +
  `OFL.txt`; константы `SANS`, `SANS_MEDIUM`, `SANS_SEMI`; в `main.rs` `.font(...)` на каждый файл
  и `.default_font(theme::SANS)`. `MONO` явно в терминале, для ID, путей, цифр и `w::kbd`.
  iced выбирает начертание по весу, только если оно загружено — грузить все используемые.
- `fit_text` для sans: ~0.55 em на символ с запасом (`shortcut:` до измерения через cosmic-text).
- `w.rs`: стили кнопок (primary, quiet, sm), `chip`, `tag`, `kbd`, `panel` по радиусам и рамкам макета.
- Масштаб — настройка: `UiState.ui_scale` (90 / 100 / 115 / 130 %, по умолчанию 100 %) вместо
  константы `UI_SCALE`, в `App::scale_factor`; выбор в настройках. Размеры в коде — пиксели макета.
- Тесты: нет (визуальное), проверка руками на всех экранах. Параллельно: да.

## 2. Рельс-дерево — L, 3–4 дня (после PR 0)

- `data::HomeCard` получает `assignments: Vec<Assignment>` (`card()` уже вызывает `store.list()`);
  живой статус — из `App::sessions` (watch) по id задания, лишних чтений файлов нет. `rail_w` 272.
- `UiState`: `project_order: Vec<String>`, `pinned: BTreeSet<String>`,
  `collapsed: BTreeSet<String>` — все `#[serde(default)]`.
- Чистые функции в `data.rs`: `rail_order(cards, &UiState)` (закреплённые → ручной порядок →
  новые) и `flat_sessions(...)` — порядок дерева, включая свёрнутые проекты (номера стабильны).
  На `flat_sessions` работают Ctrl 1–9, Alt ↑↓ и порядок peek.
- `views/rail.rs`: заголовок проекта (ручка, шеврон, ★, имя, жёлтый счётчик ждущих, `+` при
  наведении → `Msg::NewAdhoc`); строка сессии (точка, имя, сигнал: время ожидания или `exit N`);
  вторая строка только при PR, роли или субагентах; номер `kbd` при зажатом Ctrl.
  Заглушку «Nodes» убрать.
- `Msg`: `ToggleProject`, `PinProject`, `ProjPress/ProjEnter/ProjRelease` — по образцу `Sess*`
  в `app/sessions.rs`; индикатор вставки — линия 2 px. Карточки на главной — те же сообщения.
- `app/keys.rs`: цифры через `flat_sessions`; Alt ↑↓ — следующая/предыдущая сессия вне терминала
  (вопрос 4). Клик по сессии другого проекта — существующий `Msg::SelectSession`.
- Тесты: `rail_order` (звезда сильнее порядка, неизвестные в конец, удалённые игнорируются),
  нумерация `flat_sessions` со свёрнутым проектом.

## 3. Пять состояний и сигнал «ждёт» — L, ~3 дня

- **Протокол** (совместимо): `SessionInfo.waiting_since: String` (RFC 3339) и `waiting_msg: String`
  с `serde(default, skip_serializing_if)`; `Request::Notify { name, kind: wait|stop|clear, message }`.
  Старый демон отклонит запрос — CLI игнорирует ошибку; старый UI игнорирует новые поля.
- **Демон** — состояние «ждёт» в `info`.
  Ставится: (а) `Notify`; (б) BEL — `VoidListener` в `screen.rs` заменить слушателем, который
  ставит флаг на `Event::Bell` (BEL, закрывающий OSC, не считается); (в) OSC 9/99/777 —
  alacritty их пропускает, нужен маленький сканер в core рядом с `osc8_links` (без `9;4`,
  с последовательностями, разрезанными между чтениями), вызов в `spawn_reader`.
  Снимается: `Notify clear`; ввод в сессию, **кроме** отчётов о фокусе `\x1b[I`/`\x1b[O`
  (иначе фокус панели снимет «ждёт»); уход статуса из Running. После — `reg.notify()`.
  При запуске в окружение ребёнка `PROTOAGENT_SESSION=<name>`.
- **CLI**: `protoagent notify [--kind wait|stop|clear] [msg]` — сессия из окружения, JSON хука
  Claude из stdin, таймаут 1 с, **всегда exit 0** (хук не должен ломать агента).
- **Хуки Claude Code**: `Notification` → wait, `Stop` → wait (review — только при открытом PR на
  ревью), `UserPromptSubmit` → clear.
  Установка — через `--settings '<json>'` при запуске из профиля claude в `profiles.rs`, файлы
  пользователя не трогаются; хуки из `--settings` складываются с пользовательскими (проверить на
  текущей версии Claude Code тестом).
  opencode без хуков — только BEL/OSC.
- **UI**: `dot_status` → running / waiting / review / done / error («working» сливается с running);
  `status_color` на 5 состояний; ждущая точка — статичное кольцо (пульс требует таймера — позже).
  `notify.rs`: проверка 10 с тишины удаляется; уведомление — переход `waiting_since` из пустого
  в заданный.
- Тесты: serde протокола с полями и без; сканер OSC (разрез между чанками, `9;4` пропускается,
  OSC 8 с BEL не считается); интеграционный тест демона в стиле `watch.rs` (`printf '\a'` →
  waiting; `Input` снимает; `Notify` ставит; ввод только фокуса не снимает); таблица `dot_status`;
  обновить тесты `notify.rs`.
- Бэкенд (protocol/daemon/core/cli) не трогает UI — можно начинать в фазе A.

## 4. Очередь внимания и peek — L, 3–4 дня (после 2 и 3)

- Шапка: кнопка «N waiting» / «All clear» → `Msg::InboxOpen`. Ящик — оверлей как палитра
  (`stack` + подложка), все проекты в порядке `flat_sessions`, фильтры All/Waiting/Review/Errors.
- Данные peek: `Request::Screen { name, lines }` и `Screen::styled_tail(n)` — последние строки сетки
  alacritty с цветами: строка = список отрезков `{ text, fg, bg, bold }` (соседние ячейки с одним
  стилем склеиваются). Второй живой `TermScreen` не годится: он пошлёт `Resize`, и TUI агента
  перерисуется. UI рисует отрезки через iced `rich_text` моноширинным шрифтом, цвета — та же
  ANSI-палитра, что у терминала (`termw`); GPU-рендер не нужен.
- `Msg`: `PeekOpen(id)`, `PeekMove(i32)`, `PeekText`, `PeekSend` — отправка через существующий
  `Request::Input`: цифра как есть, текст с `\r`.
- Кнопки ответов: чистый парсер `menu_options(&[String])` для строк вида `❯ 1. Yes`.
- Хоткеи: Ctrl Shift J (Ctrl J остаётся агенту) и пробел в таблице сессий.
- Тесты: `menu_options` (по тексту отрезков); склейка отрезков; тест демона, что `Screen` возвращает
  нарисованный текст с цветом.

## 5. Таблица сессий — S–M, ~1 день (после PR 0)

- `cols()` с 8 до 5: точка, имя, CPU·RAM, активность, действия. Вторая строка: слово состояния
  (с временем ожидания), субагенты, иконка агента (`agent_glyph`), сводка PR, ветка.
- Действия иконками: peek (только у ждущих), терминал (`OpenTerminal`), меню —
  `Msg::RowMenu(Option<String>)`, всплывающее окно с существующими stop/restart/delete/pin
  (контекстного меню в iced нет). Переиспользовать `res_stats`, `w::meter`.

## 6. Инспектор: PR — L, 3–4 дня

- **Core (`github.rs`, фаза A)**: в `Raw`/`Status` поля с serde default — `number`, `headRefName`,
  `author`, `additions`, `deletions`, `updatedAt`, `reviewRequests`, `reviews` (author, state,
  submittedAt), `commits` (дата последнего). `fetch_login()` — `gh api user --jq .login` один раз.
  `list_by_head(branch)` — `gh pr list --head <branch> --state all`: так находятся **свои** PR,
  потому что `tidy()` теряет ссылки текстом; чужие (ревью/просмотр) по-прежнему из артефактов.
- Чистая `classify(prs, me, branch, started_at) -> PrSummary`: группы (CI failing / changes /
  in review / approved / draft / merged), `needs_action` (до 3), authored / reviewed / viewed,
  `re_review` (коммиты после моего ревью).
- **Ограничение**: все агенты под одним аккаунтом GitHub, поэтому «проревьюено этим агентом» =
  «проревьюено мной, пока шла эта сессия» (по `submittedAt`). Точная привязка — из истории агента.
- **UI (`views/inspector.rs`)**: сводка, Needs action, группы по 3 строки с «Show all», смерженные
  свёрнуты; режим аудитора (нет своих PR, есть ревью); экран `Screen::Prs(path, id)` с фильтрами и
  поиском. Вторая строка рельса и таблицы — из `PrSummary`. Кэш `App::gh`: открытые ~60 с,
  смерженные не перезапрашиваются, не больше 4 вызовов `gh` одновременно.
- Тесты: `parse` с новыми полями; `classify` (CI сильнее changes; пуш после ревью → re-review;
  нет своих + есть ревью → аудитор).

## 7. Роли — L, ~3 дня (после 8)

Роль — отдельный шаблон. Сессию можно создать из роли, тогда она привязана к роли (поле `role`);
роль показывает свою живую сессию и переход к ней. Текущие задания остаются как есть.
- Core: `roles.rs`, `Role { id, name, agent, prompt, args, worktree: bool, mem_max, star,
  last_run_at }` в `.protoagent/roles.json` проекта через `paths::atomic_write`. Это настройка
  проекта (как `ProjectInfo`), не задание — UI пишет через core.
- Связь с сессиями: поле `role` в `NewAssignment`/`Assignment` (serde default); запуск из роли —
  `AssignmentNew { из роли, start: true }`.
- Вкладки проекта Sessions / Roles / History (`Msg::ProjectTab`); History — существующий
  `views::history`; Recent — 5 последних остановленных заданий по `last_opened_at`.
- Редактор: `modal::Kind::Role`, промпт в iced `text_editor` (`App` держит `text_editor::Content`).
  `Msg`: `RoleSave`, `RoleStar`, `RoleStart`, `RoleDelete`.
- Тесты: чтение/запись `roles.rs` и откладывание повреждённого файла (как `damaged_state.rs`);
  сортировка (запущенные → со звездой → по имени).

## 8. Настройки запуска — M, ~1.5 дня

- `data::LaunchOpts`: `bypass: bool` → `perm: Perm { Ask, AcceptEdits, Bypass }` (старое поле
  читается через serde default); `mem_max`, `extra_args` (по пробелам, `shortcut:` без кавычек).
  Модель/разрешения — только для claude, у других агентов скрыть.
- Существующий `Msg::OpenLaunch` → всплывающее окно, закрывается кликом мимо.
- Чистая `launch_chips(&LaunchOpts) -> Vec<(String, bool)>` — чипы рядом с выбором агента.
- Лимит памяти сессии: `NewAssignment.mem_max` → `Assignment.mem_max`; в `manager.rs` при запуске
  он заменяет `profile.budgets.memory_max`, если задан (после проверки `parse_size`). Бюджетов
  проекта нет, конфликта нет.
- Тесты: `launch_chips`, `LaunchOpts::args`, чтение старого `bypass`, тест демона, что `mem_max`
  доходит до `SessionInfo.mem_limit`.

## 9. Убрать Sync, сверка индекса автоматически — S, ~0.5 дня

- Удалить `Msg::Sync` и его обработчик (`app/daemon.rs`), кнопку ⟳ (`views.rs`) и пункт палитры
  «Sync index» (`app/palette.rs`).
- Демон вызывает `store::index_reconcile()` один раз в `server::run()` (ошибки в лог); UI — в
  начале `data::load_home` (уже вне UI-потока), ошибки игнорирует. Под flock — безопасно.
- `protoagent sync` в CLI остаётся. Тесты `index_reconcile` уже есть.

## 10. Субагенты — S–M, ~1 день

- Источник для Claude Code: `~/.claude/projects/<проект>/<session_id>/subagents/agent-*.jsonl`
  (+ `.meta.json`). Всего = число файлов, активные = обновлялись последние ~10 с.
- Где считать: в демоне рядом со сбором статистики (watchdog уже раз в 10 тиков смотрит tmp-папку
  claude) → `SessionInfo.subagents_total` / `subagents_active` (serde default), приходит по watch.
- UI: `↳ 2/3` (синим, пока кто-то работает) или `↳ 3` (серым, все закончили) — во второй строке
  рельса, в таблице сессий, в шапке инспектора и панели терминала.
- opencode: источника пока нет — не показываем.
- Тесты: подсчёт по временной папке с файлами разного mtime.

## Фазы

| Фаза | PR (параллельно внутри фазы) | Какие файлы |
|---|---|---|
| 0 | слить #47, #48; разрезать `views.rs` | — |
| A | **1** токены · **9** Sync · **3-backend** · **6-core** · **10-backend** | theme/w/assets · мелкие правки · protocol/daemon/core/cli · github.rs |
| B | **2** рельс · **3-UI** · **5** таблица | views/rail, keys, UiState · notify, dot_status, status_color · views/project |
| C | **4** очередь/peek · **6-UI** · **10-UI** | views/header + оверлей, keys, screen.rs · views/inspector |
| D | **8** запуск, затем **7** роли | views/project, LaunchOpts, spawn · roles.rs, modal |

Конфликты возможны только в `Msg` (`main.rs`) и `data.rs` — добавления, решаются легко; ребейз в
порядке фаз. Итого ~23–27 агенто-дней, ~9–11 календарных при трёх агентах параллельно.

## Риски

- Сигнал «ждёт» ошибается, если хук не установлен или агент не шлёт BEL/OSC.
- Обрезка текста с Geist по оценке ширины — может резать рано или поздно.
- Нагрузка на `gh` при больших списках PR — кэш и лимит параллельных вызовов.
- Пропущенный фильтр отчётов о фокусе снимет «ждёт» при фокусе панели.
- Поведение `--settings` у Claude Code может меняться между версиями.

## Решения (2026-10-27)

1. **Роли** — отдельные шаблоны; сессия, созданная из роли, привязана к ней.
2. **`Stop`** → waiting; review — только при открытом PR на ревью или выходе с изменениями.
6. **Ветка `ui-redesign`** удалена.
7. **Лимит памяти** — бюджетов у проектов нет; лимит сессии заменяет лимит профиля.
8. **Проверка 10 с тишины** удаляется.
3. **Хуки** — через `--settings` при запуске из protoagent.
4. **Хоткеи** — Alt ↑↓ сессии только вне терминала (в терминале — фокус панелей, как сейчас),
   Alt+Shift ↑↓ везде; следующая ждущая — Ctrl Shift J.
5. **Peek** — с цветами (отрезки со стилем, `rich_text`), +1 день к пункту 4.
9. **Масштаб** — настройка 90 / 100 / 115 / 130 %, по умолчанию 100 %.
