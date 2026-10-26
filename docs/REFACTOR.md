# План рефакторинга (2026-10-26)

Состояние: `main` после PR #24 (`b0bfbea`), аудит `AUDIT-CODE.md` закрыт целиком. Ориентир —
правила скилла `rust-engineer`: типы вместо строк, ошибки через `Result`, задокументированный
`unsafe`, `fmt`/`clippy --all-targets`/тесты зелёные.

**Чего план сознательно не делает:** переход на async, actor-модель демона, деление на новые
крейты, смена GUI-фреймворка. Архитектура (protocol → core → daemon/ui/cli, поток на соединение и
сессию) для нагрузки «один человек, десяток сессий» правильная; рефакторинг — внутри неё.

## Срез (метрики)

| Крейт | Строк | `unwrap` (из них `lock().unwrap()`) | `unsafe` |
|---|---|---|---|
| protocol | 800 | 0 | 1 |
| core | 2174 | 10 (2) | 4 |
| daemon | 1966 | 51 (39) | 2 |
| cli | 467 | 1 | 0 |
| ui | 8420 | 55 (26) | 2 |

- `cargo fmt --check`: 75 расхождений в 23 файлах; CI нет вовсе.
- `clippy --all-targets`: 1 предупреждение (тест UI).
- Самые длинные функции: `ui::App::handle` — **802 строки** на 83 варианта `Msg`;
  `views::table_row` 185, `daemon::Manager::spawn_session` 185, `views::rail` 178,
  `App::palette_items` 158, `Manager::start_background_tasks` 116, `App::handle_key` 111.
- Строковые «перечисления»: `Profile.detect.kind` (`"sqlite" | "file-glob" | "none"`, 19 мест),
  `Assignment.status` (`"created" | "running" | …`), `index.json` как `serde_json::Value`.

Порядок: фаза 0 обязательна и первая (страховочная сетка), дальше — по пользе.

---

## Фаза 0. Страховочная сетка

- [x] **0.1 `cargo fmt` по всему workspace** — один механический коммит, без правок логики.
  Проверка: `cargo fmt --check` пуст.
- [x] **0.2 CI** — `.github/workflows/ci.yml`: `fmt --check`, `clippy --workspace --all-targets
  -D warnings`, `cargo test --workspace` (Linux; `inv_flood` в debug ~40 с — приемлемо).
  Заодно убрать последнее предупреждение clippy (тест UI, `field_reassign_with_default`).
  Проверка: зелёный прогон на PR.

## Фаза 1. `unsafe` и паники

- [x] **1.1 Один `flock` вместо двух** — `core::store::lock_index` и `daemon::server::acquire_lock`
  оба вручную зовут `libc::flock`. Одна функция в `core::paths` (блокирующая/неблокирующая) с
  `// SAFETY:`; оба места зовут её. Тест: второй неблокирующий захват падает, после drop — успех
  (тест уже есть для демона — перенести).
  *Сделано проще: std `File::lock` / `try_lock` (Rust 1.89, `rust-version` в workspace) — обёртка
  и `unsafe` не нужны.*
- [x] **1.2 `// SAFETY:` на оставшихся `unsafe`** — `sysconf`/`getuid` (`core::stats`),
  `prctl` (`daemon::server`), `kill` (`protocol::client`), `localtime_r` (`ui`). Где std/`nix`
  даёт безопасный аналог — заменить (`nix` уже в зависимостях демона: `getuid`, `kill`, `prctl`).
  *`prctl` → `nix::sys::prctl::set_child_subreaper`; остальные (в крейтах без `nix`) — `SAFETY`.*
- [x] **1.3 Политика паник** — `lock().unwrap()` (67 мест) оставить: отравленный мьютекс =
  баг, падение потока — штатно для crash-only демона; записать это решение в `CLAUDE.md`.
  Прочие `unwrap` в рабочем коде (~50) — заменить на `?` или `expect("причина")`; в тестах — как
  есть. Проверка: `grep` по `src/` без `#[cfg(test)]`.
  *Таких оказалось ~12; остались два `unwrap` в разборе `index.json` — уходят в 4.3.*

## Фаза 2. UI: машина состояний (главная фаза)

`App::handle` — 802 строки, 83 варианта `Msg` в одном `match`. Разрезать **по доменам** вложенными
перечислениями и обработчиками в модулях, по одному PR на домен; логика переносится без
изменений, `view` не трогается.

