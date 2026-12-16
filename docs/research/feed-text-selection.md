# Text Selection in `feed` Mode (Research and Implementation Plan)

## Context and Problem

In `protoagent`, the headless session feed (`crates/ui/src/views/feed/`) is rendered using `iced::widget::text` and `iced::widget::rich_text` (`iced 0.14.0`). In `iced 0.14.0`, these widgets do not support mouse text selection.

Currently, as a workaround in [mod.rs](../../crates/ui/src/views/feed/mod.rs) and [tool.rs](../../crates/ui/src/views/feed/tool.rs), a `Select` / `Done` button (`TermMsg::FeedSelectToggle` / `FeedSelectAction` and the `TermScreen::selecting` field) swaps a block for a `readonly_editor`. This is awkward: you cannot simply drag across text or select a span across multiple paragraphs/messages.

**Goal**: replace the temporary `Select`/`Done` mode with native mouse text selection in the `feed` view supporting cross-block selection and copying via `Cmd+C` / `Ctrl+Shift+C`.

## `iced` Ecosystem Research

1. **Halloy (IRC client on `iced`)** — main production reference for a chat feed:
   - Custom `selectable_text` / `selectable_rich_text` widgets built on `iced_core::text::Paragraph`.
   - Cross-block selection (across multiple messages, paragraphs, lists) implemented via `iced::advanced::widget::Operation` (top-down widget tree traversal to collect selected text on copy).
   - Short click without drag preserves clickable links and buttons.
2. **`iced_selection`** (`~pml68/iced_selection`, crates.io):
   - Reference implementations of `text.rs`, `text/rich.rs`, `markdown.rs` on top of `Paragraph`.
   - Known limitations: highlight inaccuracies on wrapped lines and triple-click. Not added as a dependency; used as a reference.
3. **`iced 0.14.0` (`iced::advanced::graphics::text::Paragraph` + `cosmic_text`)**:
   - Inspecting `iced_graphics` sources showed that the `iced_core::text::Paragraph` trait is insufficient for multi-line and wrapped blocks:
     - `Paragraph::hit_test(point)` returns `Hit::CharOffset(cursor.index)` and **drops `cursor.line`** (breaks on multi-line blocks with `\n`, e.g., `code_block`).
     - `Paragraph::grapheme_position(line, index)` takes a visual `layout_run` index and grapheme index within it, but the trait exposes neither the number of visual lines nor wrap boundaries.
   - Meanwhile, with the `advanced` feature in `iced 0.14`, `iced::advanced::graphics::text::Paragraph` (with `pub fn buffer(&self) -> &cosmic_text::Buffer`) and `iced::advanced::graphics::text::cosmic_text` are publicly re-exported.
   - Direct access to `cosmic_text::Buffer` gives `buffer.hit(x, y) -> Option<cosmic_text::Cursor>` (with `line`, `index`, and `affinity`) and `buffer.layout_runs()` with `run.highlight(start, end) -> Option<(f32, f32)>` — exact highlight rectangles for word-wrap, multi-line blocks, and UTF-8/emoji with no new dependencies.
   - `Operation<T>: Send` supports `traverse`, `container`, `custom`, and `finish` — enough to collect selected text across the widget tree.
   - [crates/ui/Cargo.toml](../../crates/ui/Cargo.toml) already includes `iced = { version = "0.14", features = ["advanced", ...] }`, `arboard = "3"`, and `iced_test = "0.14"` (in `dev-dependencies`).

## Solution Architecture

Implementing the Halloy pattern with no `unsafe`, no new dependencies, and no `unwrap()` in production code.

### 1. Pure Geometry and Slicing (`crates/ui/src/views/feed/selectable.rs`)

```rust
/// Active selection range in content coordinates (inside `scrollable`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SelectionRange {
    pub anchor: Point,
    pub focus: Point,
}

impl SelectionRange {
    /// Normalizes (top-left -> bottom-right) in reading order (Y, then X).
    pub fn ordered(self) -> (Point, Point) { ... }

    /// Whether the selection is empty (points coincide).
    pub fn is_empty(self) -> bool { ... }
}
```

- `SelectionRange` is passed by value (`Copy`).
- Indices within a paragraph are valid UTF-8 byte boundaries (`Range<usize>`), validated via `is_char_boundary` / `char_indices`.
- Helpers:
  - `word_bounds(text: &str, byte_idx: usize) -> Range<usize>` — word selection on double click (`ch.is_alphanumeric() || ch == '_'`).
  - `line_bounds(text: &str, byte_idx: usize) -> Range<usize>` — line/paragraph selection on triple click.
  - `safe_slice(text: &str, range: Range<usize>) -> &str` — clamping and alignment to UTF-8 character boundaries.

