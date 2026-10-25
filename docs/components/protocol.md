# Компонент: `protocol` — wire-протокол v2

Milestone: M1 (фрейминг+handshake+cursor) / M6 (TLS, подписки, сжатие)
Зависимости: serde, serde_json, bytes, tokio-util (codec), zstd (M6)

## Назначение

Единственный язык общения демон ↔ клиенты. Требования: (1) обратная
совместимость с Go v1 (line-delimited JSON) — иначе не работает приёмка M1;
(2) remote-ready: фрейминг, cursor, auth, подписки; (3) дешёвый на горячем
пути (output-стриминг — тысячи сообщений/сек на сессию).

## Режим работы (единственный)

| Транспорт | Фрейминг | Кто использует |
|---|---|---|
| unix-сокет (M1) / TCP+TLS (M6) | u32-LE length-prefix + флаги | все клиенты (Rust) |

Решение 2026-10-23: Go-клиентов нет → двойной режим (v1-line) **отменён**,
кодек один. Механика v1-line (JSON по сокету, Go-клиент читает) подтверждена
спайком до удаления референса — см. REPORT §3.

Handshake первым фреймом: клиент шлёт `Hello{proto, client, auth}`, сервер
отвечает `HelloAck{proto, server}`. Неподдерживаемый `proto` → ack с
`server: "incompatible …"` и закрытие коннекта. `auth` пока игнорируется (M6).

## Фактические сообщения (v2, `crates/protocol/src/lib.rs`)

Запрос — JSON-фрейм `{"id": N, "action": "<snake_case>", ...params}`:

```
list | health
create  {name, profile, workdir, env}
ensure  {name, profile, workdir, session_id?, env}   // create-or-resume, лог O_APPEND
stop | delete | artifacts {name}
restart {name, profile?} | signal {name, sig}
input {name, data} | resize {name, cols, rows}
attach  {name, after_gen (не используется), after_off}
```

Ответ — `{"id", "ok", "error"?, "data"?}`. `data` для create/ensure —
`SessionInfo` (в т.ч. `agent_session_id`: id, назначенный профилем при
запуске, напр. `claude --session-id`). Ошибки — строкой (закрытого `ErrCode`
пока нет).

### Attach-коннект

После `attach` коннект становится выделенным:

```
сервер → ack {ok}
       → [Gap{dropped}]            // если cursor протух
       → binary-фреймы хвоста (≤32КБ, всего ≤512КБ)
       → {"type":"tail_end","offset":N}   // N = длина истории; cursor клиента
       → [{"type":"status",...}; закрытие, если сессия уже не running]
       → live: binary-фреймы вывода … {"type":"status","status","exit_code"}
клиент → binary-фреймы = ввод в PTY; JSON {"type":"resize","cols","rows"}
```

- Cursor = длина сохранённой истории (все сегменты лога). Протух — если
  `after_off > total` (ротация вытеснила сегмент) или отставание > 512КБ →
  `Gap` + полный хвост, клиент сбрасывает экран.
- Хвост, offset и подписка берутся атомарно (под локом лога) — без дыр и дублей.
- Медленный подписчик (очередь 1024 чанка полна) отключается; клиент (UI и
  CLI) переподключается с cursor и добирает пропущенное из лога — продюсер
  никогда не ждёт.

## Запланировано (M6), в коде нет

```rust
// цель, а не факт:
enum Event { Stats{..}, Artifact{..}, TopicEvent{topic, payload} }
Request::Subscribe{ topics }, Request::Ping, Cursor = (file_gen, byte_off)
ErrCode { NotFound, AlreadyExists, NotRunning, Denied, BudgetExceeded, DaemonBusy, Internal }
```

- flags bit1: zstd-сжатие payload; батчинг ≤16КБ/≤30мс; heartbeat.
- `Bytes = bytes::Bytes` для zero-copy fanout (сейчас `Vec<u8>`, клон на подписчика).

## Фрейминг v2

```
[u32 LE len][u8 flags][payload]
flags bit0: payload — сырые байты (вывод/ввод PTY), иначе JSON
```
- Лимит фрейма: 4 МБ (`MAX_FRAME`); output-чанки ≤32КБ; превышение — ошибка, коннект рвётся.
- Сырые байты во фреймах, без base64.

## Тесты

- `protocol/tests`: roundtrip фрейминга, лимит размера, flatten-парсинг запроса,
  сериализация cursor-параметров.
- `daemon/tests/e2e.rs`: attach через настоящий сокет — tail_end{offset},
  status, реконнект по cursor без повторов.
