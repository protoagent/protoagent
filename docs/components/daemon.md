# Компонент: `daemon` — супервизор сессий

Milestone: M1 (ядро) / M2 (stats) / 4.5 (изоляция) / M5 (health в UI)
Зависимости: portable-pty, nix (signal, process, fs: waitpid, killpg), libc,
signal-hook, crossbeam-channel, alacritty_terminal (экран сессии), thiserror,
serde_json, anyhow; core (profiles, budgets, stats, detect, extract, store, pipeline), protocol,
sys (процессы, subreaper, `peek_exited`)

## Назначение

Единственный владелец PTY-процессов агентов и единственный писатель файлов
заданий; читает проекты и задания для клиентов (`projects` / `project`). Хранит реестр сессий, реализует жизненный цикл, изоляцию (4.5),
стриминг вывода подписчикам, watch-поток списка сессий, health-API, состояние «ждёт
пользователя» по хукам агента (`notify`) и движок pipelines (`pipelines.rs`, см. pipeline.md).

**Важно:** async-рантайма нет — только `std::thread`. Агенты спавнятся через
portable-pty (`sh -c <cmd>`, setsid → pgid = pid), выход собирает один
поток-рипер `waitpid(-1)`; `tokio::process` с его SIGCHLD-драйвером
конфликтовал бы с этим циклом.

## Структуры

```rust
struct Session {                    // registry.rs; name = assignment id
  info: Mutex<SessionInfo>,         // статус, pid, timing, agent_session_id, метрики
  child: Mutex<Option<Arc<PtyChild>>>, // pty master/writer, pid, terminate/kill группы
  log: Mutex<RotatingLog>,          // log.rs: 64МБ, активный + 3 архива, O_APPEND
  screen: Mutex<Screen>,            // screen.rs: зеркало терминала (alacritty), 1000 строк истории
  hub: Hub,                         // hub.rs: fanout подписчикам, drop отстающих
  out_bytes, peak_mem_kb, rss_kb, pids, cpu_ms, cpu_pct, disk_*: AtomicU64, // пишет watchdog
  extracted_path, stats_path,       // <workdir>/.protoagent/assignments/<id>.{extracted,stats}.json
}
struct Registry {                   // Clone, Arc внутри
  sessions: Arc<Ranked<HashMap<String, Arc<Session>>, SESSIONS>>,
  exits: Arc<(Ranked<HashMap<i32, i32>, SIGNAL>, Condvar)>,  // pid → exit code, the reaper writes it
  changes: Arc<(Ranked<u64, SIGNAL>, Condvar)>,   // list generation for Watch
  persist_lock, shutdown,
}
```

Lock order: the `Registry` doc comment (registry.rs). `Manager::spawn_lock`,
`Registry::persist_lock`, `sessions`, `exits`, `changes`, the `Session` locks and
`PtyChild::done` are `lock_order::Ranked`: in a debug build taking a lock not above every
held one panics with both names (`spawn_lock` → `persist_lock` → `sessions` → `turn` →
`info` → `child` → `log` → `screen` → `feed` → `echo` → `Session` leaves → condvar leaves
`exits`/`changes`/`done`); a condvar wait (`RankedGuard::wait_timeout_while`) drops the rank
while the lock is released. In release they are a plain `Mutex`. Файлы заданий
(`assignments.rs`) меняются только под `Manager::assign_lock`; check-then-spawn
в create/ensure/fork — под `Manager::spawn_lock`.

## Потоки

