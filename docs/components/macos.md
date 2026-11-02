# Компонент: порт на macOS

Milestone: M7
Зависимости: libc (Apple-функции `proc_*`, `sysctl`, `waitid` — всё есть в libc 0.2.191),
rfd (диалог папки)

## Назначение

Собрать и запустить демон, CLI и UI на macOS, не размазывая `#[cfg(target_os)]` по
коду: весь OS-зависимый код — в одном крейте, остальные крейты платформонезависимы.
Контракты изоляции (PLAN 4.5), которые macOS выполнить не может, деградируют явно и
задокументированно, а не молча.

## Что сейчас Linux-only

Три вида проблем: **не компилируется** (блокирует сборку), **молча ломается**
(компилируется, но читает `/proc`, получает ошибку и ведёт себя неверно) и
**деградирует** (на macOS функции нет, `None`/0 — это правильный ответ).

### Не компилируется

| Где | Что | Почему |
|---|---|---|
| `daemon/src/server.rs:46` | `nix::sys::prctl::set_child_subreaper` | модуль `prctl` в nix только `target_os = "linux"` |
| `daemon/src/manager.rs:73` | `nix::sys::wait::waitid` в reaper | в nix 0.29 `waitid` нет для Apple (в libc есть: `libc::waitid`, `P_ALL`, `WNOWAIT`) |
| `ui/src/main.rs:1004` | `PlatformSpecific { application_id }` | поле есть только в Linux-варианте `PlatformSpecific` iced |
| `daemon/tests/inv_kill9.rs:41` | `libc::prctl` | только Linux |

### Молча ломается

| Где | Что | Что будет на macOS |
|---|---|---|
| `protocol/src/client.rs:49` `daemon_pid()` | зомби-проверка через `/proc/pid/stat`, `?` на ошибке | **всегда `None`**: CLI/UI считают демон мёртвым, `restart_daemon` не может его остановить, `spawn_daemon` запускает второй (упрётся в flock) |
| `protocol/src/client.rs:58` `daemon_stale()` | `/proc/pid/exe` → `(deleted)` | всегда `false` — после пересборки старый демон не перезапускается |
| `core/src/detect.rs:404` | `/proc/*/cmdline`, `environ`, `stat` | чужие сессии и `host_of` пропадают без ошибки |
| `core/src/stats.rs` | RSS/CPU/диск по sid из `/proc` | у всех сессий 0 CPU/памяти, watchdog не видит пиков |
| `core/src/stats.rs:217` `peak_rss_kb` | `VmHWM` из `/proc/pid/status` | `None` |
| `daemon/src/registry.rs:344,356` `health()` | зомби и RSS демона (`statm`, страница 4096 захардкожена) | зомби 0, RSS демона 0 |
| `ui/src/app/window.rs:17` | `xdg-open` | ссылки не открываются |
| `ui/src/main.rs:943` | `zenity` | выбора папки нет |
| `ui/src/notify.rs:64` | `notify-send` | уведомлений нет |
| `ui/src/main.rs:977` | `ICED_PRESENT_MODE=mailbox` | Metal в wgpu не умеет Mailbox — проверить на маке, ожидаемо нужен `vsync` |

### Деградирует корректно (менять не нужно)

- `core/src/budgets.rs` — режим определяется в рантайме: нет `/sys/fs/cgroup`,
  `systemd-run`, `prlimit` → `BudgetMode::None`. Кода под macOS не нужно.
- `stats::own_scope`, `stats::cgroup_usage` — читают `/proc`/`/sys/fs/cgroup`, на macOS
  возвращают `None`, вызывающий код уходит в ветку «по sid».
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