### 2. `SelectableRich<'a, Link, M>` Widget

Thin counterpart to `iced::widget::rich_text` on `iced::advanced::Widget`:
- Accepts `spans: Vec<Span<'a, Link>>`, `selection: Option<SelectionRange>`, `size`, `line_height`, `color`, `wrapping`, optional `on_link_click`.
- In `tree::State`, stores:
  - cached `Paragraph` (`iced_graphics::text::Paragraph`), updated only when text, styles, or `bounds` width change;
  - `flat_text: String` — concatenated text of all `Span`s for fast and safe slicing on copy;
  - `hovered_link: Option<usize>` (for `Interaction::Pointer` cursor over links and `Interaction::Text` over plain text).
- In `draw()`:
  - converts `SelectionRange::ordered()` to widget-local coordinates (relative to `layout.bounds().position()`);
  - if `bounds` intersects the selection range vertically, computes `(start_cursor, end_cursor)` of type `cosmic_text::Cursor` via `paragraph.buffer().hit(x, y)` (or start of first / end of last line of the buffer if selection extends above/below the widget);
  - iterates `paragraph.buffer().layout_runs()` and for each `run` where `run.highlight(start_cursor, end_cursor)` returns `Some((x, w))`, draws a highlight rectangle (`x`, `run.line_top`, `w`, `run.line_height`) via `renderer.fill_quad(...)` **before** `renderer.fill_paragraph(...)`.
- In `update()`:
  - click with displacement `< 4.0px` falls through to `on_link_click` via `Paragraph::hit_span(local_pos)`.
- In `operate()`:
  - handles `CollectSelection` via `Operation::custom`, appending its selected slice (`safe_slice(&state.flat_text, start..end)`) to the collector buffer (with `\n` separator between blocks).

### 3. Coordinator Container `SelectionArea<'a, M>`

Wraps `feed_col` **inside** `scrollable` in [crates/ui/src/views/feed/mod.rs](../../crates/ui/src/views/feed/mod.rs):
- Being inside `scrollable` guarantees the cursor is already translated by `scroll_offset` (`cursor_position + translation` in `iced_widget::scrollable`), so selection does not drift when scrolling.
- **Dragging past `scrollable` bounds**: when a held cursor leaves the viewport, `scrollable` passes `Cursor::Levitating(point + translation)`. In this state `cursor.position_in(bounds)` returns `None`, so during an active drag (`state.dragging == true`), `cursor.position()` is used to update `focus`.
- Bound to `SessionKey` (or panel `widget::Id`) so that in split panes `CollectSelection` traverses only the active pane.
- Stores drag state in local `tree::State` (`dragging: bool`, `press_origin: Option<Point>`, click counter and timer for double/triple click).
- Handles events:
  - `ButtonPressed(Left)` → records `anchor`, clears old selection; **does not consume** the event so buttons (`Copy`, `Allow`, tool collapse) and links keep working.
  - `CursorMoved` with LMB held (distance `>= 4.0px`) → updates `focus` and emits `TermMsg::FeedSelect(session, Some(range))`.
  - `ButtonReleased(Left)` → ends drag; if distance `< 4.0px`, selection stays cleared.
  - Double click → word selection.
  - Triple click → line/paragraph selection.
  - `Escape` → clears selection (`TermMsg::FeedSelect(session, None)`).
- In `operate()`: if `CollectSelection` targets another pane, skips descending into the child tree (`traverse` is skipped).

### 4. Integration with `TermScreen`, `TermMsg`, and `TermMsg::Copy`

- In [crates/ui/src/workspace.rs](../../crates/ui/src/workspace.rs) (`TermScreen`):
  - **Remove** field `pub selecting: HashMap<String, iced::widget::text_editor::Content>`.
  - **Add** field `pub feed_selection: Option<SelectionRange>`.
- In [crates/ui/src/app/term.rs](../../crates/ui/src/app/term.rs) (`TermMsg`):
  - **Remove** `FeedSelectToggle` and `FeedSelectAction` (and their handlers in [crates/ui/src/app/term/feed_cards.rs](../../crates/ui/src/app/term/feed_cards.rs)).
  - **Add**:
    - `FeedSelect(SessionKey, Option<SelectionRange>)` — updates `pane.feed_selection`.
    - `FeedSelectionCollected(Option<String>)` — puts collected text into clipboard via `super::window::set_clipboard(text)` and calls `self.push_event("selection copied", None)`.
