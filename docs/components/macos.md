# Компонент: порт на macOS

Milestone: M7
Зависимости: libc (Apple-функции `proc_*`, `sysctl`), rfd (диалог папки)

## Назначение

Собрать и запустить демон, CLI и UI на macOS, не размазывая `#[cfg(target_os)]` по
коду: весь OS-зависимый код — в одном крейте, остальные крейты платформонезависимы.
Контракты изоляции (PLAN 4.5), которые macOS выполнить не может, деградируют явно и
задокументированно, а не молча.

## Что сейчас Linux-only

| Где | Что | macOS |
|---|---|---|
| `daemon/src/server.rs` | `prctl(PR_SET_CHILD_SUBREAPER)` | нет аналога — **не компилируется** |
| `core/src/stats.rs` | RSS/CPU/диск из `/proc`, cgroup-scope, `VmHWM` | `proc_pidinfo`, `proc_pid_rusage` |
| `core/src/detect.rs` | `/proc/*/cmdline`, `environ`, `stat` (чужие сессии, `host_of`) | `sysctl(KERN_PROCARGS2)`, `proc_pidinfo` |
| `core/src/budgets.rs` | `systemd-run --scope`, `prlimit` | cgroups нет |
| `protocol/src/client.rs` | зомби через `/proc/pid/stat`; stale-бинарь через `/proc/pid/exe` → `(deleted)` | другой механизм (см. ниже) |
| `daemon/src/registry.rs` | health: зомби и `statm` (страница захардкожена 4096) | `proc_pidinfo` |
| `ui` | `zenity`, `xdg-open`, Wayland `application_id`, хоткеи на `control()` | NSOpenPanel, `open`, Cmd |
| `packaging/`, `scripts/install.sh` | `.desktop`, hicolor-иконка | `.app` bundle |

Работает как есть: Unix-сокет (путь `~/.protoagent/daemon.sock` < 104 байт),
`File::try_lock` (flock), `killpg`, `setsid` в portable-pty, `localtime_r`, arboard,
wgpu (Metal).

## Архитектура

### Крейт `crates/sys` (`protoagent-sys`)

Единственное место с `#[cfg(target_os)]`: `src/linux.rs`, `src/macos.rs`, `src/lib.rs`
реэкспортирует нужный. Отдельный крейт, а не модуль `core`: он нужен и `protocol`,
который ниже `core` в графе. Трейта нет — в каждой сборке ровно одна реализация,
свободные функции с одинаковой сигнатурой. Новых зависимостей нет: всё есть в `libc`.

```rust
pub struct ProcInfo {
    pub pid: i32, pub ppid: i32, pub sid: i32, pub zombie: bool, pub comm: String,
    pub rss_kb: u64, pub cpu_ms: u64, pub disk_read: u64, pub disk_write: u64,
}
pub fn processes() -> Vec<ProcInfo>               // один проход: stats, detect, health
pub fn proc_info(pid: i32) -> Option<ProcInfo>
pub fn args_env(pid: i32) -> Option<(Vec<String>, Vec<(String, String)>)>
pub fn peak_rss_kb(pid: i32) -> Option<u64>
pub fn become_subreaper() -> std::io::Result<bool> // macOS: Ok(false)
pub fn open_url(url: &str) -> std::io::Result<()>
// бюджеты: режим и обёртка команды — способность платформы
pub fn budget_mode() -> BudgetMode
pub fn wrap_command(cmd: &str, budgets: &Budgets) -> String
// учёт по своей cgroup (только Linux; на macOS всегда None)
pub fn scope_usage(pid: i32) -> Option<Usage>
```

`core::stats`, `core::detect`, `core::budgets`, `protocol::client`, `daemon::registry`
и `daemon::server` вызывают только `sys`. Парсинг размеров (`parse_size`) и
`shell_quote` остаются в `core` — они не зависят от ОС.

macOS-реализация:
- список pid — `proc_listallpids`;
- ppid, состояние (зомби), comm — `proc_pidinfo(PROC_PIDTBSDINFO)`; sid — `getsid(pid)`;
- RSS, CPU, диск, пик — `proc_pid_rusage(RUSAGE_INFO_V4)` (`ri_resident_size`,
  `ri_user_time + ri_system_time`, `ri_diskio_bytes*`, `ri_lifetime_max_phys_footprint`);
- argv и окружение — `sysctl([CTL_KERN, KERN_PROCARGS2, pid])` (только процессы
  своего пользователя — для detect этого достаточно).

### Устаревший демон: идентичность бинаря вместо `/proc/pid/exe`