Единственное место с `#[cfg(target_os)]`: `src/linux.rs`, `src/macos.rs`, `src/lib.rs`
реэкспортирует нужный. Отдельный крейт, а не модуль `core`: он нужен и `protocol`,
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
pub fn processes() -> Vec<ProcInfo>                // один проход: stats, detect, health
pub fn proc_info(pid: i32) -> Option<ProcInfo>
pub fn args_env(pid: i32) -> Option<(Vec<String>, Vec<(String, String)>)>
pub fn peak_rss_kb(pid: i32) -> Option<u64>
pub fn become_subreaper() -> std::io::Result<bool> // macOS: Ok(false)
/// waitid(P_ALL, WEXITED|WNOWAIT): pid завершившегося ребёнка без reap.
pub fn peek_exited() -> std::io::Result<Option<i32>>
pub fn open_url(url: &str) -> std::io::Result<()>  // xdg-open / open
pub fn notify(title: &str, body: &str)             // notify-send / osascript
```

Чего в `sys` нет (в отличие от первой версии доки):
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
- **Бюджеты (4.5.2).** Ядерных лимитов памяти и pids нет → режим `none` (уже сейчас,
  рантайм-детект), учёт по sid остаётся. Отдельный шаг (по решению): мягкий лимит в
  watchdog — `rss > memory_max` → SIGTERM, через секунду SIGKILL группе, статус
  `oom-killed`. Пригодится и Linux без systemd.
- **health.** Зомби и RSS демона — через `sys::proc_info`.

### UI

- **Хоткеи.** Хоткеи приложения → `m.command()` (Cmd на macOS, Ctrl на Linux); ввод в
  терминал остаётся на `control()` (Ctrl-C должен дойти до агента). Места:
  `app/keys.rs:181,215`, `main.rs:620` (`CtrlHeld` — подсветка номеров),
  `termw.rs:355,454,481,535,577` (Ctrl-клик по ссылке и Ctrl-скролл → Cmd на macOS).
  В терминале Cmd-C/Cmd-V — копировать/вставить, Cmd-* в агента не уходит
  (`termw/input.rs:24,53` сейчас кодирует `logo()` в kitty-модификатор — на macOS
  отрезать).
- **Option.** На macOS Option+буква даёт символ (`Option-B` → `∫`), а агенту нужен
  Meta (`ESC b`, перемотка по словам). Нужна настройка «Option as Meta» (по умолчанию
  вкл., как в iTerm2/Ghostty); проверить, что iced отдаёт `Key` без композиции.
- **Меню и выход.** winit на macOS создаёт стандартное меню с Quit (Cmd-Q) и вызывает
  `terminate:` — проверить, что `save_ui_state` успевает (иначе ловить
  `window::close_requests` / сохранять по изменению). Cmd-W, Cmd-H, Cmd-M — системные.
- **Выбор папки:** `zenity` → `rfd` (NSOpenPanel на macOS, xdg-portal на Linux) —
  заодно снимает внешнюю зависимость от zenity. Диалог асинхронный (`AsyncFileDialog`),
  на macOS обязан идти с главного потока — проверить с iced.
- **Ссылки:** `xdg-open` → `sys::open_url`.
- **Уведомления:** `notify-send` → `sys::notify` (`osascript -e 'display notification …'`,
  без зависимостей; экранировать кавычки).
- **`application_id`** — `#[cfg(target_os = "linux")]` в одном месте `main.rs`.
- **Present mode:** на macOS не выставлять `mailbox` по умолчанию.
- **Окружение из Finder.** Приложение из Finder/Dock получает окружение launchd:
  урезанный PATH (`/usr/bin:/bin:/usr/sbin:/sbin`), нет `LANG`, нет ключей из
  `.zshrc` (`ANTHROPIC_API_KEY`, nvm, Homebrew). `$SHELL -lc` недостаточно: zsh читает
  `.zshrc` только в интерактивном режиме, а PATH на маке обычно там. При старте UI один
  раз `$SHELL -lic 'env -0'` (таймаут 3 с, вывод — после маркера, чтобы отрезать мусор
  из rc), импортировать PATH, LANG/LC_*, остальные переменные, которых нет в своём
  окружении, — до первого `spawn_daemon` (демон наследует окружение). Если демон уже
  поднят из терминала — у него полное окружение, импорт ничего не ломает.
- **`host_of`:** Terminal (`Terminal`), iTerm2 (`iTerm2`), Ghostty (`ghostty`),
  Warp (`stable`/`Warp`), VS Code (`Code Helper`, `Electron`), Cursor, Zed (`zed`).
  На macOS `comm` обрезан до 16 байт — сравнивать по `proc_pidpath` (путь внутри
  `.app`).
- Ретина (scale 2.0) и Metal — чек-лист из `terminal-render.md`.

### Файловая система

- `/tmp` → `/private/tmp`, `/var` → `/private/var`: `canonicalize` (`store.rs:216,382,404`,
  `cli/main.rs:195`, `ui/data.rs:136`) даёт `/private/…`, а `temp_dir()` — без.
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

Интеграционные тесты, завязанные на Linux:

| Файл | Что | Решение |
|---|---|---|
| `daemon/tests/inv_kill9.rs` | `libc::prctl`, `/proc` | `#![cfg(target_os = "linux")]` (subreaper-инвариант Linux-only) |
| `daemon/tests/inv_daemon_kill9.rs:17` | `read_dir("/proc").unwrap()` | через `sys::processes()` |
| `daemon/tests/inv_many_sessions.rs`, `inv_flood.rs`, `inv_slow_client.rs` | `VmRSS` из `/proc/self/status` | `sys::proc_info(std::process::id())` |
| `daemon/tests/inv_runaway_cpu.rs` | `/proc` | через `sys` |
| `daemon/tests/e2e.rs:182` | `/proc/pid/stat` | через `sys` |
| `core/tests/core_tests.rs:468` | `/proc/self/cgroup` `.unwrap()` | `#[cfg(target_os = "linux")]` на тест |
| `core/src/budgets.rs` тесты | ожидают systemd-run/prlimit | ветка `None` уже есть — проверить |

