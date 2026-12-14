# Выделение текста в `feed`-режиме (ресерч и план реализации)

## Контекст и проблема

В `protoagent` лента headless-сессии (`crates/ui/src/views/feed/`) рендерится виджетами `iced::widget::text` и `iced::widget::rich_text` (`iced 0.14.0`). В `iced 0.14.0` эти виджеты не поддерживают выделение текста мышью — сейчас пользователю доступны только кнопки копирования (`ICON_COPY`) у сообщений и блоков кода.

## Ресерч экосистемы `iced`

1. **Halloy (IRC-клиент на `iced`)** — основной боевой референс для чат-ленты:
   - Свои виджеты `selectable_text` / `selectable_rich_text` поверх `iced_core::text::Paragraph`.
   - Кросс-блочное выделение (через несколько сообщений, абзацев, списков) реализовано через `iced::advanced::widget::Operation` (обход дерева виджетов сверху вниз для сбора выделенного текста при `Cmd+C` / `Ctrl+C`).
   - Короткий клик без драга сохраняет работу кликабельных ссылок.
2. **`iced_selection`** (`~pml68/iced_selection`, crates.io):
   - Референсные реализации `text.rs`, `text/rich.rs`, `markdown.rs` поверх `Paragraph`.
   - Известные ограничения: неточности подсветки на переносимых (wrapped) строках и при тройном клике. Как готовую зависимость тащить не стоит, но полезно как ориентир.
3. **`iced 0.14.0` (`iced_core::text::Paragraph`)**:
   - Уже содержит нужные примитивы поверх `cosmic-text`: `hit_test(point)`, `grapheme_position(line, index)`, `span_bounds(index)`, `hit_span(point)`.
   - В `crates/ui/Cargo.toml` уже подключены `iced = { version = "0.14", features = ["advanced", ...] }` и `arboard = "3"`.

## Архитектура решения

Реализуем паттерн Halloy без `unsafe`, без лишних зависимостей и без `unwrap()` в продакшн-коде.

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
}
```

- `SelectionRange` передаётся по значению (`Copy`).
- Индексы внутри абзаца — валидные байтовые границы UTF-8 (`Range<usize>`).

### 2. Виджет `SelectableRich<'a, Link, M>`

Тонкий аналог `iced::widget::rich_text` на `iced::advanced::Widget`:
- В `tree::State` хранит:
  - кэшированный `Paragraph` (`iced_graphics::text::Paragraph`), обновляется только при изменении текста/стилей/границ;
  - `flat_text: String` — склеенный текст всех `Span` для быстрого и безопасного извлечения среза при копировании;
  - `hovered_link: Option<usize>`.
- В `draw()`:
  - если `bounds` пересекается по Y с `SelectionRange::ordered()`, вычисляет локальные границы (`hit_test` или начало/конец абзаца, если выделение уходит выше/ниже виджета);
  - для каждой визуальной строки `line in start_line..=end_line` строит прямоугольник подсветки через `grapheme_position` и рисует его через `renderer.fill_quad(...)` **до** `renderer.fill_paragraph(...)`.
- В `update()`:
  - клик со смещением `< 4.0px` проваливается в `on_link_click` через `Paragraph::hit_span(local_pos)`.
- В `operate()`:
  - обрабатывает `CollectSelection` (`widget::Operation`), дописывая свой выделенный фрагмент (`flat_text.get(start..end)`) в буфер сборщика.

### 3. Контейнер-координатор `SelectionArea<'a, M>`

Оборачивает `feed_col` **внутри** `scrollable` в `crates/ui/src/views/feed/mod.rs`:
- Нахождение внутри `scrollable` гарантирует, что `cursor.position_in(layout.bounds())` уже в координатах контента (выделение не «плывёт» при прокрутке).
- Обрабатывает:
  - `ButtonPressed(Left)` → фиксирует `anchor`, сбрасывает старое выделение;
  - `CursorMoved` при зажатой ЛКМ (дистанция `>= 4.0px`) → обновляет `focus`;
  - `ButtonReleased(Left)` → завершает драг;
  - двойной клик → выделение слова (`is_alphanumeric() || ch == '_'`);
  - тройной клик → выделение строки/абзаца;
  - `Escape` → снятие выделения.

### 4. Интеграция с `TermMsg::Copy`

В `crates/ui/src/app/term.rs` (`TermMsg::Copy`):
- Если активная сессия — headless `feed` и есть `feed_selection`:
  - запускаем `iced::widget::operate(CollectSelection::new())` → `TermMsg::FeedSelectionCollected(Option<String>)`;
  - в обработчике `FeedSelectionCollected(Some(text))` вызываем `super::window::set_clipboard(text)` и `self.push_event("selection copied", None)`.
- Для PTY-сессий поведение остаётся прежним (`selection_text()`).

## План изменений по файлам

1. **`crates/ui/src/views/feed/selectable.rs`** *(новый)* — `SelectionRange`, `SelectableRich`, `SelectionArea`, `CollectSelection` (`Operation`), хелперы для многострочных прямоугольников и границ слов.
2. **`crates/ui/src/views/feed/mod.rs`** — подключить `mod selectable;`, обернуть `feed_col` в `SelectionArea`, заменить `rich_text` в 4 точках (`queued`, `user_message`, `bash_spans` x2) на `selectable_rich`.
3. **`crates/ui/src/views/feed/markdown.rs`** — заменить `rich_text` в 2 точках (`render_inlines`, `code_block`) на `selectable_rich`.
4. **`crates/ui/src/app/term.rs` и `TermScreen`** — поле `feed_selection: Option<SelectionRange>`, сообщения `TermMsg::FeedSelect` и `TermMsg::FeedSelectionCollected`, ветка `feed` в `TermMsg::Copy`.
5. **`crates/ui/src/views/feed/diff.rs`** *(2-й этап)* — перевести строки diff-карточек на `selectable_rich`.

## Крайние случаи

- **UTF-8 / кириллица / эмодзи**: маппинг индекса из `hit_test` в валидную байтовую границу (`char_indices` / `is_char_boundary`), никаких сырых слайсов.
- **Word-wrap**: отдельный `Rectangle` на каждую визуальную строку между `start_line` и `end_line`.
- **Стриминг**: клэмпинг индексов к актуальной длине `flat_text`, никаких `unwrap()`.

## Валидация

- Unit-тесты в `selectable.rs`: `SelectionRange::ordered()`, выделение слов (латиница, кириллица, `snake_case`, пунктуация), безопасная нарезка UTF-8.
- Интеграционный UI-тест на `iced_test`: рендер двух абзацев в `SelectionArea`, симуляция драга, прогон `CollectSelection` и проверка итоговой строки.
- Проверки:
  ```sh
  cargo fmt --check
  cargo clippy --all-targets --all-features
  cargo test -p protoagent-ui
  ```
