# Core: реализация, бюджеты, артефакты (статус v1.4)

Документ описывает фактическое состояние ядра (`crates/{protocol,daemon,core,cli,ui}`)
после завершения M2-добивки и что осталось.

---

## 1. Что реализовано

### 1.1. Профили агентов (3.4a) — ✅

- Встроенные `claude` и `opencode` — TOML в бинаре (`profiles.rs`)
- Слои: builtin ← `~/.protoagent/agents.d/*.toml` ← `<проект>/.protoagent/agents.d/*.toml`
- Поля: `launch`, `resume` (шаблоны `{session_id}`), `env`, `detect` (sqlite |
  file-glob | none), `budgets`, `extract`
- Плейсхолдеры: `{session_id}`, `{workdir}`, `{claude_dir}`, `{dir_dash}`, `~`
- Новый агент = новый TOML, без кода

### 1.2. Детекторы session id (3.3) — ✅

| Профиль | Snapshot | Discover |
|---|---|---|
| claude | новейший `*.jsonl` (mtime) в `~/.claude/projects/<dir-dash>/` | новый файл, `mtime > snapshot` |
| opencode | `MAX(time_created)` из sqlite (read-only) | `id` c `time_created > snapshot` |

Discovery делает **клиент** после запуска (демон не блокируется).

### 1.3. Бюджеты ресурсов (4.5.2) — ✅ (`core/src/budgets.rs`)

| Режим | Условие | Поведение |
|---|---|---|
| `cgroup` | memory+pids контроллеры в user-срезе + systemd-run | `systemd-run --user --scope -p MemoryMax -p MemoryHigh(80%) -p PIDsMax` |
| `prlimit` | prlimit в PATH, cgroup нет | `prlimit --nproc` (только pids) |
| `none` | ничего | лимиты не применяются, **учёт работает всегда** |

- Конфиг в профиле: `memory_max = "none" | "2G"`, `pids_max`
- Режим наблюдения: `"none"` → демойд пишет пики `VmHWM` в `<id>.stats.json`,
  дашборд показывает бейдж «пик N МБ» для подбора лимита
- Детект режима кешируется; `health.budget_mode` — реальное значение

### 1.4. Экстракция артефактов (3.4b) — ✅

- Tap в ридере сессии: ANSI-strip (state machine) → построчный буфер → RegexSet
- Встроенные: URL, GitHub PR, GitHub issue, TODO/FIXME с file:line
- Пользовательские паттерны — в профиле (`[extract] patterns`)
- Хранение: `<id>.extracted.json`, дедуп по нормализованному тексту,
  cap 500 (LRU по last_seen), flush каждые 5с и при завершении
- Дашборд: панель «Артефакты», чипы `[PR] [issue] [link]`, клик → `xdg-open`

### 1.5. Cursor attach (4.7) — ✅ базово

- `attach {after_off}` — сервер читает активный лог с оффсета
- Оффсет протух (ротация/пересоздание) → `Gap` + полный tail
- Клиентский `AttachStream.cursor` копит байты вывода — готов для
  авто-переподключения UI (M6 углубит: cursor по всем сегментам)

### 1.6. Signal — ✅

`Request::Signal{name, sig}` → `killpg(группа, sig)`. CLI: `protoagent signal <name> [sig]`.

### 1.7. sync — ✅

`protoagent sync` → reconcile индекса: файл пропал → запись удаляется;
поля обновляются из файлов. flock + атомарная запись.

---

## 2. Ротация логов (исправлено в v1.4)

Сегменты: `<id>.log` (активный) → `<id>.log.1` → `.log.2` → `.log.3`
(64МБ каждый, старые вытесняются). Миграция старого именования `.log.0 → .log`
выполняется демоном при старте. Cursor валиден в пределах активного сегмента.

---

## 3. Автотесты

`cargo test -p protoagent-core`: парсинг размеров, обёртки бюджетов — 4 passed.
Интеграционные сценарии (start/echo/input/resize/stop, гигабайт-поток, зомби)
покрыты спайками `crates/spike` (sp-input, sp-zombies, sp-interop, sp-cgroup)
и переносятся в `cargo test` по мере стабилизации API.

---

## 4. Осталось до полного покрытия плана

| Пункт | Где по плану | Статус |
|---|---|---|
| Артефакты через протокол для fleet | 4.7 | экшен `Artifacts` есть; WAN-стриминг — M6 |
| Авто-reconnect UI с cursor | 4.7 | курсор в клиенте есть; цикл reconnect в UI — backlog |
| Панель артефактов с фильтрами | backlog | базовая панель готова |
| Auto-tuning бюджетов (p95) | backlog | — |
| CI-инварианты 4.5.7 в cargo test | M1/M5 | спайки покрывают; перенос в cargo test |
