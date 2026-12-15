# Компонент: `protocol` — wire-протокол v2

Milestone: M1 (фрейминг+handshake+cursor), затем watch, задания, коды ошибок / M6 (TLS, подписки, сжатие)
Зависимости: serde, serde_json, thiserror, anyhow, crossbeam-channel, libc; zstd (M6)

## Назначение

Единственный язык общения демон ↔ клиенты (CLI, UI). Требования:
(1) remote-ready: фрейминг, cursor, auth-поле, подписки; (2) дешёвый на
горячем пути (output-стриминг — тысячи сообщений/сек на сессию).
`client.rs` — блокирующий клиент (`Connection`, `AttachStream`, `WatchStream`,
автостарт демона).

## Режим работы (единственный)

| Транспорт | Фрейминг | Кто использует |
|---|---|---|
| unix-сокет (M1) / TCP+TLS (M6) | u32-LE length-prefix + флаги | все клиенты (Rust) |

Кодек один; line-delimited v1 не поддерживается.

Handshake первым фреймом: клиент шлёт `Hello{proto, client, auth}`, сервер
отвечает `HelloAck{proto, server}`. `proto != PROTO_VERSION` (2) → ack с
`server: "incompatible (want 2)"` и закрытие коннекта. `auth` пока игнорируется (M6).

