# Встроенный PR Viewer

Спецификация встроенного просмотра и работы с Pull Request внутри `protoagent` (поверх `docs/components/github.md`, `docs/ui/SYSTEM.md` и общего diff-слоя `diff_model.rs` / `components/diff.rs`).

## 1. Модель окон и навигация

- PR открывается **внутри текущего окна (`Win::Main`)** как обычная рабочая вкладка `Workspace` (`pane_grid`), наравне с сессиями и `Files`.
- Идентификатор: `SessionKey::pr(&node, &owner, &repo, number)` с префиксом `:pr:<owner>/<repo>#<number>` (парсится в `PrKey { node, owner, repo, number }`). В отличие от синглтона `:files`, одновременно можно держать открытыми сколько угодно PR.
- Перемещение: вкладка PR поддерживает все операции `pane_grid` и `app::windows` — сплит рядом с терминалом агента, перенос между группами и вынос в отдельное ОС-окно (`Move to new window`). Повторный клик по уже открытому PR фокусирует его вкладку/окно.
- Точки входа: клик по любой строке PR в `Today`, инспекторе, `Screen::Prs` или `Screen::Run` открывает PR Viewer. Внешний переход на `github.com` остаётся по кнопке `↗` в шапке PR.
- Охват этапа 1: PR из существующих точек входа (сессии, `Today`, инспектор, `Screen::Prs`). Отдельный экран списка всех PR репозитория (`GithubListPrs`) вынесен в следующий этап.

## 2. Поверхности и вкладки (B4)

Окно PR состоит из компактной шапки (статус-октиконка, заголовок, `#N`, `head → base`, автор, `+N −M`, ссылка на привязанную сессию, кнопка `↗ GitHub`, `Merge` / `Refresh`) и четырёх вкладок:

1. **`Overview`** — описание PR (`components::markdown::MdDoc`), сводка готовности (CI, ревьюеры, mergeable), хронологическая лента комментариев и ревью-тредов с мини-контекстом кода.
2. **`Files`** — сплит `Дерево файлов (перетаскиваемое)` | `Виртуализированный Diff` (`Unified | Split`, `syntect`+`two-face` с предрасчётом спанов вне `view()`, multi-span word-diff на `imara-diff`, авто-сворачивание lockfiles/generated/больших файлов, `Expand ↑/↓`, `Open in Files`).
3. **`Checks`** — список `checkRuns` (сгруппированных по workflow) + встроенный просмотрщик лога выбранного job + кнопка **`Send log to agent`** (отправляет хвост лога в связанную сессию).
4. **`Commits`** — список коммитов PR (SHA, сообщение, автор, статус CI).

Все `GH_*` токены остаются в `components/pr` (`GH_OWNERS`); дифф использует общий `components/diff.rs` и токены `DIFF_*` / `POS` / `NEG`. Непрерывных анимаций нет (`SYSTEM.md` §9).

## 3. Данные, протокол и гибридный движок диффов

В GitHub GraphQL объект `PullRequestChangedFile` не отдаёт `patch`. Поэтому демон ноды использует гибридную стратегию:

1. **Local Git Fast-Path (`daemon/src/git_diff.rs`):** если `base_oid` и `head_oid` присутствуют в локальном git-репозитории (`git cat-file -e`), демон читает `git diff --no-color -U3 <base>..<head> -- <path>` и контекст (`git show <oid>:<path>`) через `sys::spawn_own` без сетевых запросов и без расхода rate-limit. Worktree никогда не мутируется (`git fetch` / `checkout` молча не вызываются).
2. **GitHub REST Fallback (`core/src/github/pr_full.rs`):** если коммитов локально нет (чужой форк или не фетчено), демон забирает патчи из `GET /repos/{o}/{r}/pulls/{n}/files`.

### Протокол v2 (`cap::PR_VIEWER = "pr_viewer"`, `cap::PR_ACTIONS = "pr_actions"`)

Каждый ответ укладывается в лимит кадра `MAX_FRAME = 4 MiB`:

- `Request::GithubPrOverview { url }` → `PrOverview` (метаданные, body, timeline, reviews, reviewThreads, checks, commits, список файлов без патчей).
- `Request::GithubPrFileDiff { url, path, base_oid, head_oid, workdir }` → `PrFileDiff` (unified diff одного файла + `source: local_git | github_rest` + флаг `truncated`).
- `Request::GithubJobLog { url, job_id, lines }` → `CiLog` (хвост лога конкретного Actions job).
- `Request::GithubPrAction { url, pr_action }` → явные пользовательские мутации `core::github::PrAction` (`AddComment`, `SubmitReview`, `AddInlineComment`, `ReplyThread`, `ResolveThread`, `MarkFileViewed`, `SetDraft`, `UpdateBranch`, `RerunFailedChecks`) с немедленной инвалидацией кэша `Poller`.

На старых удалённых демонах без `cap::PR_VIEWER` (или при `is_unknown_request`) UI показывает базовый статус и кнопку `Open on GitHub`.

## 4. Общий Diff-слой (`diff_model.rs` + `components/diff.rs`)

PR Viewer переиспользует и развивает общий слой диффов из PR #681:

- `diff_model.rs`: `imara-diff 0.2` (`Algorithm::Histogram`, Apache-2.0) для линейного diff без лимита `MAX_LCS_LINES` и точного multi-span word-diff, плюс детектор шума (`is_generated_or_lockfile`).
- `components/diff.rs`: `PrecomputedDiff` (подсветка `syntect` один раз вне `view()`) + viewport-виртуализация видимых строк (`DisplayRow` + `space` сверху/снизу), чтобы крупные PR держали стабильный FPS в `iced` 0.14.

## 5. Реализованные и следующие фазы

- **Фаза 1 (готово):** Read-only PR Viewer как перемещаемая вкладка/окно, гибридный diff (local git → REST), `PrecomputedDiff` + виртуализация, `imara-diff 0.2`, `Checks` + просмотр лога, `Merge`.
- **Фаза 2 (готово):** интерактивное ревью (комментарии, `Approve`/`Request changes`/`Comment`, inline-комментарии, `Reply`, `Resolve`/`Unresolve`, `Mark viewed`, `Draft`/`Ready`, `Update branch`, `Re-run failed jobs`) и Agent Bridge (`Send thread / all unresolved threads / file to agent`).
- **Фаза 3 (следующий этап):** отдельный экран списка всех PR репозитория (`GithubListPrs`), scope `Changes since my last review`, ETag/304 кэш.