- In `TermMsg::Copy` ([crates/ui/src/app/term.rs](../../crates/ui/src/app/term.rs)):
  - Check the active pane (`self.ws.focused()`):
    - if the pane has `feed_selection.is_some()`, run `iced::widget::operate(CollectSelection::new(session_key))` → `Task::map(TermMsg::FeedSelectionCollected)`;
    - otherwise keep existing behavior for PTY sessions (`selection_text()`).

## File Change Plan

### Phase 1 (main — native selection and removing `Select`/`Done`)

1. **`crates/ui/src/views/feed/selectable.rs`** *(new)*:
   - `SelectionRange`, `SelectableRich`, `selectable_rich(...)`, `SelectionArea`, `selection_area(...)`, `CollectSelection` (`Operation<Option<String>>`), helpers `word_bounds`, `line_bounds`, `safe_slice`.
2. **`crates/ui/src/workspace.rs`**:
   - replace `selecting: HashMap<String, text_editor::Content>` with `feed_selection: Option<SelectionRange>`.
3. **`crates/ui/src/app/term.rs` and `crates/ui/src/app/term/feed_cards.rs`**:
   - remove `FeedSelectToggle` / `FeedSelectAction`;
   - add `FeedSelect` and `FeedSelectionCollected`;
   - support `feed` branch in `TermMsg::Copy`.
4. **`crates/ui/src/views/feed/mod.rs`**:
   - add `pub(crate) mod selectable;`;
   - wrap `feed_col` in `SelectionArea` inside `scrollable`;
   - replace `rich_text(user_message_spans(q))` (queued messages) with `selectable_rich`;
   - in `assistant_text`, remove `Select`/`Done` button and `readonly_editor`, keep `Copy` and `render_blocks(...)`;
   - pass `pane.feed_selection` down to child renderers (`render_blocks`, `items`, `tool`, `permission`).
5. **`crates/ui/src/views/feed/markdown.rs`**:
   - replace `rich_text` in `render_inlines` and `code_block` with `selectable_rich`, passing `selection: Option<SelectionRange>`.
6. **`crates/ui/src/views/feed/items.rs`**:
   - replace `rich_text(user_message_spans(text))` with `selectable_rich`.
7. **`crates/ui/src/views/feed/tool.rs`**:
   - replace `rich_text(bash_spans(&cmd))` with `selectable_rich`;
   - remove `Select`/`Done` button and `readonly_editor` branch in tool output (render tool output via `selectable_rich`).
8. **`crates/ui/src/views/feed/permission.rs`**:
   - replace `rich_text(bash_spans(&target))` with `selectable_rich`.

### Phase 2 (follow-up)

9. **`crates/ui/src/views/feed/diff.rs`**:
   - migrate diff card lines (unified and split) to `selectable_rich` so code can be selected directly inside diffs.

## Edge Cases

- **UTF-8 / Cyrillic / emoji**: map `hit_test` index to a valid byte boundary (`char_indices` / `is_char_boundary`), no raw `&s[a..b]` slices.
- **Word-wrap**: separate `Rectangle` per visual line between `start_line` and `end_line`.
- **Streaming (`feed.partial`)**: clamp indices to current `flat_text` length, no `unwrap()`.
- **Split panes**: `CollectSelection` filters by `SessionKey` in `SelectionArea` so text is not collected from inactive panes.
- **Interactive elements inside the feed**: short click (`< 4.0px`) is not intercepted by `SelectionArea`, so links (`on_link_click`), `Copy` buttons, tool collapses, and permission buttons work unchanged.
- **Scrolling**: `SelectionArea` is inside `scrollable`, so `SelectionRange` coordinates are scroll-invariant.

## Validation

- **Unit tests in `crates/ui/src/views/feed/selectable.rs`**:
  - `SelectionRange::ordered()` (forward and backward drag, horizontal and vertical);
  - `word_bounds` (Latin, Cyrillic, `snake_case`, punctuation, line boundaries);
  - `safe_slice` (multi-byte UTF-8 characters, emoji, out-of-bounds indices during streaming).
- **Integration UI test on `iced_test::Simulator`** (following [crates/ui/src/main_tests/snapshots.rs](../../crates/ui/src/main_tests/snapshots.rs)):
  - render two `SelectableRich` paragraphs inside `SelectionArea`;
  - simulate mouse drag across both paragraphs;
  - run `CollectSelection` and verify the collected string;
  - verify short click on a link (`on_link_click` fires, no selection is created).
- **Pre-submission checks**:
  ```sh
  cargo fmt --check
  cargo clippy --all-targets --all-features
  cargo test -p protoagent-ui
  ```