`HelloAck.caps` (optional, since #614): which of the requests named in
`protoagent_protocol::cap` this daemon knows — today `assignments`, `linear`, `hook`,
`read_file`, `write_file`, `move_read_packed`. Absent (an older daemon) means "unknown": the client sends the request and falls
back on `is_unknown_request`. Present, a missing `cap` name means the daemon lacks that request:
`Connection::lacks(cap)` lets the client take its fallback without sending it. The list covers
only names defined in `cap`; it says nothing about other requests. Other `is_unknown_request`
fallbacks (e.g. `client/moves.rs`, the UI's `list_dirs`) have no name and keep
try-then-fallback. Wrapping a new request in `lacks()` requires adding its `cap` constant and its
name to `cap::ALL` first (pinned by `hello_ack_caps_wire_shape`).

## Фактические сообщения (v2, `crates/protocol/src/lib.rs`)

Запрос — JSON-фрейм `{"id": N, "action": "<snake_case>", ...params}`:

```
list | health
create  {name, profile, workdir, env}
ensure  {name, profile, workdir, session_id?, env, fork_from?}  // create-or-resume, лог O_APPEND
stop | delete | artifacts {name}
read_file {path, offset, len}        // кусок файла ноды до READ_CHUNK (1 МБ), base64 (`FileChunk`)
write_file {path, data, expected_mtime_ms?} // атомарная запись файла ноды до MAX_WRITE_FILE (2 МБ), base64, возвращает `FileEntry`; при расхождении mtime — `ERR_CONFLICT`
list_files {path, offset?, limit?}   // записи каталога ноды с метаданными (`FileListing`, лимит `LIST_FILES_LIMIT = 2000`)
stat_file {path}                     // метаданные одного пути на ноде (`FileEntry`, через `symlink_metadata`)
create_dir {path}                    // создать папку на ноде
rename_path {from, to}               // переименовать/перенести (без перезаписи существующего `to`)
delete_path {path, recursive?}       // удалить файл/симлинк/папку (отказывает на `/` и `$HOME`)
find_files {root, limit?}            // рекурсивный список файлов проекта (`FindFilesResult`, учитывает `.gitignore`)
search_files {root, query, case_sensitive?, regex?, include_glob?, limit?} // поиск подстроки/regex по проекту (с glob-фильтром) или внутри одного большого файла (`SearchFilesResult`)
replace_in_files {root, query, replacement, case_sensitive?, regex?, include_glob?, paths?} // атомарная замена по проекту (`ReplaceFilesResult`)
git_file_diff {path}                 // изменённые строки файла относительно `HEAD` и unified diff (`GitFileDiffResult`)
git_repo_status {root}               // статусы working tree (`M`/`A`/`U`/`D`/`R`) репозитория (`GitRepoStatusResult`)
git_revert_file {path}               // откат отслеживаемого файла к `HEAD` (`git checkout HEAD -- <file>`)
halt {on}         // on: гасит все сессии и запрещает любой запуск до halt {on: false}; флаг — в health.halted
restart {name, profile?} | signal {name, sig}
input {name, data} | resize {name, cols, rows}
assignment_new    {workdir, spec: NewAssignment, start, fork_from?}
assignment_open   {workdir, key}
assignment_update {workdir, key, patch: AssignmentPatch}
assignment_delete {workdir, key}
assignment_order  {workdir, ids}    // ручной порядок сессий (`assignments/.order.json`); списки проекта идут в нём, новые сверху
projects                             // General + недавние проекты с заданиями
project_forget {workdir}             // убрать проект из recents; папка и данные остаются
assignments {workdir}                // задания одного проекта как записаны (то, что нужно CLI)
project {workdir, open?, summarize?} // проект: задания, артефакты, статистика, профили, роли, ветки сессий, резюме; open → в recents; summarize → нода делает резюме затихших сессий
github {urls?, heads?: [{cwd, branch}], focused?}  // статус PR/issue, считает нода своим токеном
github_pr {url}                      // mergeability, метод, упавший Actions job — свежо
github_merge {url, head_oid}         // merge токеном ноды, только при этом head (необратимо)
github_ci_log {url, lines}           // упавший job и хвост его лога, безопасный для терминала
machine                              // нагрузка машины ноды: Machine (гейджи на карточке)
pipelines {workdir} | runs {workdir} // pipeline.md §6
run_start {workdir, pipeline, task, trust?, headless?}
run_action {workdir, run, verb, reason?}  // verb: approve|reject|retry|skip|pause|resume|abort
run_delete {workdir, run}
handoff {name, blocked?}             // `protoagent handoff` from a step session
notify {name, kind, message?}        // хук агента: kind wait|stop|clear (daemon.md, «Ожидание пользователя»)
screen {name, lines}                 // последние строки экрана сессии: [ScreenLine], сегменты {text, fg?, bold?…}
activity {workdir, key}              // transcript задания ходами: [core::activity::Turn] | null
move_plan {workdir, key}             // перенос, шаг 1 на исходной ноде: MovePlan, ничего не меняет
move_export {workdir, key, to}       // шаг 2: стоп, WIP-коммит грязного worktree, пакет → MovePackage
move_read {token, name, off}         // ≤ MOVE_CHUNK (512 КБ) байт файла пакета: Vec<u8>, пусто в конце
move_write {token, name, off, data}  // запись куска файла пакета на целевой ноде
move_read_packed {token, name, off}  // ≤ MOVE_CHUNK_PACKED (2 МБ) байт файла пакета: deflate + base64 (pack_chunk)
move_write_packed {token, name, off, data} // move_write с data из pack_chunk (cap `move_read_packed`)
move_import {workdir, package}       // последний шаг на целевой: распаковка, старт; новое задание
watch                                // коннект → поток SessionsUpdate
attach  {name, after_off}            // коннект → поток вывода
```

Ответ — `{"id", "ok", "error"?, "code"?, "data"?}`. `data` для create/ensure —
`SessionInfo` (в т.ч. `agent_session_id`: id, назначенный профилем при
запуске, напр. `claude --session-id`, и метрики сессии); для `assignment_*` —
задание в том виде, как его записал демон; для `projects` / `project` —
`core::project::ProjectSummary` / `ProjectSnapshot` (клиенты не читают файлы проектов сами);
для `github` — `core::github::View` (`viewer {login, source}`, `problem` — `{"kind":"no_token"}` /
`bad_token` / `unreachable` + `detail`, `rate`, `entries` по ключу цели, `remotes`), для
`github_pr` — `PrDetail`, для `github_ci_log` — `CiLog {job, tail}`; для `assignments` —
`Vec<core::store::Assignment>`; для `pipelines` — pipelines с ошибками разбора, для `runs` —
`Vec<core::pipeline::Run>`, для `run_start` — `Run` (форматы — pipeline.md); для `machine` — `Machine {cpu_pct, cores, mem_used, mem_total, disk_used, disk_total, disk_path, load1, uptime_s, agents}` (байты; `cpu_pct` 0..100 по всей машине, среднее с прошлого `machine`, на первом — за ~1 с; `disk_path` — PROTOAGENT_HOME ноды; `agents` — запущенные сессии; чего ОС не даёт — 0); ошибка GitHub — текстом в
`error`. Токен по протоколу не ходит ни в одну сторону. `code` — машиночитаемый вид ошибки,
клиенты не парсят текст: `ERR_NOT_FOUND = "not_found"` (сессии нет), `ERR_UNTRUSTED =
"untrusted"` (`run_start` pipeline, чьи команды человек не подтвердил: текст перечисляет команды,
повтор — с `trust: true`) и `ERR_CONFLICT = "conflict"` (`write_file`, если `mtime_ms` файла на
диске изменился с момента открытия); на клиенте — `DaemonError` / `is_not_found()` / `is_conflict()`. Неразбираемый
запрос → ответ с `id: 0`.

Перенос сессии (fleet.md, «Перенос сессии») идёт через клиента: демоны друг к другу не ходят.
Пакет лежит в `<home>/moves/<token>/`: `repo.bundle` (ветка worktree `--not --remotes=origin`;
нет файла — всё уже на origin, хватает `head`) и `convo/` (transcript и папка `<sid>/` из папки
Claude). Файлы идут кусками `move_read` → `move_write`: `Vec<u8>` в JSON — до 4 байт на байт,
кусок 512 КБ укладывается в `MAX_FRAME` (4 МБ), лимит фрейма не менялся. Имя файла и токен от
клиента не выходят из папки пакета. Брошенный пакет удаляется через сутки. Старый демон не знает
`move_*`: клиент пишет «update protoagent on <node>».

### Watch-коннект

После `watch` → ack, сразу `SessionsUpdate{sessions}` (полный список, не diff),
дальше — при каждом изменении реестра (статус, сессия добавлена/удалена, stats
раз в секунду); одинаковый список не повторяется, кроме heartbeat через 5с после последней записи.

`SessionsUpdate.projects_gen` (optional, since #146): a counter the daemon bumps on every
assignment request, discovery write, new artifact (PTY output, or a change in a live
session's transcript artifacts, checked by the watchdog every 2 s) and session-registry change. The UI reloads
the open projects (the current one and the selected session's) only when it moves, plus a 30 s safety
reload while focused; a project that becomes open again is reloaded at once. Backward compatible: an
old client ignores the field; a new client of an old daemon sees no field and polls every 2 s.
The counter restarts with the daemon; the client compares per watch connection.

### Attach-коннект

После `attach` коннект становится выделенным:

```
сервер → ack {ok}
       → [Gap{dropped}]            // если cursor протух
       → binary-фреймы хвоста (≤32КБ)
       → {"type":"tail_end","offset":N}   // N = длина истории; cursor клиента
       → [{"type":"status",...}; закрытие, если сессия уже не running]
       → live: binary-фреймы вывода (накопленное склеивается, ≤~256КБ), {"type":"size","cols","rows"}
         … {"type":"status","status","exit_code"}
клиент → binary-фреймы = ввод в PTY; JSON {"type":"resize","cols","rows"}
```

- PTY size has one owner, the daemon. Every resize (from any attach stream or `Request::Resize`)
  goes to every live subscriber as `size`, in order with the output. A client's grid takes that
  size (UI `TermShared::set_pty`), never its own, so output is parsed at the width the program
  wrote it for; with several clients the last resize wins and the others show the PTY's grid
  padded, or cropped from the top so the prompt stays in view (`TermShared::crop`). A client whose own size is not on the PTY sends it again when the user types
  into it (UI `TermShared::reclaim`, CLI `attach_loop`) or its window gains focus. An old client
  skips the unknown event; against an old daemon no `size` comes and the grid keeps its own size.

- Хвост: `after_off = 0` или cursor протух → snapshot экрана сессии (режимы,
  история, ячейки, курсор — escape-последовательности); иначе — пропущенные
  байты лога.
- Cursor = длина сохранённой истории (все сегменты лога, удалённые ротацией
  тоже). Протух — если `after_off > total` или отставание > 512КБ →
  `Gap` + snapshot, клиент сбрасывает экран.
- Хвост, offset и подписка берутся атомарно (под локом лога) — без дыр и дублей.
- Медленный подписчик (в очереди > 4МБ) отключается, сокет закрывается; клиент
  (UI и CLI) переподключается с cursor и добирает пропущенное из лога —
  продюсер никогда не ждёт.

## Транспорт

Только unix-сокет. `Connection::connect_to(path)` открывает любой сокет демона: локальный
(`connect()` = `connect_to(sock_path())`) или локальный конец SSH-туннеля к ноде
(`~/.protoagent/nodes/<id>.sock`, `core::client::tunnel`). Wire одинаковый; каждый коннект — свой канал
SSH. Версия ноды проверяется до туннеля: `protoagent node-info` печатает `proto`.

## Запланировано (M6), в коде нет

```rust
// цель, а не факт:
enum Event { Stats{..}, Artifact{..}, TopicEvent{topic, payload} }
Request::Subscribe{ topics }, Request::Ping, Cursor = (file_gen, byte_off)
// коды ошибок сверх not_found/untrusted: already_exists, not_running, budget_exceeded, daemon_busy
// denied: константа ERR_DENIED есть, демон её пока не шлёт
```

- flags bit1: zstd-сжатие payload; батчинг ≤16КБ/≤30мс; heartbeat на attach.

## Фрейминг v2

```
[u32 LE len][u8 flags][payload]
flags bit0: payload — сырые байты (вывод/ввод PTY), иначе JSON
```
- Лимит фрейма: 4 МБ (`MAX_FRAME`); превышение — ошибка, коннект рвётся.
- Фрейм пишется одним `write`. Сырые байты во фреймах, без base64.

## Тесты

- `crates/protocol/tests/protocol_tests.rs`: roundtrip фрейминга, лимит размера,
  flatten-парсинг запроса, сериализация cursor-параметров, строки статусов,
  маркеры чужой сессии в env; doctests в `lib.rs`.
- `crates/daemon/tests/`: `e2e.rs` (attach через настоящий сокет — tail_end{offset},
  status, реконнект по cursor без повторов), `error_codes.rs` (`not_found`),
  `watch.rs`, `projects.rs` (чтение `projects` / `project`), `waiting.rs` (`notify`), `screen.rs`,
`pipeline.rs` и `run_steps.rs` (pipeline-запросы, `untrusted`), `node_tunnel.rs` (тот же wire через туннель), `machine.rs` (`machine`), `github.rs` (ветки и GitHub нодой, фейковые GitHub и git), `github_no_token.rs` (`no_token`), `attach_modes.rs`, `attach_lag.rs`, `inv_slow_client.rs` (Gap + хвост).
