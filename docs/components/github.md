# План: интеграция с GitHub — расширенные артефакты PR/issue

Версия: 1.3 (2026-10-30) · Статус: фазы 1–2 сделаны (GraphQL, цепочка токенов без device flow, кэш), остальное — план
Основание: обсуждение 2026-10-25 (метаданные в рельсе, diff→PR), код артефактов `crates/core/src/extract.rs`.

---

## 0. v0 — implemented (gh CLI, no token chain)

**Superseded (2026-10-28):** `github.rs` now talks to GraphQL directly (`ureq` + `rustls`):
token chain env → `gh auth token` → `git credential fill`, one batched query per refresh
(an alias per PR/issue artifact and per session branch, ≤ 50 per request), cache
`~/.protoagent/cache/github.json`, refresh planner `github::plan` (§5). The UI poller is
`crates/ui/src/app/gh.rs` and covers every session, not just the inspected one.
The v0 notes below are history.

**Artifacts of a Claude session (2026-10-31):** the transcript and its subagents' transcripts
are the only source of PRs, issues and links (`extract::transcript_artifacts`). A PR or issue
counts with evidence: a successful `gh pr|issue <verb>`, `gh api repos/o/r/pulls/N`, an MCP
`*pull_request*` call, the URL `gh pr create` printed, or GitHub's `remote:` answer to a push.
URLs in tool output and prose are quotes. Links are those in the final answer of a turn. Such
an artifact stays when GitHub says "not found": the token has no access. What older versions
cached in `extracted.json` is ignored once a transcript exists.

The smallest useful slice, shipped before phases 1–5:

- `crates/core/src/github.rs`: `fetch(kind, url)` runs
  `gh pr view <url> --json state,isDraft,statusCheckRollup,reviewDecision` /
  `gh issue view <url> --json state`; `parse(json)` → `Status { state, checks, review }`.
  Auth is whatever `gh` already has. Any failure (gh missing, not logged in, no access)
  → no status; only the first failure is logged to stderr.
- Caller: the UI (`App::gh_poll`, `crates/ui/src/main.rs`), off the UI thread via
  `perform` (`spawn_blocking`). Only `pr`/`issue` artifacts of the session shown in the
  inspector's Artifacts tab are fetched; in-memory cache `App.gh` by url, TTL 60 s
  (also the retry interval after a failure). No disk cache, no batching.
- Render: a pill before the link in the inspector — open green, draft dim, merged
  magenta, closed red; CI dot (green/red/yellow); review `✓` approved / `✗` changes.
- Phases below (GraphQL batching, token chain, disk cache, table chips, card) remain
  the plan; v0's `Status` grows into `PrInfo`/`IssueInfo`.

---

## 1. Цель

Сейчас артефакт PR — это чип со ссылкой (`Artifact { kind: "pr", url, … }` в
`<id>.extracted.json`). Хотим видеть прямо в дашборде состояние PR:

- открыт / черновик / смержен / закрыт;
- ревью: аппрувы, запрошенные изменения — и от кого;
- CI: прошёл / упал / идёт;
- конфликты (mergeable), ветка, автор, `+/−` строк.

То же для issue: открыт/закрыт, метки, исполнитель.

**Не цели v1:** действия над PR из protoagent (approve, комментарии, re-run CI), GitLab,
уведомления при закрытом окне (см. §11). Исключение — два явных действия с экрана PR
(решение 2026-10-30, `docs/ui/REDESIGN.md`): **Merge** и **Send log**, см. §9.

---

## 2. Решения

| Вопрос | Решение | Почему |
|---|---|---|
| Источник данных | **GitHub GraphQL API** напрямую (`https://api.github.com/graphql`) | один запрос с алиасами забирает все PR сразу; без внешних бинарей |
| MCP GitHub | **не используем** | MCP — протокол вызова инструментов LLM-агентом; protoagent — обычный клиент, лишний процесс и JSON-RPC без выгоды |
| SSH-ключ для API | **невозможно** | API GitHub принимает только токены (PAT, OAuth, GitHub App); SSH-ключи — только для git-транспорта и подписи коммитов. Идею «взять то, что уже есть на компьютере» реализует цепочка токенов (§3) |
| Где код | `crates/core/src/github.rs` | им пользуются UI и позже CLI (`protoagent ls` со статусами) |
| Кто вызывает | демон ноды (`github::poll`, запросы `github*`, fleet.md этап 3); UI спрашивает демон | токен ноды остаётся на ноде, токен клиента по протоколу не ходит (fleet.md Р7). Демон без этих запросов — UI опрашивает сам (до M6 этапа 4) |
| Хранение результатов | отдельный глобальный кэш по URL, **не** в `extracted.json` | формат `extracted.json` заморожен (v1); один PR встречается в нескольких сессиях; данные производные |
| HTTP-клиент | `ureq` + `rustls` (блокирующий, маленький) | async не нужен — вызов уже в фоновом потоке; rustls всё равно появится в fleet (M6) |

