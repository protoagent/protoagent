# Выделение текста в `feed`-режиме (ресерч и план реализации)

## Контекст и проблема

В `protoagent` лента headless-сессии (`crates/ui/src/views/feed/`) рендерится виджетами `iced::widget::text` и `iced::widget::rich_text` (`iced 0.14.0`). В `iced 0.14.0` эти виджеты не поддерживают выделение текста мышью.

Сейчас в качестве временного решения в [mod.rs](../../crates/ui/src/views/feed/mod.rs) и [tool.rs](../../crates/ui/src/views/feed/tool.rs) используется кнопка `Select` / `Done` (`TermMsg::FeedSelectToggle` / `FeedSelectAction` и поле `TermScreen::selecting`), которая подменяет блок на `readonly_editor`. Это неудобно: нельзя просто провести мышью по тексту или выделить фрагмент сразу через несколько абзацев/сообщений.

**Цель**: заменить временный режим `Select`/`Done` на нативное выделение текста мышью в ленте `feed` с поддержкой кросс-блочного выделения и копирования по `Cmd+C` / `Ctrl+Shift+C`.

## Ресерч экосистемы `iced`

1. **Halloy (IRC-клиент на `iced`)** — основной боевой референс для чат-ленты:
   - Свои виджеты `selectable_text` / `selectable_rich_text` поверх `iced_core::text::Paragraph`.
   - Кросс-блочное выделение (через несколько сообщений, абзацев, списков) реализовано через `iced::advanced::widget::Operation` (обход дерева виджетов сверху вниз для сбора выделенного текста при копировании).
   - Короткий клик без драга сохраняет работу кликабельных ссылок и кнопок.
2. **`iced_selection`** (`~pml68/iced_selection`, crates.io):
   - Референсные реализации `text.rs`, `text/rich.rs`, `markdown.rs` поверх `Paragraph`.
   - Известные ограничения: неточности подсветки на переносимых (wrapped) строках и при тройном клике. Как готовую зависимость не подключаем, используем как ориентир.
3. **`iced 0.14.0` (`iced::advanced::graphics::text::Paragraph` + `cosmic_text`)**:
   - Проверка исходников `iced_graphics` показала, что трейта `iced_core::text::Paragraph` недостаточно для многострочных и переносимых блоков:
     - `Paragraph::hit_test(point)` возвращает `Hit::CharOffset(cursor.index)` и **отбрасывает `cursor.line`** (ломается на многострочных блоках с `\n`, например `code_block`).
     - `Paragraph::grapheme_position(line, index)` принимает индекс визуального `layout_run` и индекс графемы внутри него, но трейт не отдаёт ни число визуальных строк, ни границы переносов.
   - При этом с фичей `advanced` в `iced 0.14` публично реэкспортированы `iced::advanced::graphics::text::Paragraph` (с методом `pub fn buffer(&self) -> &cosmic_text::Buffer`) и `iced::advanced::graphics::text::cosmic_text`.
   - Прямой доступ к `cosmic_text::Buffer` даёт `buffer.hit(x, y) -> Option<cosmic_text::Cursor>` (с `line`, `index` и `affinity`) и `buffer.layout_runs()` с методом `run.highlight(start, end) -> Option<(f32, f32)>` — точные прямоугольники подсветки для word-wrap, многострочных блоков и UTF-8/эмодзи без новых зависимостей.
   - `Operation<T>: Send` поддерживает `traverse`, `container`, `custom` и `finish` — этого достаточно для сбора выделенного текста по дереву виджетов.
   - В [crates/ui/Cargo.toml](../../crates/ui/Cargo.toml) уже подключены `iced = { version = "0.14", features = ["advanced", ...] }`, `arboard = "3"` и `iced_test = "0.14"` (в `dev-dependencies`).

## Архитектура решения

Реализуем паттерн Halloy без `unsafe`, без новых зависимостей и без `unwrap()` в продакшн-коде.

### 1. Чистая геометрия и нарезка (`crates/ui/src/views/feed/selectable.rs`)

```rust
/// Активный диапазон выделения в координатах контента (внутри `scrollable`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SelectionRange {
    pub anchor: Point,
    pub focus: Point,
}

impl SelectionRange {
    /// Нормализует (top-left -> bottom-right) по порядку чтения (Y, затем X).
    pub fn ordered(self) -> (Point, Point) { ... }

    /// Пустое ли выделение (точки совпадают).
    pub fn is_empty(self) -> bool { ... }
}
```

- `SelectionRange` передаётся по значению (`Copy`).
- Индексы внутри абзаца — валидные байтовые границы UTF-8 (`Range<usize>`), проверяемые через `is_char_boundary` / `char_indices`.
- Хелперы:
  - `word_bounds(text: &str, byte_idx: usize) -> Range<usize>` — выделение слова при двойном клике (`ch.is_alphanumeric() || ch == '_'`).
  - `line_bounds(text: &str, byte_idx: usize) -> Range<usize>` — выделение строки/абзаца при тройном клике.
  - `safe_slice(text: &str, range: Range<usize>) -> &str` — клэмпинг и выравнивание по границам символов UTF-8.