Новые: парсер `KERN_PROCARGS2` (на фикстуре), `processes()` видит себя с верным sid и
ненулевым CPU (обе ОС), `daemon_pid()` находит живой процесс и отвергает зомби,
stale по `dev:inode`.

## Этапы (каждый — отдельный PR)

0. [x] **Разведка на маке.** *(сделано пользователем на маке)* rustup, `cargo check --workspace`; записать полный список
       ошибок компиляции (ожидаются 4 из таблицы). Проверить вопросы «проверить» из
       доки: `os.tmpdir()` у Claude, путь opencode, Mailbox на Metal, inode после
       `cargo build`.
1. [x] **Крейт `sys`, перенос Linux-кода.** *(сделано: PR #66)* Чистый рефакторинг, поведение Linux не
       меняется: `processes/proc_info/args_env/peak_rss_kb` (из `stats.rs`,
       `detect.rs`, `registry.rs`, `client.rs`), `become_subreaper`, `peek_exited`
       (на Linux — тот же nix), `open_url`, `notify`. `statm`×4096 → `_SC_PAGESIZE`.
       Тесты читают процессы через `sys`. CI зелёный, `rg '/proc' crates --glob
       '!crates/sys/**'` пусто, кроме cgroup-кода в `stats.rs`.
2. [x] **Stale по `dev:inode`** *(сделано: PR #67)* + зомби-проверка `daemon_pid()` через `sys`.
       Совместимость со старым `daemon.pid`.
3. [x] **`sys::macos`; демон + CLI.** *(сделано: PR #75 + sid-sweep; ручной прогон на Apple Silicon 2026-10-28 — new, ls, log, `daemon --restart` с resume, `kill -9` агента: failed, сирот и зомби нет; интерактивный attach не проверялся)* Реализация на `proc_*`/`sysctl`/`waitid`,
       `cfg` для `application_id` и `inv_kill9`. sid-sweep при stop и при выходе
       лидера. CI: job `macos-latest` (fmt, clippy `-D warnings`, test) — сначала
       только `-p protoagent-sys -p protoagent-core -p protoagent-protocol
       -p protoagent-daemon -p protoagent-cli`, UI добавить на этапе 4.
       Руками: `protoagent new`, attach/detach, `daemon --restart` с resume,
       `kill -9` агента.
4. [x] **UI.** *(сделано в коде; живые нажатия на маке — за пользователем)*
       - хоткеи, Cmd-C/V в терминале, Cmd-клик по ссылке — пресет `macos` настраиваемых
         клавиш (`components/keys.md`, этапы 1–3);
       - выбор папки — NSOpenPanel через `rfd`, только на macOS; на Linux пока `zenity`, пока
         его нельзя проверить там;
       - Option as Meta — настройка в Settings, по умолчанию вкл. (выкл.: Option набирает
         символ без ESC);
       - окружение login-shell при запуске не из терминала (`ui/src/shell_env.rs`), проверено
         запуском с окружением как у launchd;
       - `host_of` — по `.app` в пути бинаря предка (`sys::exe_path`);
       - `sys::open_url`, `sys::notify` — с этапа 1; UI в CI на macOS — с этапа 3;
       - Cmd-Q: UI пишет `ui.json` после каждого изменения состояния, выход меню ничего не
         теряет;
       - ретина: снимки окна в 2× резкие. Present mode (`no_vsync` → Immediate на Metal) и
         tearing — проверить глазами.
5. [x] **`.app` bundle** *(сделано)*: `scripts/install-macos.sh` — бандл в `~/Applications`,
       `packaging/Info.plist`, `.icns` из `packaging/protoagent.svg` встроенными `sips` и
       `iconutil` (поля по сетке иконок macOS), ad-hoc `codesign`, CLI симлинком в
       `~/.local/bin` (соседей бинари ищут по реальному пути: `client::sibling_bin`), раздел в
       README. Проверено: запуск через `open` (как из Finder) — демон из бандла с полным `PATH`,
       `claude` находится.
6. [ ] (опционально) мягкий лимит памяти в watchdog; обновить PLAN 4.5.2/4.5.4.

Порядок 1 → 2 можно делать на Linux без мака; с этапа 3 нужен мак или хотя бы
CI-раннер `macos-latest`. `cargo check --target aarch64-apple-darwin` на Linux не
работает: `libsqlite3-sys` (bundled) собирает C и требует Apple SDK.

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
- ~~«Option as Meta» — настройка или всегда вкл.?~~ Настройка в Settings, по умолчанию вкл.