---

## 3. Авторизация: цепочка токенов

Токен берётся из первого сработавшего источника — у большинства разработчиков
ничего настраивать не придётся:

| # | Источник | Как | Когда срабатывает |
|---|---|---|---|
| 1 | Окружение | `GITHUB_TOKEN`, затем `GH_TOKEN` | CI, опытные пользователи |
| 2 | GitHub CLI | `gh auth token` (из keyring `gh`) | `gh` установлен и залогинен |
| 3 | Git credentials | `git credential fill` с `protocol=https host=github.com` | git работает по HTTPS: токен в macOS Keychain / Git Credential Manager / libsecret |
| 4 | Свой вход | **OAuth Device Flow** → токен в системный keychain | ничего из выше не нашлось; кнопка «Sign in with GitHub» в настройках |

- Цепочка проверяется при старте UI и по кнопке «Re-check»; найденный токен
  валидируется запросом `viewer { login }` (§4). Невалидный → следующий источник.
- Источник запоминается и показывается в настройках («via gh CLI», «via git
  credentials», «via GITHUB_TOKEN», «signed in»).
- **Хранение своего токена (п.4):** только системный keychain — macOS Keychain,
  Linux Secret Service (крейт `keyring`). На диск в `~/.protoagent` токен не пишется
  никогда; в логи и события UI — тоже.
- Токены из п.1–3 только читаются, protoagent их не сохраняет и не копирует.

### Device Flow (п.4)

1. `POST https://github.com/login/device/code` (`client_id`, `scope`) → `user_code`,
   `verification_uri`, `interval`.
2. UI показывает код и кнопку «Open github.com/login/device» (код копируется в буфер).
3. Опрос `POST https://github.com/login/oauth/access_token` с `interval`, пока
   пользователь не подтвердит / не истечёт срок.
4. Токен → keychain → валидация `viewer { login }`.

Нужно один раз зарегистрировать приложение protoagent на GitHub. `client_id`
публичный, секрет для device flow не нужен.

**Открытый вопрос — OAuth App или GitHub App** (§11):
- *OAuth App* + scope `repo`: видит все репозитории пользователя, но `repo` даёт и
  запись (read-only scope для приватных репо в OAuth нет). Для публичных — `public_repo`
  или без scope.
- *GitHub App* (тоже поддерживает device flow): точные права только на чтение
  (Pull requests, Issues, Checks, Commit statuses, Metadata — read), токен на 8 ч +
  refresh. Но приложение надо установить на репозитории/организации — трение в
  чужих организациях.

### Выход

«Sign out» удаляет **только наш** токен из keychain. Токены `gh`/git не трогаем —
после выхода цепочка может снова найти их (это показываем текстом).

---

## 4. Запросы

### Проверка подключения

```graphql
query { viewer { login name avatarUrl } rateLimit { remaining limit resetAt } }
```

### Пакетный запрос статусов

Один запрос на цикл, алиас на каждый PR/issue (≤ 50 на запрос, больше — несколько
запросов):

```graphql
query {
  pr0: repository(owner: "mikeshukshin", name: "protoagent") {
    pullRequest(number: 6) { ...Pr }
  }
  pr1: repository(owner: "o", name: "r") { pullRequest(number: 7) { ...Pr } }
  is0: repository(owner: "o", name: "r") { issue(number: 45) { ...Issue } }
  rateLimit { cost remaining resetAt }
}

fragment Pr on PullRequest {
  title number url state isDraft mergedAt closedAt
  author { login }
  headRefName baseRefName
  additions deletions changedFiles
  mergeable                       # MERGEABLE | CONFLICTING | UNKNOWN
  reviewDecision                  # APPROVED | CHANGES_REQUESTED | REVIEW_REQUIRED | null
  latestReviews(first: 10) { nodes { author { login } state } }
  reviewRequests(first: 10) { nodes { requestedReviewer { ... on User { login } ... on Team { name } } } }
  commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }  # SUCCESS | FAILURE | PENDING | ERROR
}

fragment Issue on Issue {
  title number url state closedAt
  author { login }
  assignees(first: 5) { nodes { login } }
  labels(first: 10) { nodes { name color } }
}
```

- Ответ разбирается по алиасам; ошибка одного алиаса (нет доступа, удалён) не
  ломает остальные — GraphQL отдаёт `errors[]` с путём.
- URL → (owner, repo, number) — из уже существующих регэкспов `PR_RE`/`ISSUE_RE`.

---

## 5. Кэш и обновление

