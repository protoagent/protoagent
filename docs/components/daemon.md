# Компонент: `daemon` — супервизор сессий

Milestone: M1 (ядро) / M2 (stats) / M4.5→M1 (изоляция)
Зависимости: tokio (rt, net, sync, signal, time), portable-pty, nix (prctl,
waitpid, killpg), cgroups-rs (опц.), tracing

## Назначение

Единственный владелец PTY-процессов агентов. Хранит реестр сессий, реализует
жизненный цикл, изоляцию (4.5), стриминг вывода подписчикам, health-API.

**Важно (аудит):** агенты НЕ спавнятся через `tokio::process` — его SIGCHLD-
драйвер конфликтует с нашим subreaper-циклом `waitpid(-1)`. Спавн —
`std::process`/portable-pty + выделенный поток-рипер.

## Структуры

```rust
struct Session {
  meta: SessionMeta,          // id (=assignment id), name, profile, workdir, статус, timing
  proc: ChildHandle,          // pty master fd, pgid, killguard
  log: RotatingLog,           // append, 64МБ × 3, генерация файла для Cursor
  out: OutputHub,             // ring 16МБ + fanout подписчикам (bounded, drop+gap)
  extractor: ExtractorTap,    // (M2) tap → core::extract
  budget: Budget,             // cgroup/rlimit из профиля
  stats: Stats,               // peaks, rates — в *.stats.json
}
struct Registry { map: DashMap<SessionId, Arc<Session>>, order: Vec<SessionId> }
```

## Потоки (треды/задачи)

| Задача | Что делает | Бюджет |
|---|---|---|
| `per-session reader` | read(pty) → ring + log + hub + tap | чтение 64КБ-чанками; без аллокаций на чанк (Bytes pool) |
| `reaper` (один на демон) | `waitpid(-1, WNOHANG)` цикл по SIGCHLD | завершённые дети: статус → session, внуки: reap+счёт; ЗОМБИ=0 инвариант |
| `watchdog` | health: RSS/cgroup/peaks, runaway-детект, oom_kill events | 1 сек тик |
| `listener` | unix(+TCP M6) accept → codec (v2-frame) | — |
| `idle-рotator` | ротация логов, LRU-вытеснение ring неактивных | 30 сек тик |

## Жизненный цикл сессии

```
create/ensure ──► spawn(profile.cmd, setsid, env, cwd, cgroup/rlimit)
                    │
              ┌─────┴──────┐
              ▼            ▼
        reader loop    reaper следит
              │            │ exit
              ▼            ▼
        status: running  stopped|failed|oom(killed by memory.events)
stop: SIGTERM(группа) → 5s → SIGKILL(группа) → join reaper → log сохраняется
ensure: если stopped → старт с O_APPEND (лог/история НЕ стирается; фикс пробела Go)
```

## Изоляция (см. PLAN 4.5)

- `prctl(PR_SET_CHILD_SUBREAPER)` при старте демона — внуки репарентятся к нам.
- cgroups v2: `systemd-run --user --scope` (fallback: прямая запись; fallback
  без cgroup: prlimit). Флаг-детект делегации контроллеров при старте —
  в health: `budget_mode: cgroup|prlimit|none`.
- Все очереди bounded; подписчик медленный → `Gap{dropped}`.

## Persistence

- `sessions.json` — в формате Go v1 (совместимость), запись атомарно (tmp+rename)
  при каждой мутации.
- На старте: всё, что было `running` → помечено `stopped`; политика
  `resume-on-start = manual|auto` — авто-resume по профилям.

## Health API

`health()` → RSS демона, budget_mode, на сессию: mem_cur/peak, out_rate,
pids, zombies, ring usage, gap-счётчики. Прокачивается в UI и в M6-stats.

## Тесты

- Unit: registry, rotating log, ring+gap, codec-обвязка.
- Интеграция (фейковый агент `sh -c 'cat; echo …'`): start/echo/resize/stop;
  гигабайт вывода → RSS демона ≤ бюджет+ε; `kill -9` → зомби 0; рестарт →
  история в хвосте; 100 сессий → стабильно.
- Soak: 30 минут под нагрузкой, утечек нет (RSS плоский).

## Перф-бюджеты

| Метрика | Цель |
|---|---|
| keystroke → PTY write | < 1мс |
| PTY chunk → подписчики | < 5мс, без аллокаций сверх Bytes-пула |
| RSS демона, 10 активных сессий | < 80 МБ |
| CPU при 3 стримящих сессиях | < 3% ядра |
