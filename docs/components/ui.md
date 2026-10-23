# Компонент: `ui` — нативный дашборд (iced)

Milestone: M3 (дашборд) / M4 (терминал-экран) / M6 (fleet-рельс)
Зависимости: iced (wgpu), cosmic-text через iced, rfd (диалог папки), core

## Назначение

Нативное окно уровня Warp: без DOM, GPU-рендер, keyboard-first. Один процесс
на окно (изоляция 4.5.1) — краш UI не трогает сессии.

## Каркас (layout)

```
┌───────────────────────────────────────────────────────────┐
│ header: logo · поиск/палитра (Ctrl+P) · [+ Открыть проект]│
├──────────┬────────────────────────────────┬───────────────┤
│ рельс    │ центр:                          │ инспектор:    │
│ ноды     │  home: карточки недавних        │  артефакты    │
│ проекты  │  проект: таблица assignments    │  ресурсы/RSS  │
│ задания  │  терминал: embed-виджет (M4)    │  логи/статусы │
└──────────┴────────────────────────────────┴───────────────┘
```

- Состояния экранов: `Home | Project | Terminal`. Пустые состояния с подсказками
  (переносим опыт web-shell).
- Темы через токены (CSS-подобные константы): dark по умолчанию, dense/comfortable.

## Модель ( Elm-архитектура iced )

```rust
enum Screen { Home, Project(PathBuf), Terminal{node, assignment} }
enum Msg {
  Tick, StateLoaded(ProjectState), OpenProject(PathBuf), PickFolder,
  CreateAssignment{ name, profile }, OpenTerminal(id), BackToProject,
  TermEvent(TermMsg), PaletteMsg(PaletteMsg), …
}
```

- Все IO — через `iced::stream::channel` воркеров (socket/poll), в UI-поток
  только готовые `Msg`. Никаких блокирующих вызовов в update/view.
- Poll статусов: 2с (как в Go); в экране терминала — приостановлен.
- Лок-политика: один `Arc<RwLock<AppState>>` не используется — состояние
  иммутабельно двигается через Msg (предсказуемые перерисовки).

## Командная палитра

- Единый реестр действий (`Action` trait: id, label, hotkey, handler).
- Fuzzy-поиск: `nucleo`/`fuzzy-matcher`.
- Действия: навигация, lifecycle заданий, создание, открытие терминала/окна,
  стоп, удаление (с confirm-модалкой), sync, копирование session id.

## Диалог папки

rfd (xdg-portal через ashpd/zbus — pure Rust) + fallback zenity.
Асинхронно, не блокируя UI.

## Стиль/шрифт

- Бандл JetBrains Mono Nerd (include_bytes) + system UI-font fallback.
- Токены: цвет-палитра из Go-версии (тёмная #16161e-семейство), spacing-шкала.
- Пустые состояния и статусы-доты — как в web-shell (переносим 1:1).

## Производительность

- diff-перерисовки: списки через `iced::widget::lazy`/`vertical_space` с
  идентификаторами; таблица ≤ 100 строк без виртуализации, дальше — окна.
- Обновление статусов — батчем раз в 2с (не по событию).
- Budget кадра: терминал (M4) сам ограничивает свой вклад (см. terminal.md).

## Тесты

- Unit: редьюсер update() на всех Msg (без рендера).
- Snapshot: view() → строковое представление ключевых экранов.
- Ручная приёмка M3: полный цикл без консоли (см. PLAN).