| Поток | Что делает | Бюджет |
|---|---|---|
| `out-<name>` (на сессию) | read(pty) → log + screen + hub (под локом лога) → extractor | буфер 8КБ; один `Arc<[u8]>` на чтение, общий для подписчиков |
| `discover-<name>` (на сессию без id) | discovery agent session id → sessions.json + файл задания | до 10 мин |
| `reaper` (один) | блокирующий `waitpid(-1)`; ECHILD → сон 500мс | код → `exits`; лидер вышел → SIGTERM группе, через 1с SIGKILL; ЗОМБИ=0 |
| `watchdog` (один) | RSS/pids/CPU/диск/shmem по своей cgroup сессии или по sid (`sys::processes`); tmp-папка агента раз в 10с; prune `exits`; notify watchers | 1 сек тик |
| `conn` (на коннект) | handshake → запросы / attach / watch | — |
| `in-<name>` (на attach) | ввод и resize клиента → PTY | — |
| `engine` (один) | единственный писатель `run.json`: события (handoff, действия, состояние сессий) → `pipeline::next` → действия; pipeline.md | будится сообщением, изменением реестра или тиком 1с |
| `pipeline-watch` (один) | изменения реестра → `engine` | — |
| `summarizer` (один, с первого `project {summarize}`) | резюме сессий по одному: `core::summary::make` (`claude -p --model claude-haiku-5-5` / `agy -p --model "Gemini 3.8 Flash (Low)"`, с fallback к `conversation_summaries.db` для `agy`); не ставит повторно задание из очереди и провалившееся на том же transcript | очередь 64; ~5 с и ~$0.003 на резюме |
| сигналы, resume-on-start | SIGTERM/SIGINT → shutdown; подъём сессий после старта | — |

Управляющий запрос коннекта разбирает `server/dispatch.rs`: `dispatch` по очереди отдаёт его
обработчикам доменов (`sessions`, `fs`, `assignments`, `projects`, `integrations`, `pipelines`,
`moves`); обработчик отвечает (`ControlFlow::Break`) на свои варианты и возвращает чужие
(`Continue`), не взятый никем — ошибка «misplaced action». Файловые запросы (`ReadFile`,
`WriteFile`, `ListFiles`, `StatFile`, `CreateDir`, `RenamePath`, `DeletePath`, `ListDirs`,
`ProjectCreate`) исполняют хелперы `fs.rs`.

Ротация лога — в `append` при переполнении сегмента, отдельного тика нет.

## Жизненный цикл сессии

```
create/ensure/fork ──► build_command (launch|resume|fork + аргументы задания)
                       → budgets::wrap_command → PtyChild::spawn(80×24, env профиля+запроса)
                    │
              ┌─────┴──────┐
              ▼            ▼
        reader loop    reaper: exit code (сигнал → -sig)
              │ EOF
              ▼
        finalize: stopped (код 0 или stop пользователя) | failed; запись run в *.stats.json
stop: SIGTERM(группа) → 5с → SIGKILL(группа) → 3с
      headless: сначала закрыть stdin → 5с (CLI сбрасывает transcript и выходит с 0), потом как выше
```

**Headless (experimental)** — `Assignment.headless`, для агентов с `AgentCaps::headless` (Claude и
`agy`). Тот же путь, но `PtyChild::spawn_pipes`: `sh -c` в своей сессии (`setsid`), stdin/stdout —
pipes, stderr — в `logs/<имя>.stderr` и построчно в вывод строкой `{"type":"protoagent_stderr","text":…}`
(`feed::stderr_line`, на границе строк, как эхо ввода): лента показывает её как Notice — например,
Claude игнорирует `permissions.allow` недоверенной папки; у Claude ещё
`CLAUDE_CODE_ENTRYPOINT=sdk-protoagent`. К команде добавляются флаги `AgentKind::headless_interactive_args`
(для Claude — `-p --input-format stream-json --output-format stream-json --verbose
--replay-user-messages --include-partial-messages --permission-prompt-tool stdio`, для `agy` — `--input-format stream-json
--output-format stream-json`); первое сообщение задания уходит в stdin одной строкой NDJSON
(`AgentKind::headless_user_message`), а не аргументом. Вывод — сырой NDJSON в обычном логе сессии;
`HeadlessStreamScanner` (`reader.rs`) на лету перехватывает `init` (`conversation_id` у `agy` /
`session_id` у Claude → сразу пишет `agent_session_id` в `Session` и задание без ожидания
discovery) и события начала/конца хода (`Event::Submit` / `Event::TurnEnd` в `turn.rs`).
`Request::Input` пишет в stdin. Агент без эха своих входных строк (`AgentCaps::echoes_input` = false,
сейчас `agy`) получает эхо от демона: `Session::queue_echo` копит строку, `record_output` вставляет её
только на границе строки, перед следующим выводом агента (и первое сообщение задания тоже).
Управляющие запросы (`Request::Control`) — только при `AgentCaps::control_requests` (Claude).
Разрешения: у Claude `--permission-prompt-tool stdio`, вопрос
`can_use_tool` кладёт `request_id` в `Session::asks` и даёт `Event::Prompt` в `turn.rs` (сессия
ждёт); `Request::AnswerPermission` пишет ответ CLI (`allow`/`deny`, объект как есть) в stdin одним
`control_response` и снимает ожидание — ровно один раз, на отменённый (`control_cancel_request`)
или уже отвеченный вопрос демон отказывает. Свои управляющие запросы к CLI идут одним путём
`Request::Control` → `Manager::control`: демон пропускает только подтипы из `CONTROL_SUBTYPES`
(каждый сначала проверен живым прогоном), даёт запросу свой `request_id`, ждёт `control_response`
с тем же id (`Session::replies`, до 10 с) и возвращает его `response` клиенту. Сейчас там `interrupt`,
`initialize` (можно слать в любой момент и повторно), `set_model`, `set_permission_mode`,
`get_context_usage`, `rewind_files`; новый — строка в списке.
`interrupt`: CLI обрывает ход (`result` с `error_during_execution`), сам отменяет свои вопросы,
процесс и сессия остаются. Хуки Claude работают и тут: busy/idle в `turn.rs` идут как
у PTY. Одна беседа агента (`agent_session_id`) — один процесс: CLI сам замка не берёт и при двух
`--resume` молча ветвит transcript, поэтому `spawn_session` отказывает, если этот id уже запущен в
другой сессии (PTY или headless). Форк (`fork_from`) с `Assignment::fork_at` добавляет к шаблону профиля
`--resume-session-at <uuid>` (только Claude): беседа до этого сообщения включительно, проверено
живым прогоном. Лента headless-сессии (`Session::feed`, `core::feed::Stream`) строится из всего лога при первом
`Attach { feed: true }` и дальше кормится выводом под замком лога, так что снимок и подписка
видят одни байты; хранит последние `FEED_ITEMS` (2000) элементов. Исследование: `reports/GUI клиент поверх Claude Code.md`.