### 2. Виджет `SelectableRich<'a, Link, M>`

Тонкий аналог `iced::widget::rich_text` на `iced::advanced::Widget`:
- Принимает `spans: Vec<Span<'a, Link>>`, `selection: Option<SelectionRange>`, `size`, `line_height`, `color`, `wrapping`, опциональный `on_link_click`.
- В `tree::State` хранит:
  - кэшированный `Paragraph` (`iced_graphics::text::Paragraph`), обновляется только при изменении текста, стилей или ширины `bounds`;
  - `flat_text: String` — склеенный текст всех `Span` для быстрого и безопасного извлечения среза при копировании;
  - `hovered_link: Option<usize>` (для курсора `Interaction::Pointer` над ссылками и `Interaction::Text` над обычным текстом).
- В `draw()`:
  - переводит `SelectionRange::ordered()` в локальные координаты виджета (относительно `layout.bounds().position()`);
  - если `bounds` пересекается по Y с диапазоном выделения, вычисляет `(start_cursor, end_cursor)` типа `cosmic_text::Cursor` через `paragraph.buffer().hit(x, y)` (либо начало первой / конец последней строки буфера, если выделение уходит выше/ниже виджета);
  - обходит `paragraph.buffer().layout_runs()` и для каждого `run`, где `run.highlight(start_cursor, end_cursor)` возвращает `Some((x, w))`, рисует прямоугольник подсветки (`x`, `run.line_top`, `w`, `run.line_height`) через `renderer.fill_quad(...)` **до** `renderer.fill_paragraph(...)`.
- В `update()`:
  - клик со смещением `< 4.0px` проваливается в `on_link_click` через `Paragraph::hit_span(local_pos)`.
- В `operate()`:
  - обрабатывает `CollectSelection` через `Operation::custom`, дописывая свой выделенный фрагмент (`safe_slice(&state.flat_text, start..end)`) в буфер сборщика (с разделителем `\n` между блоками).

### 3. Контейнер-координатор `SelectionArea<'a, M>`

Оборачивает `feed_col` **внутри** `scrollable` в [crates/ui/src/views/feed/mod.rs](../../crates/ui/src/views/feed/mod.rs):
- Нахождение внутри `scrollable` гарантирует, что курсор уже транслирован на `scroll_offset` (`cursor_position + translation` в `iced_widget::scrollable`), поэтому выделение не «плывёт» при прокрутке.
- **Нюанс при драге за границы `scrollable`**: когда зажатый курсор уходит за пределы вьюпорта, `scrollable` передаёт `Cursor::Levitating(point + translation)`. В этом состоянии `cursor.position_in(bounds)` возвращает `None`, поэтому во время активного драга (`state.dragging == true`) для обновления `focus` используется `cursor.position()`.
- Привязан к `SessionKey` (или `widget::Id` панели), чтобы при split-панелях `CollectSelection` обходил только активную панель.
- Хранит в локальном `tree::State` состояние драга (`dragging: bool`, `press_origin: Option<Point>`, счётчик и таймер кликов для double/triple click).
- Обрабатывает события:
  - `ButtonPressed(Left)` → фиксирует `anchor`, сбрасывает старое выделение; **не поглощает** событие, чтобы кнопки (`Copy`, `Allow`, сворачивание тулов) и ссылки продолжали работать.
  - `CursorMoved` при зажатой ЛКМ (дистанция `>= 4.0px`) → обновляет `focus` и эмитит `TermMsg::FeedSelect(session, Some(range))`.
  - `ButtonReleased(Left)` → завершает драг; если дистанция `< 4.0px`, выделение остаётся снятым.
  - Двойной клик → выделение слова.
  - Тройной клик → выделение строки/абзаца.
  - `Escape` → снятие выделения (`TermMsg::FeedSelect(session, None)`).
- В `operate()`: если `CollectSelection` адресован другой панели, не спускается в дочернее дерево (`traverse` пропускается).

### 4. Интеграция с `TermScreen`, `TermMsg` и `TermMsg::Copy`

- В [crates/ui/src/workspace.rs](../../crates/ui/src/workspace.rs) (`TermScreen`):
  - **Удалить** поле `pub selecting: HashMap<String, iced::widget::text_editor::Content>`.
  - **Добавить** поле `pub feed_selection: Option<SelectionRange>`.
- В [crates/ui/src/app/term.rs](../../crates/ui/src/app/term.rs) (`TermMsg`):
  - **Удалить** `FeedSelectToggle` и `FeedSelectAction` (и их обработчики в [crates/ui/src/app/term/feed_cards.rs](../../crates/ui/src/app/term/feed_cards.rs)).
  - **Добавить**:
    - `FeedSelect(SessionKey, Option<SelectionRange>)` — обновляет `pane.feed_selection`.
    - `FeedSelectionCollected(Option<String>)` — кладёт собранный текст в буфер обмена через `super::window::set_clipboard(text)` и вызывает `self.push_event("selection copied", None)`.
