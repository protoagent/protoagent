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
| claude | — | не нужен: id назначается заранее (`claude --session-id <uuid>`, см. ниже) |
| opencode | `MAX(time_created)` из sqlite (read-only) | `id` c `time_created > snapshot` |

- Профиль с `{session_id}` в `launch` (встроенный claude) получает id **от демона**
  при запуске (UUID v4) — он возвращается в `SessionInfo.agent_session_id` и
  пишется в задание. Resume (`resume`-шаблон) — только если агент уже сохранил
  сессию (`detect::session_exists`); иначе тот же id запускается через `launch`.
- Остальные (opencode, file-glob-профили): discovery делает **клиент** после
  запуска; file-glob считает новым только файл, которого не было в снимке.
- `session_id` подставляется в `sh -c` в одинарных кавычках.
- Проектный слой `agents.d` может только **добавлять** профили: переопределить
  builtin/домашний профиль из чужого репозитория нельзя (warning).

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

- Cursor = длина сохранённой истории (все сегменты). `tail_end {offset}` сообщает
  позицию; `AttachStream.cursor` = offset + live-байты после него
- `attach {after_off}` — сервер отдаёт историю после оффсета; оффсет протух
  (ротация вытеснила сегмент или отставание > 512КБ) → `Gap` + полный tail
- Хвост, offset и подписка берутся под локом лога (ридер пишет лог и делает
  broadcast под ним же) — между историей и live нет дыр и дублей
- UI-воркер переподключается с cursor; по `status` показывает «press any key
  to resume» и делает ensure по клавише (или ловит Restart снаружи)
- Медленный подписчик отключается hub-ом (продюсер не ждёт); UI и CLI `attach`
  переподключаются с cursor и добирают пропущенное из лога (протух → `gap` +
  полный хвост, экран сбрасывается)

### 1.6. Signal — ✅

`Request::Signal{name, sig}` → `killpg(группа, sig)`. CLI: `protoagent signal <name> [sig]`.

### 1.7. sync — ✅

`protoagent sync` → reconcile индекса: файл пропал → запись удаляется;
поля обновляются из файлов. flock + атомарная запись.

---

### 1.8. Восстановление сессий (4.5.5) — ✅

- **resume-on-start**: `sessions.json` пишется при каждой смене статуса; при
  SIGTERM демон сохраняет снимок с `running` *до* остановки агентов. Следующий
  старт поднимает бывшие running через `ensure` с тем же session id (id — из
  `SessionInfo.agent_session_id`, иначе из файла задания; задание удалено →
  не поднимаем). Остановленные пользователем/упавшие — не поднимаются.
  Отключение: `PROTOAGENT_RESUME_ON_START=manual`.
- **Обновление демона**: устаревший демон определяется по `/proc/<pid>/exe →
  (deleted)` (бинарь пересобран; работает с демоном любой версии). CLI и UI
  обновляют его сами, если нет running-сессий; иначе — предупреждение / кнопка
  в шапке UI / `protoagent daemon --restart`. Второй демон не отбирает сокет у живого.
- **Discovery session id — в демоне** (фоновый поток, до 10 мин: opencode
  заводит сессию после первого запроса), найденный id пишется в сессию и в
  файл задания — работает и для поднятых при старте сессий.
- **UI открывается там, где был**: `~/.protoagent/ui.json` (экран, проект,
  открытый терминал, рельс/инспектор/плотность); терминал переподключается к
  живой сессии с историей.
- Метрики сессии — по дереву процессов (все с её session id), а не по `sh -c`:
  `rss_kb`, `pids`, `peak_kb`, `out_bytes`, `mem_limit` в ответе `list`.

## 2. Ротация логов (исправлено в v1.4)

Сегменты: `<id>.log` (активный) → `<id>.log.1` → `.log.2` → `.log.3`
(64МБ каждый, старые вытесняются). Миграция старого именования `.log.0 → .log`
выполняется демоном при старте. Cursor валиден в пределах активного сегмента.

Данные задания на диске (JSON, артефакты, статистика, все сегменты лога) —
один список `Store::data_files`: по нему инспектор показывает «Stored data», а
`Store::delete` стирает всё, даже если демон недоступен.

---

## 3. Автотесты

`cargo test --workspace`: core (бюджеты, профили/слои, детект, экстракция,
store/index), daemon e2e (PTY echo/stop/ensure + attach через сокет: tail_end
offset, status, cursor-реконнект без дублей; ротация лога), protocol (фрейминг).
Гигабайт-поток и зомби-инварианты покрыты спайками `crates/spike` (sp-input, sp-zombies, sp-interop, sp-cgroup)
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