```
ensure: running → как есть; stopped → старт с O_APPEND (лог/история НЕ стирается),
        resume тем же agent session id, если агент его сохранил
```

Статусы: `running | stopped | failed | restarting`.

**Halt** (`Request::Halt`, `Manager::halt`): «остановить всю работу». `on` — файл
`<home>/halted` пишется под `spawn_lock`, все running-сессии гасятся параллельно; пока файл
есть, `spawn_session` отказывает любому запуску (create, ensure/open, restart, resume-on-start,
шаги конвейера, перенос). Файл переживает перезапуск демона. `off` — файл удаляется.
Клиенты видят флаг в `Health::halted`; смена флага двигает `projects_gen`.

## Старт и остановка демона

- `ensure_home` (приватный дом) → `flock daemon.lock` (второй демон не стартует)
  → живой сокет = отказ, мёртвый удаляется → `sys::become_subreaper()` (Linux:
  `PR_SET_CHILD_SUBREAPER`; на macOS subreaper нет — см. macos.md).
- `sessions.json`: всё `running` → `stopped`, экран восстанавливается из хвоста
  лога (512КБ); после bind — resume-on-start в отдельном потоке.
- SIGTERM/SIGINT: снимок с `running` пишется, дальнейший persist отключён,
  все сессии гасятся параллельно, сокет удаляется → следующий старт их поднимет.

## Изоляция (см. PLAN 4.5)

- Subreaper — внуки репарентятся к демону, reaper их собирает.
- Бюджеты профиля — обёртка команды (`core::budgets::wrap_command`):
  `systemd-run --user --scope` (memory+pids делегированы) → `prlimit --nproc`
  → без лимитов. Режим — в health: `budget_mode: cgroup|prlimit|none`.
- Отстающий подписчик: в очереди > `LAG_LIMIT` (4МБ) → отцепляется, сокет
  закрывается; клиент переподключается с cursor (Gap + хвост). Продюсер не ждёт.
- Запланировано: OOM-статус по `memory.events`, `cpu.weight`, runaway-детект.

## Persistence

- `sessions.json` — формат v1 (заморожен), атомарно (tmp+rename) при каждой
  мутации; повреждённый файл откладывается в `.bad`, не перезаписывается.
- Политика resume: по умолчанию auto; `PROTOAGENT_RESUME_ON_START=manual`
  отключает. Задание удалено → сессия не поднимается.

## Ожидание пользователя