*Done with a flat `Msg` instead of nested enums: each domain is an `App::handle_<domain>` in `crates/ui/src/app/`, and `handle` dispatches to it with `msg @ (Msg::A(..) | …)`.*

- [x] **2.1 `Msg::Term(TermMsg)`** — `TermOutput`, `TermTailEnd`, `TermConn`, `Term`, `TermKey`,
  `TermPaste`, `TermCopy`, `TermSendRaw`, `Blink` → обработчик в `termworker.rs`/`term.rs`.
- [x] **2.2 `Msg::Pane(PaneMsg)`** — вкладки и панели (`SelectTab`, `CloseTab`, `CycleTab`,
  `Pane*`, `FocusAdjacent`, `SplitPane`, `ClosePane`, `ShowTerminals`) → рядом с `workspace.rs`.
- [x] **2.3 `Msg::Palette(PaletteMsg)`** — 6 вариантов + `palette_items` (158 строк) → `palette.rs`.
- [x] **2.4 `Msg::Modal(ModalMsg)`** — `Modal*`, `CloseModal`, `OpenSettings`, `SetScale`,
  `SetCtrlScroll`, `SetLaunch` → `modal.rs`.
- [x] **2.5 `Msg::Session(SessionMsg)`** — операции с заданиями (`OpenTerminal`, `NewAdhoc`,
  `AdoptSession`, `Stop/Restart/Delete/PinAssignment`, `BudgetApply`, `Sess*`) → `sessions.rs`.
- [x] **2.6 `handle_key` (111 строк)** — таблица хоткеев вместо цепочки `if`: один источник для
  обработчика и для списка в окне настроек (сейчас `modal::HOTKEYS` дублирует обработчик).
  Тест: каждый хоткей из таблицы вызывает свой `Msg`.

Проверка каждого PR: `cargo test -p protoagent-ui`, ручной прогон затронутого домена.
Итог: `handle` ≈ 150 строк диспетчеризации, домены тестируются по отдельности.
*Сделано: после 2.1–2.6 оставалось 371 строка; навигация, демон, вид и окно вынесены туда же
(`app/nav.rs`, `daemon.rs`, `view.rs`, `window.rs`) — `handle` 104 строки, только диспетчеры.*

## Фаза 3. Демон

- [x] **3.1 `spawn_session` (185 строк) → три части**: `build_command` (чистая: профиль, resume
  vs launch, суффикс задания, обёртка бюджетов — **тестируется без PTY**), спавн, поток чтения
  PTY (`spawn_reader`). Тест на `build_command`: resume при существующей сессии, launch с
  назначенным id, суффикс только при свежем запуске.
- [x] **3.2 `start_background_tasks` (116) → `spawn_reaper()` и `spawn_watchdog()`.**
- [x] **3.3 Порядок блокировок задокументировать** в `registry.rs` (`sessions → child`,
  `info → child`, `log → screen`, `log → hub`,
  `spawn_lock` сверху, `assign_lock` — лист) — в doc-комментарии `Registry`.

## Фаза 4. Типы вместо строк в core

- [x] **4.1 `DetectKind` enum** (`Sqlite | FileGlob | None`, serde `kebab-case`) вместо
  `detect.kind: String` — 19 сравнений. Неизвестное значение в профиле — ошибка загрузки профиля
  с понятным текстом (сейчас молча «не детектится»). Тест: профили claude/opencode/`none`.
- [x] **4.2 `AssignmentStatus` enum** для `Assignment.status` (формат файлов тот же, как с
  `Status` в #21). Тест: старые файлы читаются.
- [x] **4.3 Типизированный `index.json`** — `struct Index { version, assignments: Vec<IndexEntry> }`
  вместо `serde_json::Value` в трёх читателях; убирает ручные `idx["assignments"]`.

## Фаза 5. Документация API

- [x] **5.1 Doc-комментарии с примерами** на публичном API `protocol` (фрейминг, `Request`,
  `client::Connection`) и `core::daemon` — как требует скилл; doctests для фрейминга
  (`write_frame`/`read_frame` по кругу).

---

## Оценка

| Фаза | PR | Объём |
|---|---|---|
| 0 | 2 | механика + CI |
| 1 | 2–3 | малый |
| 2 | 6 | крупный перенос, без новой логики |
| 3 | 2 | средний |
| 4 | 3 | средний (формат файлов не меняется) |
| 5 | 1 | малый |

**Риски:** фаза 2 трогает UI без тестов на `view` — каждый PR проверяется руками на своём домене;
фаза 4 меняет типы в файлах на диске — обязательны тесты чтения старых файлов.
