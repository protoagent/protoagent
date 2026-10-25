# Задание: UI v1.1 — реализация (каркас, General, ad-hoc, палитра)

Версия: 1.0 (2026-10-24)
Статус: ✅ реализовано (2026-10-25), сверено со скриншотами прототипа. Не сделано: runaway-вопрос (демон не детектит runaway).

Дополнено (2026-10-25, «как в Warp»): вкладки и сплиты терминалов (pane_grid:
Ctrl+Shift+D — вправо, Ctrl+Shift+E — вниз, Ctrl+Shift+W — закрыть панель,
Ctrl+Tab / Ctrl+PgUp/PgDn — вкладки, Alt+стрелки — фокус панели, перетаскивание
и ресайз мышью; раскладка восстанавливается из ui.json); редактор ввода внизу
активной панели (Enter — агенту, Shift+Enter — новая строка, ↑/↓ — история,
Esc — в терминал, Ctrl+Shift+I — фокус); выделение мышью (двойной клик — слово,
тройной — строка) и Ctrl+Shift+C; мышь в TUI (SGR/X10, Shift — своё выделение);
Ctrl+клик по ссылке (и перенесённой); курсор по DECSCUSR с миганием; скроллбар;
APP_CURSOR; курсив/подчёркивание/зачёркивание; «Earlier sessions» — разговоры из
хранилищ claude/opencode для папки, Open = resume.
Исполнители: агент (claude / opencode), открыто заданием `9e8a852b` («ui-redesign»)

Источники правды (в порядке приоритета):
1. `docs/ui/prototype.html` — эталон вида и поведения (открыть в браузере,
   состояния: тумблер data/empty внизу справа, сценарии «daemon down» и «runaway»).
2. `docs/ui/SPEC.md` v1.1 — ТЗ: модель сессий, экраны, потоки, приёмка.
3. `docs/PLAN.md` §3.9, §4.5, `docs/components/ui.md` — архитектурные рамки.

Язык UI: **английский**. Комментарии/доки — по конвенции репозитория.

---

## Цель

Довести `crates/ui` от чернового M3/M4 до каркаса уровня Warp по прототипу:
рельс + инспектор + палитра + Home с General + таблица сессий (role/ad-hoc)
+ терминальный экран. Один экран терминала (без сплитов), fleet — только
резерв места в рельсе.

## Не-цели (из SPEC §6)

Сплиты терминалов, редактор кода, web/мобильный, уведомления, шаблоны, worktree.

## Модель данных (новое в v1.1)

- `Assignment` получает маркер `adhoc: bool` (опциональное поле — читается
  как `false` для старых файлов; формат v1 не ломается: серилизация
  `skip_serializing_if = "is_false"`).
- Ad-hoc имя: `quick-<4 hex>`, уникальность в папке обеспечивается суффиксом.
- **General** — псевдо-проект: корень `~/.protoagent/general/`, тот же store
  (`project.json` создаётся автоматически, name = "General"); в `recent.json`
  не попадает, в списке проектов — всегда первым (star + бейдж `default`).
- Pin: `adhoc: true → false`, имя заменяется пользовательским, `agent_session_id`
  и лог не трогаются (просто перезапись JSON).

---

## Этап 1. Токены и тема (фундамент)

**Файлы:** `crates/ui/src/theme.rs` (новый), `crates/ui/src/main.rs`.

- Палитра Tokyo Night как константы (`bg #16161e`, `fg #c0caf5`, `dim #7c7f9e`,
  `faint #565f89`, `blue #7aa2f7`, `green #9ece6a`, `red #f7768e`,
  `yellow #e0af68`, `orange #ff9e64`, `cyan #7dcfff`, `magenta #bb9af7`,
  `border #292e42`) — из прототипа 1:1, никаких цветовых литералов в видах.
- Статусные доты: `running/stopped/failed/oom-killed/restarting/runaway`
  (цвета как в CSS прототипа).
- Плотность compact/comfortable: шкала отступов и размер шрифта, переключение
  из палитры (действие «Density»), состояние в `App`.
- Шрифт: бандл JetBrains Mono Nerd (include_bytes, см. PLAN M5) с фолбэком.