«Ждёт» ставят BEL, OSC 9/99/777, **OSC 7501** (Program Status Protocol) в выводе агента и хуки
агента; снимают ввод пользователя, конец хода, OSC 7501 и хуки. На probe `ESC ] 7501 ; ?` демон
отвечает в PTY строкой возможностей (`extract::OSC7501_REPLY`), а `state=working|blocked|done|idle|error|clear`
маппит в `turn::Event` (`reader.rs`) — так работают `agy` (`AGY_CLI_OSC7501=on`), Claude Code ≥ 2.1.295
и любые будущие агенты с поддержкой OSC 7501. Единственный владелец состояния — `Turn` (`turn.rs`): сигналы приходят в него событиями
(`Session::on_turn`), а поля `SessionInfo.idle` / `idle_since` / `waiting_since` / `waiting_msg`
нигде не хранятся — их заполняет проекция `Turn::project` в каждом `snapshot()`. Ожидания лежат по
спрашивающему: промпт главного агента закрывает конец его хода (`Stop`); промпт сабагента
(`agent_id`) — его `SubagentStop`, `PermissionDenied` или ответ пользователя; тиммейт
(`worker_permission_prompt`) и фоновый агент (`agent_needs_input`) — только ответ. Хуки Claude
вызывают `protoagent hook`: CLI пересылает JSON хука как есть (`Request::Hook`), смысл читает
адаптер `hooks.rs`; демону без `Hook` CLI шлёт старый `Notify`. Журнал событий — строки `[turn]`
в логе демона.
Сессии демон кладёт `PROTOAGENT_SESSION=<name>` в окружение: по нему `notify` и
`handoff` находят свою сессию. Экран сессии без attach — запрос `screen` (последние строки
стилизованным текстом, размер сетки не меняется).

## Health API

`health()` → `pid`, `budget_mode`, `sessions`, `zombies` (лидеры сессий в
состоянии Z), `daemon_rss_kb`. Метрики на сессию (`rss_kb`, `peak_kb`, `pids`,
`cpu_ms`, `cpu_pct`, `disk_*`, `shmem_kb`, `scope`, `tmp_*`, `out_bytes`) —
в `SessionInfo` ответа `list` / `watch`. Нагрузка всей машины — запрос `machine`. Показывается в UI.

## Тесты

- Unit (в src): log (хвост, cursor через ротации), screen (snapshot), registry, fs (чтение,
  листинг, мутации, создание проекта),
  manager (`build_command`).
- `crates/daemon/tests/`: `e2e.rs` (жизненный цикл, echo, resume, attach по
  cursor), `assignments.rs`, `assignment_worktree.rs`, `projects.rs`, `roles.rs`, `watch.rs`,
  `error_codes.rs`, `attach_modes.rs`, `attach_lag.rs`, `daemon_lock.rs`, `damaged_state.rs`,
  `reaper_own_children.rs`, `waiting.rs` (notify), `screen.rs`, `machine.rs`, `github.rs`,
  `github_no_token.rs`, `node_tunnel.rs`, `pipeline.rs` и `run_steps.rs` (pipelines),
  `throughput.rs` (ignored).
- Инварианты 4.5.7: `inv_flood.rs` (1ГБ вывода → RSS в бюджете), `inv_slow_client.rs`,
  `inv_kill9.rs` (зомби 0), `inv_daemon_kill9.rs` (рестарт + resume),
  `inv_many_sessions.rs` (100 сессий), `inv_runaway_cpu.rs`.
  `inv_flood`, `inv_many_sessions` и `inv_slow_client` тяжёлые — `#[ignore]`, в обычный
  `cargo test --workspace` не входят; их запускают `scripts/ci.sh` / `scripts/ci-linux.sh` или
  `cargo test -p protoagent-daemon --test inv_flood --test inv_many_sessions --test inv_slow_client -- --ignored`.
- Soak 30 минут — не автоматизирован.

## Перф-бюджеты

| Метрика | Цель |
|---|---|
| keystroke → PTY write | < 1мс |
| PTY chunk → подписчики | < 5мс (`throughput.rs` меряет поток до клиента) |
| RSS демона, 10 активных сессий | < 80 МБ (`inv_many_sessions.rs`, `inv_flood.rs`) |
| CPU при 3 стримящих сессиях | < 3% ядра (теста нет) |
