# Исследование: конкуренты, терминальные движки, UI (2026-10-25)

Срез рынка и технологий на октябрь 2026 и что из этого берём. Часть источников —
блоги конкурентов (Superset, Nimbalyst и др.), даты местами расходятся.

---

## 1. Что берём у других (backlog)

| # | Идея | Откуда | Как ложится на protoagent |
|---|---|---|---|
| 1 | **Модель внимания**: статус сессии «работает / ждёт ввода / готово / ошибка», очередь непрочитанного, хоткей «следующая ждущая», кольцо на панели, последнее сообщение агента в рельсе | cmux, iTerm2 3.7, Claude Code desktop | источник статуса — хуки Claude Code, OSC 9 / 777 / 9;4, фолбэк — эвристика по выводу |
| 2 | **Метаданные в рельсе**: ветка, статус PR, слушающие порты, cwd | cmux | продолжение экстракции артефактов |
| 3 | **Worktree на задание** в один клик + setup-хуки, копирование gitignored-файлов (`.env`) | Superset (`.superset/config.json`), Claude Code (`.worktreeinclude`) | опционально; уже в backlog PLAN §6 |
| 4 | **Diff-review → PR**: просмотр изменений сессии, инлайн-комментарии, создание PR | Conductor, Claude Code desktop, Superset | главный рабочий цикл у конкурентов |
| 5 | **Публичный API демона**: CLI/сокет/MCP — агенты и скрипты создают сессии, шлют ввод | opencode 2.0 (OpenAPI), cmux (socket CLI), Superset (MCP) | протокол уже есть, нужен MCP-фасад и документация |
| 6 | **Телефон: просмотр + ответ** (read-only статус + поле ответа, push) | iTerm2 Buddy (E2E relay), VibeTunnel + Tailscale, Cursor iOS | ложится на fleet (M6) и подписки |
| 7 | **Запись сессии** (asciinema) для воспроизведения и аудита | VibeTunnel | лог демона уже есть — нужен экспорт/плеер |
| 8 | **Kanban / задачи** как опциональный вид, не ядро | Vibe Kanban, Nimbalyst | поверх assignments |

## 2. Чем отличаемся (держать в фокусе)

- **Демон с живыми PTY для любого CLI-агента.** cmux не сохраняет процессы при
  рестарте; Superset — Electron; opencode 2.0 — только opencode; Wave — только SSH.
- **Бюджеты и учёт ресурсов по сессиям** — в категории этого нет ни у кого.
- **Журнал артефактов на сессию** («что сделал агент»).
- **Self-hosted fleet** на своих машинах, любые агенты — вместо облака одного вендора
  (Claude web, Cursor Cloud, Warp Factories, Conductor Cloud). Закрытие Terragon
  (02.2026) показывает риск хостинговой оркестрации.
- **Риск:** Claude Code desktop бесплатно даёт параллельные сессии, worktree, статусы,
  SSH/облако. Наш аргумент — агент-агностичность, нативность, живучесть, бюджеты, fleet.

## 3. Ландшафт

**Терминалы:** Warp (клиент AGPL с 04.2026, агенты за кредиты), Ghostty 1.3
(libghostty, уведомления, OSC 9;4), WezTerm (мультиплексор, detach), Kitty (графика),
iTerm2 3.7 (Buddy, статус-точки Claude Code), Wave (durable SSH, Electron),
Zed (протокол ACP), Alacritty, Rio, Tabby.

**Оркестраторы:** Claude Code desktop, Conductor (macOS, закрыт), Superset (Electron,
Apache), cmux (macOS, Swift + libghostty), opencode 2.0 (общий сервер), Agent Deck и
Claude Squad (TUI на tmux), Sculptor (Imbue), Emdash, VibeTunnel. Сошли со сцены:
Crystal (→ Nimbalyst), Vibe Kanban (компания закрыта), Terragon (закрыт).

## 4. Технологии: решения и триггеры

### Терминальный движок — остаёмся на `alacritty_terminal`

| Движок | Kitty keyboard | Картинки | Статус |
|---|---|---|---|
| alacritty_terminal (у нас 0.25) | только флаги, кодировщик — свой | нет | 0.26 (04.2026), ~1 релиз/год |
| libghostty-vt | встроен (клавиши + мышь) | kitty graphics | без стабильного релиза, нужен Zig |
| wezterm-term / termwiz | да | да | crates.io заморожен с 03.2025 |
| rio-backend, vt100, libvterm, GNOME VTE | — | — | не подходят |

Соответствие стандартам (terminfo.dev): Alacritty 61%, Ghostty 91%.

**Сделать:**
- [ ] alacritty_terminal 0.25 → 0.26 (ломающий `ExitStatus`)
- [ ] кодировщик kitty keyboard (`CSI … u` по флагам `TermMode`) — Shift+Enter, Alt-сочетания в TUI агентов
- [x] synchronized output (DEC 2026) переживает границы чанков (`termworker.rs`, дедлайн без ESU)
- правило: типы движка не выходят за `termw.rs` / `termw/gpu.rs`

**Триггеры перехода на libghostty-vt:** стабильный релиз (ожидается с Ghostty 1.4),
агенты выводят картинки, нужен kitty clipboard. Переход — пин на коммит, alacritty
остаётся запасным бэкендом (как у Paneflow).

### UI — остаёмся на iced

Детальный план GPU-рендера терминала — `components/terminal-render.md`.

- [x] iced 0.13 → 0.14: перерисовка по изменениям, профайлер (IME — не сделан)
- [x] рендер сетки терминала: canvas `fill_text` → `shader`-виджет (атлас глифов,
      instanced-отрисовка фонов и глифов; кадр пересобирается только при новом содержимом)
- iced 0.15 — доступность (a11y), wgpu 30

**Не переходим:** gpui (официальный crate заброшен, живёт форками), egui
(immediate mode против большой сетки), Slint/Xilem/Makepad/Blitz/Floem (нет
терминала), Electron/Tauri (противоречит «ноль HTML»). Нативная оболочка в стиле
Ghostty — только если после порта на macOS iced окажется недостаточно нативным
(меню, IME, VoiceOver).

---

## Источники

- cmux: https://github.com/manaflow-ai/cmux
- Superset: https://github.com/superset-sh/superset
- opencode 2.0: https://aitoolsreview.co.uk/insights/opencode-2-0-shared-service
- Agent Deck: https://github.com/asheshgoplani/agent-deck
- VibeTunnel: https://github.com/amantus-ai/vibetunnel
- Обзор оркестраторов: https://github.com/andyrewlee/awesome-agent-orchestrators
- Ghostty 1.3: https://ghostty.org/docs/install/release-notes/1-3-0
- libghostty: https://mitchellh.com/writing/libghostty-is-coming, https://github.com/Uzaaft/libghostty-rs
- alacritty_terminal: https://github.com/alacritty/alacritty/blob/master/alacritty_terminal/CHANGELOG.md
- Kitty keyboard в Zed: https://github.com/zed-industries/zed/discussions/29756
- Conformance: https://terminfo.dev/compare/alacritty-vs-ghostty
- Paneflow (переход на libghostty): https://paneflow.dev/blog/libghostty-linux
- iced 0.14: https://github.com/iced-rs/iced/releases/tag/0.14.0
- iced_term: https://github.com/Harzu/iced_term
- Warp: https://github.com/warpdotdev/warp