- В `TermMsg::Copy` ([crates/ui/src/app/term.rs](../../crates/ui/src/app/term.rs)):
  - Проверяем активную панель (`self.ws.focused()`):
    - если у панели есть `feed_selection.is_some()`, запускаем `iced::widget::operate(CollectSelection::new(session_key))` → `Task::map(TermMsg::FeedSelectionCollected)`;
    - иначе сохраняем текущее поведение для PTY-сессий (`selection_text()`).

## План изменений по файлам

### Этап 1 (основной — нативное выделение и удаление `Select`/`Done`)

1. **`crates/ui/src/views/feed/selectable.rs`** *(новый)*:
   - `SelectionRange`, `SelectableRich`, `selectable_rich(...)`, `SelectionArea`, `selection_area(...)`, `CollectSelection` (`Operation<Option<String>>`), хелперы `word_bounds`, `line_bounds`, `safe_slice`.
2. **`crates/ui/src/workspace.rs`**:
   - заменить `selecting: HashMap<String, text_editor::Content>` на `feed_selection: Option<SelectionRange>`.
3. **`crates/ui/src/app/term.rs` и `crates/ui/src/app/term/feed_cards.rs`**:
   - удалить `FeedSelectToggle` / `FeedSelectAction`;
   - добавить `FeedSelect` и `FeedSelectionCollected`;
   - поддержать `feed`-ветку в `TermMsg::Copy`.
4. **`crates/ui/src/views/feed/mod.rs`**:
   - подключить `pub(crate) mod selectable;`;
   - обернуть `feed_col` в `SelectionArea` внутри `scrollable`;
   - заменить `rich_text(user_message_spans(q))` (queued-сообщения) на `selectable_rich`;
   - в `assistant_text` убрать кнопку `Select`/`Done` и `readonly_editor`, оставить `Copy` и `render_blocks(...)`;
   - прокинуть `pane.feed_selection` в дочерние рендереры (`render_blocks`, `items`, `tool`, `permission`).
5. **`crates/ui/src/views/feed/markdown.rs`**:
   - заменить `rich_text` в `render_inlines` и `code_block` на `selectable_rich` с передачей `selection: Option<SelectionRange>`.
6. **`crates/ui/src/views/feed/items.rs`**:
   - заменить `rich_text(user_message_spans(text))` на `selectable_rich`.
7. **`crates/ui/src/views/feed/tool.rs`**:
   - заменить `rich_text(bash_spans(&cmd))` на `selectable_rich`;
   - убрать кнопку `Select`/`Done` и ветку `readonly_editor` в выводе тула (вывод тула рендерить через `selectable_rich`).
8. **`crates/ui/src/views/feed/permission.rs`**:
   - заменить `rich_text(bash_spans(&target))` на `selectable_rich`.

### Этап 2 (доработка)

9. **`crates/ui/src/views/feed/diff.rs`**:
   - перевести строки diff-карточек (unified и split) на `selectable_rich`, чтобы можно было выделять код прямо внутри диффов.

## Крайние случаи

- **UTF-8 / кириллица / эмодзи**: маппинг индекса из `hit_test` в валидную байтовую границу (`char_indices` / `is_char_boundary`), никаких сырых слайсов `&s[a..b]`.
- **Word-wrap**: отдельный `Rectangle` на каждую визуальную строку между `start_line` и `end_line`.
- **Стриминг (`feed.partial`)**: клэмпинг индексов к актуальной длине `flat_text`, никаких `unwrap()`.
- **Split-панели**: `CollectSelection` фильтрует по `SessionKey` в `SelectionArea`, чтобы не собирать текст из неактивной панели.
- **Интерактивные элементы внутри ленты**: короткий клик (`< 4.0px`) не перехватывается `SelectionArea`, поэтому ссылки (`on_link_click`), кнопки `Copy`, сворачивание тулов и кнопки разрешений работают без изменений.
- **Скролл**: `SelectionArea` находится внутри `scrollable`, поэтому координаты `SelectionRange` инвариантны к прокрутке.

## Валидация

- **Unit-тесты в `crates/ui/src/views/feed/selectable.rs`**:
  - `SelectionRange::ordered()` (прямой и обратный драг, горизонтальный и вертикальный);
  - `word_bounds` (латиница, кириллица, `snake_case`, пунктуация, границы строки);
  - `safe_slice` (многобайтные UTF-8 символы, эмодзи, выход индексов за пределы при стриминге).
- **Интеграционный UI-тест на `iced_test::Simulator`** (по образцу [crates/ui/src/main_tests/snapshots.rs](../../crates/ui/src/main_tests/snapshots.rs)):
  - рендер двух абзацев `SelectableRich` внутри `SelectionArea`;
  - симуляция драга мышью через оба абзаца;
  - прогон `CollectSelection` и проверка собранной строки;
  - проверка короткого клика по ссылке (`on_link_click` срабатывает, выделение не создаётся).
- **Проверки перед сдачей**:
  ```sh
  cargo fmt --check
  cargo clippy --all-targets --all-features
  cargo test -p protoagent-ui
  ```