**Приёмка:** ни один `view` не содержит `Color::from_rgb8`; смена плотности
меняет отступы без перезапуска.

## Этап 2. Каркас: header, рельс, статус-бар, инспектор

**Файлы:** `main.rs` (Shell-разметка), новые `rail.rs`, `inspector.rs`,
`statusbar.rs`.

- Разметка: header / [rail | center | inspector] / statusbar (iced `row!`/`column!`).
- Header: логотип, кнопка палитры (`Ctrl P`), `+ New terminal`, `Add project`
  (существующий rfd/zenity-диалог), статус демона (дот; состояния: running /
  restarted / no connection — из `Connection::connect()` результата).
- Рельс: секции Nodes (`local`, приглушено, подпись fleet — M6), Projects
  (General первой + недавние из `recent.json`), Sessions текущего проекта
  (мини-доты + метка `·ad-hoc`). Активные подсветки — как в прототипе.
- Статус-бар: строка последнего события (замена текущему `self.error`) +
  подсказки хоткеев. `toast()` → поле `status_msg` в `App`.
- Инспектор: контейнер с контекстом выбранной сессии; три вкладки
  (этап 7 наполняет). `Ctrl+I` — скрыть/показать, `Ctrl+B` — рельс.
- `Screen` остаётся `Home | Project | Terminal`; каркас рисуется вокруг центра.

**Приёмка:** все экраны прототипа воспроизводятся в каркасе; хоткеи работают
на любом экране; краш/ошибка демона не роняет окно (статус-бар + панель).

## Этап 3. Home: сводка, карточки, General, пустые состояния

**Файлы:** `main.rs` (view_home), `core` — если нужна агрегация.

- Сводка: `N running · N failed · M sessions` по всем проектам из глобального
  индекса (`index.json`, read-only, кэш с poll).
- Карточка General (первая, star, `default`): `+ New terminal` прямо на карточке.
- Карточки недавних: имя/описание/путь/счётчики/opened + `+ New terminal`.
- Папка без маркера → модалка инициализации (имя предзаполнено, существует).
- Пустое состояние: General-карточка остаётся + CTA «Add project… / Open General».

**Приёмка:** SPEC §4.1; от запуска до открытого терминала ≤2 клика.

## Этап 4. Project: полоса New session + таблица

**Файлы:** `main.rs` (view_project), `core/profiles` (уже есть).

- Полоса «New session»: выпадающий список профилей (`profiles::load_all` —
  built-in → `~/.protoagent/agents.d` → проект) + кнопка `Open terminal`.
  Создание: **без имени** — `quick-xxxx`, `adhoc: true`, workdir = проект
  (или General) → сразу `Screen::Terminal` + `ensure`.
- Таблица: колонки Status/Session(+бейдж role|ad-hoc)/Agent/Session id
  (клик — копировать в буфер)/Budget/Artifacts/Opened/Actions.
- Действия: Terminal, ⧉ External (есть), Stop, `⟳ Restart (resume)`
  (выделена для failed/oom-killed), Pin (ad-hoc), ✕ (confirm).
- Budget-бейдж: `no limit · peak N MB` + 💡 → модалка предложения
  (`memory.high/max` по пику, p95+запас) → применение пишет в профиль
  проекта (`agents.d`); применённый — `≤1.2G · peak N MB` (зелёный).
- Артефакты в строке: чипы из `*.extracted.json` (клик → xdg-open через демона).
- Runaway: инлайн-вопрос «Kill / Continue» (статус из health-API, PLAN §4.5.3).

**Приёмка:** SPEC §4.2; создание сессии — ноль форм; poll 2с не мигает
(батч-обновление, `iced::widget::lazy` для списков).

## Этап 5. Terminal: шапка, Pin, фокус, reconnect

**Файлы:** `main.rs` (view_terminal/TermScreen), `termw.rs`.

- Шапка: `← <project>`, имя + бейдж типа, статус соединения
  (connected / session exited (code N) / disconnected — reconnecting…),
  кнопки: Pin (только ad-hoc), Restart, ⧉ External, ⧉ id.