**Файл:** `~/.protoagent/cache/github.json` ноды — `{ "<url>": { fetched_at, data | error } }`.
Опрос, интервалы и пауза по лимиту — в демоне (`github::Poller`); «окно не в фокусе» — поле
`focused` запроса `github`.
Производные данные: можно удалить в любой момент, восстановится при следующем опросе.
В «Stored data» сессии не входит (данные не принадлежат сессии).

| Что | Когда обновлять |
|---|---|
| PR/issue видимого проекта или выбранной сессии, открытые | раз в 60 с (на тике `refresh_state`, если прошло ≥ 60 с) |
| Смерженные / закрытые | финальное состояние — не опрашиваем; раз в сутки, если открыт инспектор |
| Остальные (не на экране) | не опрашиваем; при показе — из кэша, затем обновление |
| Окно не в фокусе | интервал ×5 |
| Ошибка / нет доступа | повтор через 10 мин |

- Ручное «⟳» на карточке — внеочередное обновление.
- Очистка: записи, на которые не ссылается ни один артефакт и не открывавшиеся
  30 дней, удаляются при записи файла.
- Лимит API: 5000 очков/ч; пакетный запрос ≈ 1 очко. `rateLimit.remaining` < 100 →
  пауза до `resetAt`, в настройках — предупреждение.

---

## 6. Модель данных

```rust
// core/src/github.rs
pub enum Meta { Pr(PrInfo), Issue(IssueInfo) }

pub struct PrInfo {
    pub title: String, pub number: u32, pub repo: String,
    pub state: PrState,            // Open | Draft | Merged | Closed
    pub review: ReviewState,       // Approved | ChangesRequested | Required | None
    pub reviews: Vec<(String, String)>,   // (login, APPROVED | CHANGES_REQUESTED | COMMENTED)
    pub requested: Vec<String>,
    pub checks: Option<Checks>,    // Success | Failure | Pending
    pub conflicts: bool,
    pub head: String, pub author: String,
    pub additions: u32, pub deletions: u32,
}
pub struct IssueInfo { pub title: String, pub open: bool, pub labels: Vec<String>, pub assignees: Vec<String> }
```

UI соединяет `Artifact.url` с кэшем: `ProjectState.meta: HashMap<String, Meta>`.
Рендер — `match` по `Meta`; новый вид (CI-ран, Linear, Sentry) = новый вариант enum
и своя карточка, без общей абстракции заранее.

---

## 7. UI

### Таблица сессий — колонка Artifacts

Чип окрашен по статусу + мини-иконки:

```
[PR #6 ✓2 ●CI]   [PR #12 ✗ ⚠]   [issue #45]
 зелёный          красный+жёлтый  серый
```

| Статус | Цвет чипа |
|---|---|
| Open | `GREEN` |
| Draft | `FG_DIM` |
| Merged | `MAGENTA` |
| Closed | `RED` |

Иконки: `✓N` аппрувы, `✗` changes requested, CI `✓/✗/●`, `⚠` конфликт.

### Инспектор — вкладка Artifacts, карточка PR

```
┌───────────────────────────────────────────────┐
│ ● Open   mikeshukshin/protoagent #6        ⟳  │
│ Sessions: show stored data size, delete logs… │
│ feat/session-data-footprint → main · @mike   │
│ ✓ approved by @alice · ✗ changes by @bob      │
│ ⏳ review requested: @carol                    │
│ CI ✓ passed · no conflicts · +64 −11 (8 files)│
│ [Open in browser]  [Copy URL]                 │
└───────────────────────────────────────────────┘
```

Нет данных (не подключено / нет доступа) — чип как сейчас + серая строка причины.

### Настройки (`Ctrl+,`, модалка `Kind::Settings`) — новый раздел «Integrations»

Сейчас там: Interface size, Ctrl+wheel, Density, Keyboard shortcuts. Добавляем
раздел перед Keyboard shortcuts:

Подключено:
```
Integrations
  GitHub   ● connected as @mikeshukshin (Mike Shukshin)
           via gh CLI · API 4 870 / 5 000 left, resets 21:40
           [Re-check]                       [Sign out]*
```
\* «Sign out» — только для источника «signed in» (свой токен); для gh/git/env
показываем подсказку, откуда берётся токен и как его отключить.

Не подключено:
```
Integrations
  GitHub   ○ not connected — PR and issue status is unavailable
           Checked: GITHUB_TOKEN ✗ · gh CLI ✗ · git credentials ✗
           [Sign in with GitHub]   or run `gh auth login`
```

Device flow (модалка поверх настроек):
```
Sign in with GitHub
  1. Open github.com/login/device   [Open]
  2. Enter code   WDJB-MJHT   [Copy]
  Waiting for confirmation…          [Cancel]
```

Ошибка/истёк токен: `● token invalid (401) — [Re-check] [Sign in]`; превышен лимит:
`● rate limited until 21:40`.