Демон при старте пишет в `daemon.pid` рядом с pid `dev:inode` своего бинаря.
Клиент сравнивает с текущим `protoagentd` рядом с собой: `install` заменяет файл →
новый inode → stale. Одинаково на обеих ОС, `protocol` больше не читает `/proc`.
Старый формат `daemon.pid` (только pid) читается как «версия неизвестна» → прежнее
поведение на Linux.

### Изоляция (PLAN 4.5) на macOS

- **Subreaper (4.5.4).** Нет. Осиротевшие внуки уходят к launchd — зомби не копятся
  (launchd их реапит), но демон их не видит. Компенсация: при stop и при выходе
  лидера, кроме `killpg`, — проход по `processes()` и SIGTERM → SIGKILL всем с
  `sid == leader`. Потомки, сменившие sid (`setsid`, двойной fork), не отслеживаются —
  известный потолок, фиксируется в PLAN 4.5.4.
- **Бюджеты (4.5.2).** Ядерных лимитов памяти и pids нет → режим `none`, учёт по sid
  остаётся. Отдельный шаг (по решению): мягкий лимит в watchdog — `rss > memory_max`
  → SIGTERM, через секунду SIGKILL группе, статус `oom-killed`. Пригодится и Linux
  без systemd.
- **health.** Зомби и RSS демона — через `sys::proc_info`.

### UI

- Хоткеи приложения → `m.command()` (Cmd на macOS, Ctrl на Linux); ввод в терминал
  остаётся на `control()` (Ctrl-C должен дойти до агента). Аудит `app/keys.rs`,
  `termw.rs`, `termw/input.rs`, `main.rs`; Cmd-C/Cmd-V в терминале, Cmd-Q.
- Выбор папки: `zenity` → `rfd` (NSOpenPanel на macOS, xdg-portal на Linux) —
  заодно снимает внешнюю зависимость от zenity.
- Ссылки: `xdg-open` → `sys::open_url` (`open` на macOS).
- `application_id` (Wayland) — под `cfg` в `sys`-хелпере настроек окна или
  `#[cfg(target_os = "linux")]` в одном месте `main.rs`.
- PATH: приложение из Finder получает урезанный PATH, `claude`/`opencode` не
  находятся. При старте UI один раз взять `$SHELL -lc 'printf %s "$PATH"'` и выставить
  до первого `spawn_daemon` (демон наследует окружение).
- `host_of`: Terminal, iTerm2, Ghostty, VS Code (`Code Helper`).
- Ретина (scale 2.0) и Metal — чек-лист из `terminal-render.md`.

### Упаковка

`protoagent.app`: `Contents/Info.plist`, `Contents/Resources/protoagent.icns` (из svg),
три бинаря в `Contents/MacOS/` (`spawn_daemon` ищет `protoagentd` рядом с exe — схема
подходит). Ad-hoc `codesign --sign -`. `scripts/install-macos.sh` собирает bundle в
`~/Applications`. launchd-агент не нужен: демон поднимается по требованию.

## Этапы (каждый — отдельный PR)

0. [ ] Toolchain на маке (rustup); зафиксировать, что `cargo check` падает на `prctl`.
1. [ ] Крейт `sys`, перенос Linux-кода. Чистый рефакторинг: поведение Linux не
       меняется, CI зелёный.
2. [ ] Stale-детект по `dev:inode` бинаря.
3. [ ] `sys::macos`; демон + CLI собираются и работают. CI: job `macos-latest`
       (fmt, clippy, test); тесты на cgroup/`/proc` — `#[cfg(target_os = "linux")]`
       или через `sys`; sid-sweep при stop.
4. [ ] UI: Cmd-хоткеи, `rfd`, `open_url`, PATH из login shell, проверка ретины/Metal.
5. [ ] `.app` bundle, `scripts/install-macos.sh`, раздел в README.
6. [ ] (опционально) мягкий лимит памяти в watchdog; обновить PLAN 4.5.2/4.5.4.

## Приёмка

- `cargo test --workspace` зелёный на `ubuntu-latest` и `macos-latest`.
- На macOS: окно из `.app`, запуск claude и opencode, attach/detach, рестарт демона
  с resume, `kill -9` агента → сессия `failed`, зомби = 0, сироты с тем же sid убиты.
- На Linux поведение не изменилось (тесты-инварианты 4.5.7).

## Открытые вопросы

- Только Apple Silicon или ещё x86_64 (universal binary)?
- Нужна ли подпись Developer ID и нотаризация, или хватает ad-hoc для локальной сборки?
- Мягкий лимит памяти (этап 6) — делать или на macOS достаточно учёта?