- Pin → модалка имени → перезапись assignment → бейдж меняется на role.
- Фокус в терминал после connect (уже частично есть — проверить).
- Reconnect-полировка по PLAN §3.5: tail-чанки → `tail_end` → reset +
  SIGWINCH ping-pong (rows-1 → rows). Панель «daemon is not responding —
  [Start daemon]» при недоступном сокете (автоподъём уже есть в CLI —
  переиспользовать).

**Приёмка:** SPEC §4.3; выход из приложения и возврат — история на месте;
kill демона → панель → подъём → реконнект без потерь.

## Этап 6. Командная палитра `Ctrl+P`

**Файлы:** `palette.rs` (новый), зависимость `nucleo` (или `fuzzy-matcher`).

- Реестр `Action { id, label, section, hotkey, handler }`; построение списка
  из состояния (экраны, проекты, сессии, действия, вид).
- Секции: Screens / Sessions / Actions / View; **Attention** всплывает первой,
  если есть failed/oom-killed (действие «Restart (resume): …»).
- Fuzzy-фильтр, ↑↓/Enter/Esc, визуал как в прототипе (overlay, список,
  hotkey-хинты).
- Действия: навигация (Home/General/проекты/сессии), new terminal
  (opencode/claude), add project, sync, copy session id, pin, инспектор/рельс/
  плотность.

**Приёмка:** любое действие ≤3 нажатий; палитра не блокирует UI-поток
(фильтрация локальная, без IO).

## Этап 7. Инспектор: Artifacts / Resources / Events

**Файлы:** `inspector.rs`.

- Artifacts: чипы выбранной сессии (`*.extracted.json` через state API),
  счётчики ×N, клик → xdg-open.
- Resources: RSS/peak/pids/oom/скорость/ring из health-API (PLAN §4.5.6);
  индикатор-полоска приближения к лимиту; CTA «💡 suggest budget» (модалка этапа 4).
- Events: журнал (запуск/resume/oom/реконнект) — из событий демона + локальных
  действий; хранится в памяти окна (не персистится в v1).

**Приёмка:** PR-ссылка появляется в инспекторе и в строке таблицы ≤5 с;
значения не дёргаются (обновление батчем с poll).

## Этап 8. Модалки

**Файлы:** `modal.rs` (новый) — единый overlay-механизм (Esc, клик мимо, фокус).

Pin / Delete / Budget / Init — тексты и поведение из прототипа 1:1
(английский). Удаление — явная красная кнопка, имя в тексте.

## Порядок и оценки

| # | Этап | Оценка | Зависит от |
|---|---|---|---|
| 1 | Токены/тема | 0.5 д | — |
| 2 | Каркас | 1 д | 1 |
| 3 | Home + General | 1 д | 2 |
| 4 | Project + ad-hoc + pin | 1.5 д | 2 |
| 5 | Terminal | 1 д | 2 |
| 6 | Палитра | 1 д | 2 |
| 7 | Инспектор | 1 д | 4 |
| 8 | Модалки | 0.5 д | 4 |

## Приёмка всего задания

1. SPEC §7 (все 7 пунктов), включая: `Ctrl+T` → вопрос → ответ без единой формы;
   ad-hoc → Pin без потери session id.
2. `cargo fmt && cargo clippy -- -D warnings && cargo test` — зелёные
   (`scripts/ci.sh`).
3. Unit: редьюсер `update()` на новых Msg (pin/new-terminal/budget);
   snapshot видов Home/Project/Terminal (строковое представление).
4. Ручной прогон прототипа ↔ приложения по чек-листу состояний
   (data/empty, daemon down, runaway) — поведение совпадает.

## Подсказка исполнителю (вставить первым сообщением в сессию)

```
Прочитай docs/ui/TASK.md и docs/ui/SPEC.md, открой эталон
docs/ui/prototype.html (все состояния — тумблер внизу справа).
Начни с этапа 1 (theme.rs), дальше по порядку таблицы. После каждого
этапа — cargo test + ручная сверка вида с прототипом. Ничего вне скоупа
не-целей не делай. Язык UI — английский.
```