Плюс команды палитры `GitHub: sign in` / `GitHub: re-check`. Отдельного бейджа в
шапке не делаем: статус — в настройках и строкой-подсказкой на карточке артефакта.

---

## 8. Ошибки и деградация

| Ситуация | Поведение |
|---|---|
| Токена нет | чипы как сейчас, карточка: «connect GitHub in Settings» |
| 401 / токен отозван | источник помечается невалидным, цепочка идёт дальше; в настройках — причина |
| Нет доступа к репозиторию (SSO, приватный) | карточка «no access» (+ «authorize SSO» со ссылкой, если GitHub вернул SSO-ошибку) |
| PR удалён / репозиторий переименован | «not found», повтор через 10 мин |
| Сеть недоступна | данные из кэша с пометкой «updated N min ago» |
| Rate limit | пауза до `resetAt`, кэш |
| GitHub Enterprise URL | v1 не распознаётся (регэксп только `github.com`) — см. §11 |

---

## 9. Безопасность

- Токен: только в памяти процесса UI и в системном keychain (свой). Не пишется в
  `~/.protoagent`, логи, события, `ui.json`; не передаётся демону и нодам fleet.
- Запросы только на `api.github.com` (и `github.com/login/*` для device flow), TLS.
  Исключение — лог job: REST отвечает 302 на подписанный URL хранилища логов Actions,
  по нему идём **без** заголовка `Authorization`.
- **v1 только читает, кроме двух явных действий пользователя** (решение 2026-10-30):
  - **Merge** (клавиша M на экране PR) — единственная мутация GraphQL, `mergePullRequest`.
    Только после подтверждения в окне приложения (необратимо) и только когда GraphQL
    вернул `mergeable: MERGEABLE`; иначе действие недоступно. Метод — первый разрешённый
    в настройках репозитория в порядке `mergeCommitAllowed` → `squashMergeAllowed` →
    `rebaseMergeAllowed` (MERGE → SQUASH → REBASE, порядок кнопки GitHub); окно
    подтверждения называет метод. Права: classic-токен — `repo` (`public_repo` для
    публичных); fine-grained / GitHub App — Contents: write (и Pull requests: write).
  - **Send log** (клавиша L) — хвост лога упавшего job, REST
    `GET /repos/{o}/{r}/actions/jobs/{id}/logs`, уходит вводом в сессию агента. В GitHub
    ничего не пишет; права: classic — `repo` для приватных, fine-grained — Actions: read.
  - Review (R) и Open (Enter) только открывают PR в браузере — токен не нужен.
  - Нет прав (403 / `FORBIDDEN`) — действие показывает причину, остальной GitHub работает.
    Токен `gh auth token` обычно уже со scope `repo`.
- Минимальные права для чтения: см. открытый вопрос OAuth App vs GitHub App (§3);
  GitHub App для Merge нужен Contents: write.
- Токены `gh`/git не сохраняются и не копируются — только читаются при старте.

---

## 10. Фазы

| Фаза | Что | Оценка |
|---|---|---|
| 1 | `core/github.rs`: цепочка токенов (env → `gh` → `git credential`), `viewer`, парсинг URL; раздел Integrations в настройках (статус, пользователь, источник, Re-check) | 1–1.5 дня |
| 2 | Пакетный GraphQL, кэш `cache/github.json`, политика обновления, `ProjectState.meta` | 1.5–2 дня |
| 3 | UI: цвет и иконки чипов в таблице, карточка PR/issue в инспекторе, деградация | 1.5–2 дня |
| 4 | Device flow + keychain, Sign in / Sign out, регистрация приложения на GitHub | 1–1.5 дня |
| 5 | CLI: `protoagent ls` / `protoagent artifacts` со статусами PR | 0.5 дня |

Итого ≈ 6–7.5 дней. Фазы 1–3 дают ценность без регистрации своего приложения
(достаточно `gh` или git credentials).

### Тесты

- Unit: парсинг URL → (owner, repo, number); сборка запроса с алиасами и разбиение
  по 50; разбор ответа с частичными ошибками (фикстура JSON); политика TTL.
- Цепочка токенов: подмена источников через env/фейковые бинари в `PATH`.
- Ручная приёмка: PR в состояниях open/draft/approved/changes requested/CI failed/
  conflicting/merged/closed — на тестовом репозитории.

---

## 11. Открытые вопросы

1. **OAuth App или GitHub App** для собственного входа (права vs трение установки).
2. **GitHub Enterprise** (свой host в настройках и в регэкспах) и **GitLab** — нужны ли.
3. **Уведомления** «PR смержен / CI упал / просят изменений» — тогда опрос переезжает
   в демон (работает без окна) и связывается с моделью внимания.
4. Другие виды артефактов: CI-раны (Actions), Linear, Sentry.
5. Прочие действия из карточки (approve, re-run CI, комментарии) — v2. Merge и Send log
   решены (§9).
