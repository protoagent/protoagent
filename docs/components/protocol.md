# Компонент: `protocol` — wire-протокол v2

Milestone: M1 (фрейминг+handshake+cursor) / M6 (TLS, подписки, сжатие)
Зависимости: serde, serde_json, bytes, tokio-util (codec), zstd (M6)

## Назначение

Единственный язык общения демон ↔ клиенты. Требования: (1) обратная
совместимость с Go v1 (line-delimited JSON) — иначе не работает приёмка M1;
(2) remote-ready: фрейминг, cursor, auth, подписки; (3) дешёвый на горячем
пути (output-стриминг — тысячи сообщений/сек на сессию).

## Режимы работы сервера

| Режим | Транспорт | Фрейминг | Кто использует |
|---|---|---|---|
| `v1-line` | unix-сокет | `\n`-delimited JSON | Go-клиенты (совместимость, M1 приёмка) |
| `v2-frame` | unix/TCP+TLS | u32-LE length-prefix + флаги | Rust-клиенты, fleet |

Негоциация в handshake: клиент первым сообщением шлёт `Hello{proto, client,
auth, caps[]}`; сервер отвечает `HelloAck{proto, caps}`. В `v1-line`-режиме
демон для Go-клиентов НЕ шлёт неизвестных ему событий без запроса — Go-клиенты
игнорируют неизвестные `type` (проверено: Go-код фильтрует по `switch`).

## Типы сообщений (serde, `#[serde(tag)]`)

```rust
enum Request {
  Hello { proto: u16, client: String, auth: Auth, caps: Vec<Cap> },
  List, Create{ name, profile, workdir, overrides }, Ensure{ id, profile, workdir },
  Stop{ id }, Restart{ id, profile: Option<String> }, Delete{ id },
  Attach{ id, after: Option<Cursor> },            // Cursor = (file_gen, byte_off)
  Input{ id, data: Bytes }, Resize{ id, cols, rows },
  Detach{ id }, Signal{ id, sig }, Subscribe{ topics: Vec<Topic> },
  Ping,
}
enum Response { Ok{ id, data: Value }, Err{ id, code: ErrCode, msg } }
enum Event     { Output{ id, data: Bytes }, TailEnd{ id }, Status{ id, status, exit, reason },
                 Gap{ id, dropped: u64 }, Stats{ id, mem_peak, mem_cur, pids, out_rate },
                 Artifact{ id, art }, TopicEvent{ topic, payload } }
```

Ключевые отличия от Go v1: `Ensure`, `Cursor`, `Gap`, `Stats`, `Artifact`,
`Signal`, `Subscribe`; `reason` у статуса (`exited|oom|killed|daemon`).

## Фрейминг v2

```
[u32 LE len][u8 flags][payload]
flags bit0: payload = zstd
```
- Лимит фрейма: 1 МБ (output-чанки 32КБ); превышение = протокольная ошибка, коннект рвётся.
- `Bytes` — serde с base64 в JSON-режиме (v1-совместимость) и сырой во фреймовом.

## Ошибки

`ErrCode` — закрытый enum (`NotFound, AlreadyExists, NotRunning, Denied,
BudgetExceeded, DaemonBusy, Internal`), маппится в HTTP-подобные коды для web.

## Тесты

- Roundtrip: каждый тип — serde JSON + framed (property-based, proptest).
- Совместимость: golden-файлы сообщений Go v1 (записаны из Go-демона).
- Fuzz: мусор в сканере — коннект рвётся, демон жив.
- Perf: 100k output-фреймов серриализация+парс < 1с (release).

## Перф-заметки

- Base64 только в v1-line; v2 — сырые байты → минус 33% объёма и две аллокации.
- `Bytes = bytes::Bytes` (Arc-based) — нулевые копии при fanout.
- Кодек: `tokio_util::codec::Encoder/Decoder` — единый для обоих режимов.
