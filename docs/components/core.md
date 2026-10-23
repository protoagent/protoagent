# Компонент: `core` — задания, профили, детекторы, экстракция

Milestone: M2
Зависимости: serde, toml, rusqlite (bundled), regex/regex-automata, fs2/flock

## Назначение

Библиотека без tokio-зависимостей (работает и в CLI, и в демоне, и тестируется
синхронно): хранилища (assignments/index/recents/project), профили агентов,
детекторы session id, экстракция артефактов, статистика запусков.

## Хранилища

| Сущность | Путь | Формат (заморожен v1) |
|---|---|---|
| Assignment | `<dir>/.protoagent/assignments/<id>.json` | см. PLAN 5 |
| Артефакты | `<dir>/.protoagent/assignments/<id>.extracted.json` | `{kind,text,url,first_seen,last_seen,count}`, cap 500 LRU |
| Статистика | `<dir>/.protoagent/assignments/<id>.stats.json` | запуски: `{started, peak_mem, pids_peak, out_bytes, exit}` (v1.3) |
| Индекс | `~/.protoagent/index.json` | rebuildable, flock + tmp/rename |
| Проект | `<dir>/.protoagent/project.json` | `{name, description}` |
| Recents | `~/.protoagent/recent.json` | cap 20, dedup по path |
| Ноды (M6) | `~/.protoagent/nodes.json` | pairing-информация |

Инварианты: валидация путей (abs/exists/is_dir), id = 8 hex, имена уникальны
в папке; запись — атомарная; индекс — rebuildable (никогда не единственный
источник).

## Профили агентов (TOML, слои)

```
builtin (в бинаре: claude.toml, opencode.toml)
  ← ~/.protoagent/agents.d/*.toml
  ← <dir>/.protoagent/agents.d/*.toml
```

```rust
struct Profile {
  name: String, description: String,
  launch: String, resume: String,          // шаблоны: {session_id}, {workdir}
  env: BTreeMap<String,String>, shell: Option<String>,
  detect: Detect,                          // Sqlite{db,query} | FileGlob{dir,pat} | None
  budgets: Budgets,                        // memory_max: Option<Size> ("none" = учёт без лимита)
  extract: ExtractCfg,                     // вкл/выкл, доп. регэкспы
}
```

Merge-семантика: скаляры — замена; env/extract — union; ошибки слоёв
(невалидный TOML) не валят демона — профиль исключается + warning.
Валидация: обязательные launch/detect; циклы наследования невозможны (нет
наследования — только перезапись полей целиком).

## Детекторы session id

| Kind | Snapshot | Discover |
|---|---|---|
| FileGlob (claude) | новейший `*.jsonl` (mtime+name) в `~/.claude/projects/<enc>/` | новый файл, mtime > snapshot |
| Sqlite (opencode) | `MAX(time_created)` по directory | id с `time_created > snapshot` (read-only, busy_timeout 5с) |

Discovery-цикл: poll 500мс, timeout 30с (настраивается в профиле); вызывается
**только при create** (resume переиспользует известный id).
Enc-правило claude: `path.replace('/', "-")`.

## Экстракция артефактов

```
tap(байты) → ANSI-strip (anstyle-parse, stateful) → строковый буфер строк
  → для каждой строки (cap 4КБ): набор регэкспов (lazy DFA)
  → дедуп (normalize url: strip utm*, trailing /) → upsert в extracted.json (debounce 2с)
```

Встроенные паттерны: URL generic; GitHub PR (`/pull/\d+`); GitHub issue
(`/issues/\d+`); TODO/FIXME с file:line. Пользовательские — из профиля.
Компиляция: один `RegexSet`; длина строки ограничена → ReDoS-безопасно.
Пропуск: строки без http/букв — fast-path по первым байтам.

## Resume-движок

`ensure(assignment)`:
1. профиль = resolve(agent)
2. сессия демона существует? running → ok
3. stopped → `Ensure{id, profile, workdir}` (O_APPEND — история живёт)
4. отсутствует → `Create`
5. agent_session_id пуст → discover-цикл → set-id → Save

## Тесты

- Unit: merge профилей, валидация, дедуп артефактов, ANSI-strip (fuzz байтами),
  enc-правило claude.
- Интеграция: фейковый агент пишет URL/PR → extracted.json содержит классификацию;
  opencode-DB детектор на копии реальной БД; конкурентная запись индекса
  (10 потоков) → без потерь.

## Перф

- ANSI-strip: > 500 МБ/с на ядро (state machine, ноль аллокаций на строку при
  отсутствии совпадений fast-path).
- Регэкспы: RegexSet single-pass; бюджеты: < 2% ядра на поток 10 МБ/с.
- SQLite-запросы: только по необходимости (create), не в горячем пути.
