# Компонент: порт на macOS

Milestone: M7 · Статус: порт сделан (этапы 0–5: PR #66, #67, #75 и следующие); открыт этап 6 —
мягкий лимит памяти; ручная приёмка UI на маке — за пользователем.
Зависимости: libc (Apple-функции `proc_*`, `sysctl`, `waitid` — всё есть в libc 0.2.191),
rfd (диалог папки)

## Назначение

Собрать и запустить демон, CLI и UI на macOS, не размазывая `#[cfg(target_os)]` по
коду: весь OS-зависимый код — в одном крейте, остальные крейты платформонезависимы.
Контракты изоляции (PLAN 4.5), которые macOS выполнить не может, деградируют явно и
задокументированно, а не молча.

## Что на macOS иначе

### Деградирует корректно

- `core/src/budgets.rs` — режим определяется в рантайме: нет `/sys/fs/cgroup`,
  `systemd-run`, `prlimit` → `BudgetMode::None`. Кода под macOS не нужно.
- `stats::own_scope`, `stats::cgroup_usage` — читают `/proc`/`/sys/fs/cgroup`, на macOS
  возвращают `None` (`own_scope` — сразу, без попыток открыть `/proc`), вызывающий код уходит
  в ветку «по sid».
- `stats::claude_tmp_dir` — `std::env::temp_dir()`, на macOS это `$TMPDIR`
  (`/var/folders/…/T/`); совпадает с папкой Claude, только если Claude тоже берёт
  `os.tmpdir()` — проверить.

### Работает как есть

Unix-сокет (`~/.protoagent/daemon.sock` и тестовые `$TMPDIR/pa-*/daemon.sock` ≈ 80 байт
< 104), `File::try_lock` (flock), `killpg`, `setsid` в portable-pty, `process_group(0)`,
`localtime_r`, `sysconf(_SC_CLK_TCK/_SC_PAGESIZE)`, arboard, wgpu (Metal), шрифты
(вшиты в бинарь), хуки Claude (`claude_hooks()` берёт `protoagent` рядом с exe — в
`.app` это `Contents/MacOS/`).

## Архитектура

### Крейт `crates/sys` (`protoagent-sys`)

Весь OS-зависимый код процессов и системных вызовов: `src/linux.rs`, `src/macos.rs`, `src/lib.rs`
реэкспортирует нужный. `#[cfg(target_os)]` вне `sys` — только UI (`application_id` Wayland и
`shell_env` в `main.rs`, `rfd` и диалог папки, клавиши/шрифт) и один тест
`core_tests.rs`. Отдельный крейт, а не модуль `core`: он нужен и `protocol`,
который ниже `core` в графе (`protocol` ← `core` ← `daemon`/`cli`/`ui`). Трейта нет — в
каждой сборке ровно одна реализация, свободные функции с одинаковой сигнатурой.
Новых зависимостей нет: всё есть в `libc`.

`sys` стоит **ниже** всех крейтов, поэтому не знает их типов (`BudgetMode`, `Budgets`,
`Usage` живут в `core`) и не зовёт `core::budgets::shell_quote`. Отсюда правило:
`sys` отдаёт только факты ОС, политика остаётся в `core`.

```rust
pub struct ProcInfo {
    pub pid: i32, pub ppid: i32, pub sid: i32, pub zombie: bool, pub comm: String,
    pub rss_kb: u64, pub cpu_ms: u64, pub disk_read: u64, pub disk_write: u64,
}
// общие (lib.rs)
pub fn processes() -> Vec<ProcInfo>                // один проход: stats, detect, health
pub fn session_members(sid: i32) -> Vec<i32>       // sid-sweep при stop и выходе лидера
pub fn peek_exited() -> std::io::Result<Option<i32>> // waitid(P_ALL, WEXITED|WNOWAIT), без reap
pub fn uid() -> u32;  pub fn cores() -> u32;  pub fn disk_usage(path) -> (u64, u64)
pub fn hostname() -> Option<String>;  pub fn local_hms(unix_secs: i64) -> (i32, i32, i32)
pub fn send_sigterm(pid: i32) -> bool
pub fn rename_noreplace(from, to) -> io::Result<()> // AlreadyExists, если `to` есть; fallback check+rename при EINVAL/ENOSYS/ENOTSUP
// по ОС (linux.rs / macos.rs)
pub const HAS_PROCFS: bool                         // Linux: true, macOS: false
pub fn pids() -> Vec<i32>
pub fn proc_info(pid: i32) -> Option<ProcInfo>
pub fn started(pid: i32) -> Option<(u64, String)>  // время старта и comm: ключ кэша detect
pub fn live_sid(pid: i32) -> Option<i32>
pub fn args(pid: i32) -> Option<Vec<String>>
pub fn env(pid: i32) -> Option<Vec<String>>
pub fn exe_path(pid: i32) -> Option<PathBuf>       // host_of по `.app` в пути
pub fn become_subreaper() -> std::io::Result<bool> // macOS: Ok(false)
pub fn open_ssh_terminal(host: &str) -> std::io::Result<()> // terminal / Terminal.app
pub fn open_url(url: &str) -> std::io::Result<()>  // xdg-open / open
pub fn notify(summary: &str)                       // notify-send / osascript
pub fn cpu_ticks() -> Option<(u64, u64)>; pub fn memory() -> (u64, u64);
pub fn load1() -> f32; pub fn uptime_s() -> u64    // запрос `machine`
pub(crate) fn rename_excl_raw(from, to)            // renameat2(RENAME_NOREPLACE) / renamex_np(RENAME_EXCL)
```

Чего в `sys` нет:
- **бюджеты** (`budget_mode`, `wrap_command`) — остаются в `core::budgets`, они уже
  деградируют в рантайме;
- **cgroup-учёт** (`scope_usage`) — остаётся в `core::stats` (`own_scope` /
  `cgroup_usage`), на macOS возвращает `None` без `cfg`.

`core::stats`, `core::detect`, `protocol::client`, `daemon::registry`,
`daemon::server`, `daemon::manager` (reaper) и `ui` (ссылки, уведомления) берут
процессы и системные вызовы только из `sys`.

macOS-реализация:
- список pid — `proc_listallpids`;
- ppid, состояние (зомби — `pbi_status == SZOMB`), comm — `proc_pidinfo(PROC_PIDTBSDINFO)`
  (`pbi_comm` 16 байт; полное имя — `pbi_name` или `proc_pidpath`); sid — `getsid(pid)`;
- RSS, CPU, диск, пик — `proc_pid_rusage(RUSAGE_INFO_V4)` (`ri_resident_size`,
  `ri_user_time + ri_system_time` — **в mach-тиках**, перевод через
  `mach_timebase_info`, на Apple Silicon 1 тик ≠ 1 нс; `ri_diskio_bytes*`,
  `ri_lifetime_max_phys_footprint`);
- argv и окружение — `sysctl([CTL_KERN, KERN_PROCARGS2, pid])`: буфер
  `argc:i32`, путь exe, нули-выравнивание, `argc` строк argv, затем env (только процессы
  своего пользователя — для detect этого достаточно). Парсер — чистая функция с
  юнит-тестом на сохранённом буфере (тест идёт и на Linux);
- `peek_exited` — `libc::waitid(P_ALL, 0, &mut info, WEXITED | WNOWAIT)` с `// SAFETY:`.

`processes()` на macOS дороже Linux-обхода только числом syscalls (2–3 на pid), без
чтения файлов. Watchdog зовёт его раз в секунду — замерить на 500+ процессах.

### Устаревший демон: идентичность бинаря вместо `/proc/pid/exe`

Демон при старте пишет в `daemon.pid` рядом с pid `dev:inode` своего бинаря
(`std::os::unix::fs::MetadataExt` — без `sys`). Клиент сравнивает с текущим
`protoagentd` рядом с собой: `install` заменяет файл → новый inode → stale. Одинаково на
обеих ОС, `protocol` больше не читает `/proc` для stale. Старый формат `daemon.pid`
(только pid) читается как «версия неизвестна» → прежнее поведение на Linux.

Зомби-проверка в `daemon_pid()` — через `sys::proc_info(pid).map(|p| !p.zombie)`.

Нюанс: `cargo build` на macOS перезаписывает файл на месте или через rename — inode
должен меняться (проверить; если нет — сравнивать ещё `mtime`).

### Изоляция (PLAN 4.5) на macOS

- **Subreaper (4.5.4).** Нет. Осиротевшие внуки уходят к launchd — зомби не копятся
  (launchd их реапит), но демон их не видит. Компенсация: при stop и при выходе
  лидера, кроме `killpg`, — проход по `processes()` и SIGTERM → SIGKILL всем с
  `sid == leader`. Потомки, сменившие sid (`setsid`, двойной fork — MCP-серверы,
  docker), не отслеживаются — известный потолок, фиксируется в PLAN 4.5.4.
- **Reaper.** Без subreaper `waitid(P_ALL)` видит только прямых детей (`sh -c`-лидеров) —
  этого и достаточно: выход лидера — сигнал завершения сессии. Логика с `OWN` и
  `WNOWAIT` не меняется, меняется только вызов (`sys::peek_exited`).
- **Бюджеты (4.5.2).** Ядерных лимитов памяти и pids нет → режим `none` (рантайм-детект),
  учёт по sid остаётся. Открыт этап 6: мягкий лимит в watchdog — `rss > memory_max` →
  SIGTERM, через секунду SIGKILL группе, статус `oom-killed`. Пригодится и Linux без systemd.
- **health.** Зомби и RSS демона — через `sys::proc_info`.

### UI

- **Хоткеи** — пресет `macos` настраиваемых клавиш (keys.md): клавиши приложения на Cmd, Ctrl
  целиком уходит агенту, Cmd-C/V и Cmd-клик по ссылке; `logo()` в агента не кодируется.
- **Option as Meta** — настройка в Settings, по умолчанию вкл. (`Prefs::option_as_meta`; выкл. —
  Option набирает символ без ESC).
- **Выход.** `ui.json` пишется на Tick (2 с в фокусе), при потере фокуса и на выходе через
  `close_requests` / RestartUi / снимок (#313). Доходит ли Cmd-Q из меню приложения до
  `close_requests` (`exit_on_close_request: false`), не проверено: если нет, теряется изменение
  последних ≤2 с — проверить руками.
- **Выбор папки** — NSOpenPanel через `rfd` (`AsyncFileDialog`), только на macOS; на Linux —
  `zenity`.
- **Ссылки и уведомления** — `sys::open_url` (`open`), `sys::notify` (`osascript`).
- **`application_id`** — только под `cfg(target_os = "linux")`.
- **Present mode** — `no_vsync` по умолчанию (`ICED_PRESENT_MODE`), на Metal это Immediate;
  tearing проверить глазами.
- **Окружение из Finder.** Приложение из Finder/Dock получает окружение launchd: урезанный
  PATH, нет `LANG` и ключей из `.zshrc`. При старте UI один раз `$SHELL -lic 'env -0'`
  (`ui/src/shell_env.rs`: таймаут 10 с — без ответа к PATH добавляются `~/.local/bin`,
  `/opt/homebrew/bin`, `/usr/local/bin`; вывод после маркера) импортирует PATH, LANG/LC_* и
  недостающие переменные — до первого `spawn_daemon` (демон наследует окружение).
- **`host_of`:** Terminal, iTerm2, Ghostty, Warp, VS Code, Cursor, Zed — по `.app` в пути бинаря
  предка (`sys::exe_path`), а не по `comm` (обрезан до 16 байт).
- Ретина (scale 2.0) и Metal — чек-лист из `terminal-render.md`.

### Файловая система

- `/tmp` → `/private/tmp`, `/var` → `/private/var`: `canonicalize` даёт `/private/…`, а
  `temp_dir()` — без.
  Сравнения путей и ключи проектов должны идти по канонической форме с обеих сторон;
  тесты, сравнивающие `temp_dir()` с результатом `canonicalize`, — канонизировать дом
  (как уже сделано в `assignment_worktree.rs:32`).
- APFS по умолчанию нечувствительна к регистру: `~/Projects/App` и `~/projects/app` —
  одна папка, но разные ключи. Канонизация не нормализует регистр — принять как
  известное ограничение.
- `opencode_db_path()` — `~/.local/share/opencode` (opencode использует xdg-basedir и на
  macOS); проверено на установленном opencode 2026-11-02.

### Упаковка

`protoagent.app`: `Contents/Info.plist` (`CFBundleIdentifier`, `CFBundleExecutable =
protoagent-ui`, `NSHighResolutionCapable`, `LSMinimumSystemVersion`),
`Contents/Resources/protoagent.icns` (из svg: `rsvg-convert` → `iconutil`), три бинаря
в `Contents/MacOS/` (`spawn_daemon` и `claude_hooks` ищут соседей рядом с exe — схема
подходит). Ad-hoc `codesign --force --deep --sign -` (на Apple Silicon подпись
обязательна, линкер ставит ad-hoc сам, но после копирования в bundle — переподписать).
`scripts/install-macos.sh` собирает bundle в `~/Applications`. launchd-агент не нужен:
демон поднимается по требованию.

Хуки Claude запекают абсолютный путь `protoagent` в аргументы сессии: перенос `.app`
ломает хуки у живых сессий до рестарта (как и на Linux при смене `PREFIX`).

### Тесты

Тесты читают процессы через `sys`; `inv_kill9.rs` на macOS проверяет то же без subreaper
(сироты уходят к launchd), cgroup-тест `core_tests.rs` — только Linux. Юнит-тесты `sys::macos`
идут только на маке. `cargo check --target aarch64-apple-darwin` на Linux не работает:
`libsqlite3-sys` (bundled) собирает C и требует Apple SDK.

## Приёмка

- `cargo test --workspace` зелёный на `ubuntu-latest` и `macos-latest`.
- На macOS: окно из `.app`, запущенного из Finder; запуск claude и opencode,
  attach/detach, рестарт демона с resume, пересборка → демон помечен stale,
  `kill -9` агента → сессия `failed`, зомби = 0, сироты с тем же sid убиты, CPU/RSS
  сессий ненулевые, чужие сессии Claude из Terminal/iTerm2 видны с верным host.
- Хоткеи: Cmd-* — приложение, Ctrl-C и Option-B доходят до агента.
- На Linux поведение не изменилось (тесты-инварианты 4.5.7).

## Открытые вопросы

- Только Apple Silicon или ещё x86_64 (universal binary)? Предложение: только arm64,
  x86_64 — по запросу.
- Нужна ли подпись Developer ID и нотаризация, или хватает ad-hoc для локальной
  сборки? Предложение: ad-hoc, пока нет раздачи бинарей.
- Мягкий лимит памяти (этап 6) — делать или на macOS достаточно учёта?
