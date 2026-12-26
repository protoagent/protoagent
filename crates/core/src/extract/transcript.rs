//! Shell/`gh`/MCP proof parsing, [`ArtifactSink`], and the [`TranscriptParser`] trait.

use super::pty::strip_ansi_if_present;
use super::{expand_answer_path, gh_target, link_ok, Artifact};
use std::collections::HashMap;

/// Commands of a shell line: heredoc bodies dropped, split at unquoted `; & | ( ) newline`, so
/// a `gh pr create` inside `--body "…"`, a heredoc or a `grep` pattern is not a command.
pub(crate) fn shell_commands(cmd: &str) -> Vec<String> {
    static HEREDOC: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let hd = HEREDOC.get_or_init(|| {
        regex::Regex::new(r#"<<-?\s*['"]?([A-Za-z_][A-Za-z0-9_]*)"#).expect("static regex")
    });
    let mut text = String::new();
    let mut until: Option<String> = None;
    for line in cmd.lines() {
        if let Some(end) = &until {
            if line.trim() == end {
                until = None;
            }
            continue;
        }
        text.push_str(line);
        text.push('\n');
        until = hd.captures(line).map(|c| c[1].to_string());
    }
    let mut out = vec![String::new()];
    let mut quote = None;
    let mut escaped = false;
    for ch in text.chars() {
        match quote {
            _ if escaped => escaped = false,
            Some('"') if ch == '\\' => escaped = true,
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '\\' => escaped = true,
            None if ch == '\'' || ch == '"' => quote = Some(ch),
            None if matches!(ch, ';' | '&' | '|' | '(' | ')' | '\n') => {
                out.push(String::new());
                continue;
            }
            None => {}
        }
        if let Some(last) = out.last_mut() {
            last.push(ch);
        }
    }
    out.retain(|c| !c.trim().is_empty());
    out
}

/// One `gh` action in a shell command.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct GhAct {
    pub(super) create: bool,
    pub(super) merge: bool,
    pub(super) kind: &'static str,
    /// `owner/repo` from `--repo` or the argument
    pub(super) repo: Option<String>,
    pub(super) number: Option<u64>,
    pub(super) url: Option<String>,
}

/// PR or issue proof recognized directly from command output banners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutputPrProof {
    pub(crate) kind: &'static str,
    pub(crate) url: String,
    /// True when the proof comes from `gh pr create` (or "already exists") rather than `remote:`.
    pub(crate) created_by_gh: bool,
}

fn is_spinner_only(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| ('\u{2800}'..='\u{28ff}').contains(&c))
}

fn is_valid_gh_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return false;
    }
    let valid_part = |p: &str| {
        !p.starts_with(['.', '-'])
            && !p.ends_with(['.', '-'])
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    valid_part(owner) && valid_part(name)
}

/// Extracts PR/issue proofs emitted directly by `git push` or `gh pr create` banners,
/// regardless of which coding-agent client ran the command or whether the command line was
/// truncated or wrapped in a helper script.
pub(crate) fn extract_output_pr_proofs(output: &str) -> Vec<OutputPrProof> {
    let clean = strip_ansi_if_present(output);
    let mut out: Vec<OutputPrProof> = Vec::new();
    let mut expect_created_repo: Option<(String, usize)> = None;
    let mut expect_existing: Option<usize> = None;

    for line in clean.lines() {
        for raw_seg in line.split('\r') {
            let seg = raw_seg.trim();
            if seg.is_empty() || is_spinner_only(seg) {
                continue;
            }
            if let Some(rest) = seg.strip_prefix("remote:") {
                if let Some((kind, url)) = rest.split_whitespace().next().and_then(gh_target) {
                    out.push(OutputPrProof {
                        kind,
                        url,
                        created_by_gh: false,
                    });
                }
            }
            if let Some(rest) = seg.strip_prefix("Creating pull request for ") {
                if let Some((_, repo_tail)) = rest.rsplit_once(" in ") {
                    if let Some(repo) = repo_tail.split_whitespace().next() {
                        if is_valid_gh_repo(repo) {
                            expect_created_repo = Some((repo.to_string(), 6));
                            continue;
                        }
                    }
                }
            }
            if seg.starts_with("a pull request for branch \"") && seg.ends_with("already exists:") {
                expect_existing = Some(3);
                continue;
            }
            if let Some((repo, left)) = expect_created_repo.as_mut() {
                let candidate = seg.split_whitespace().last().and_then(gh_target);
                let expected_prefix = format!("https://github.com/{repo}/pull/");
                if let Some((kind, url)) = candidate {
                    if kind == "pr" {
                        if url.starts_with(&expected_prefix) {
                            out.push(OutputPrProof {
                                kind,
                                url,
                                created_by_gh: true,
                            });
                        }
                        expect_created_repo = None;
                        continue;
                    }
                }
                if seg.starts_with(['+', '-', '>']) || *left <= 1 {
                    expect_created_repo = None;
                } else {
                    *left -= 1;
                }
            }
            if let Some(left) = expect_existing.as_mut() {
                if let Some((kind, url)) = seg.split_whitespace().last().and_then(gh_target) {
                    if kind == "pr" {
                        out.push(OutputPrProof {
                            kind,
                            url,
                            created_by_gh: true,
                        });
                        expect_existing = None;
                        continue;
                    }
                }
                if *left <= 1 {
                    expect_existing = None;
                } else {
                    *left -= 1;
                }
            }
        }
    }
    out
}

/// Extracts a `(number, url, action)` PR activity step from a completed shell command and its
/// output, shared across all client activity parsers.
///
/// Recognizes `"created"` (`gh ... pr create`) and `"merged"` (`gh ... pr merge`). When `cmd`
/// lacks an explicit `gh` subcommand (for example when truncated or wrapped in a script), falls
/// back to `gh pr create` banners in `output` (`created_by_gh == true`), never emitting a false
/// `"created"` step from plain `git push` `remote:` lines.
pub(crate) fn pr_step_from_shell(cmd: &str, output: &str) -> Option<(u64, String, String)> {
    let clean = strip_ansi_if_present(output);
    let first_pr_url = || {
        clean.lines().flat_map(|l| l.split('\r')).find_map(|seg| {
            seg.split_whitespace().find_map(|w| {
                let w = w.trim_end_matches(['.', ',', ';', ')', '"', '\'']);
                let (kind, base) = gh_target(w)?;
                (kind == "pr").then_some(base)
            })
        })
    };
    let to_step = |url: String, action: &str| {
        let number: u64 = url.rsplit('/').next()?.parse().ok()?;
        Some((number, url, action.to_string()))
    };
    for c in shell_commands(cmd) {
        let words: Vec<&str> = c
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '\'']))
            .collect();
        let Some(act) = gh_act(&words) else { continue };
        if act.kind != "pr" {
            continue;
        }
        if act.create {
            if let Some(url) = first_pr_url() {
                return to_step(url, "created");
            }
        } else if act.merge {
            let url = first_pr_url().or(act.url).or_else(|| {
                Some(format!(
                    "https://github.com/{}/pull/{}",
                    act.repo?, act.number?
                ))
            });
            if let Some(url) = url {
                return to_step(url, "merged");
            }
        }
    }
    extract_output_pr_proofs(&clean)
        .into_iter()
        .find(|p| p.kind == "pr" && p.created_by_gh)
        .and_then(|p| to_step(p.url, "created"))
}

/// Words before the program: `FOO=1`, `then`, `do`, `!`, `time`.
fn is_prefix_word(w: &str) -> bool {
    matches!(w, "then" | "do" | "else" | "!" | "time" | "{" | "if")
        || w.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// Returns true when every command in `cmd` is a pure read/inspection command (so PR banners
/// quoted in logs, diffs, or search output are never mistaken for live `git push`/`gh pr create`
/// evidence).
fn is_read_only_shell(cmd: &str) -> bool {
    const READ_CMDS: &[&str] = &[
        "cat", "head", "tail", "sed", "awk", "grep", "rg", "ag", "ack", "less", "more", "bat",
        "nl", "wc", "sort", "uniq", "cut", "tr", "ls", "find", "fd", "echo", "printf",
    ];
    const READ_GIT: &[&str] = &[
        "log",
        "show",
        "diff",
        "grep",
        "status",
        "branch",
        "rev-parse",
    ];
    let cmds = shell_commands(cmd);
    if cmds.is_empty() {
        return false;
    }
    cmds.iter().all(|c| {
        let words: Vec<&str> = c
            .split_whitespace()
            .map(|w| w.trim_matches(['"', '\'']))
            .collect();
        let Some(at) = words.iter().position(|w| !is_prefix_word(w)) else {
            return false;
        };
        let words = &words[at..];
        let prog = *words.first().unwrap_or(&"");
        if READ_CMDS.contains(&prog) {
            return true;
        }
        if prog != "git" {
            return false;
        }
        let mut i = 1;
        while let Some(&w) = words.get(i) {
            if matches!(w, "-C" | "-c" | "--git-dir" | "--work-tree") {
                i += 2;
                continue;
            }
            if w == "--no-pager"
                || w.starts_with("--git-dir=")
                || w.starts_with("--work-tree=")
                || w.starts_with('-')
            {
                i += 1;
                continue;
            }
            return READ_GIT.contains(&w);
        }
        false
    })
}

/// Consumes repeated `-R <val>`, `-R<val>`, `--repo <val>`, and `--repo=<val>` flags.
fn consume_repo_flags(words: &[&str], i: &mut usize, repo: &mut Option<String>) {
    while let Some(&w) = words.get(*i) {
        if w == "-R" || w == "--repo" {
            if let Some(&val) = words.get(*i + 1) {
                if !val.is_empty() {
                    *repo = Some(val.to_string());
                }
                *i += 2;
                continue;
            }
            break;
        }
        if let Some(val) = w
            .strip_prefix("--repo=")
            .or_else(|| w.strip_prefix("-R").filter(|v| !v.is_empty()))
        {
            if !val.is_empty() {
                *repo = Some(val.to_string());
            }
            *i += 1;
            continue;
        }
        break;
    }
}

/// `gh pr|issue <verb> …` and `gh api repos/o/r/pulls/7…`; anything else (`gh pr list`, a
/// bare `gh pr view` of the current branch) names no single PR.
pub(super) fn gh_act(words: &[&str]) -> Option<GhAct> {
    static API: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let api = API.get_or_init(|| {
        regex::Regex::new(
            r"^/?repos/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/(pulls|issues)/([1-9]\d*)(?:[/?].*)?$",
        )
        .expect("static regex")
    });
    const VERBS: [&str; 11] = [
        "view", "checks", "diff", "comment", "review", "edit", "ready", "close", "reopen", "merge",
        "checkout",
    ];
    let at = words.iter().position(|w| !is_prefix_word(w))?;
    let words = &words[at..];
    if words.first() != Some(&"gh") {
        return None;
    }
    let mut i = 1;
    let mut repo: Option<String> = None;
    consume_repo_flags(words, &mut i, &mut repo);
    let kind = match *words.get(i)? {
        "api" => {
            let rest = words.get(i + 1..)?;
            let c = rest.iter().find_map(|w| api.captures(w))?;
            return Some(GhAct {
                create: false,
                merge: false,
                kind: if &c[2] == "pulls" { "pr" } else { "issue" },
                repo: Some(c[1].to_string()),
                number: c[3].parse().ok(),
                url: None,
            });
        }
        "pr" => "pr",
        "issue" => "issue",
        _ => return None,
    };
    i += 1;
    consume_repo_flags(words, &mut i, &mut repo);
    let verb = *words.get(i)?;
    let create = verb == "create";
    let merge = verb == "merge";
    if !create && !VERBS.contains(&verb) {
        return None;
    }
    let rest = &words[i + 1..];
    let mut act = GhAct {
        create,
        merge,
        kind,
        repo,
        number: None,
        url: None,
    };
    let mut flag = "";
    for w in rest {
        if w.starts_with('-') {
            flag = w;
            if let Some(r) = w
                .strip_prefix("--repo=")
                .or_else(|| w.strip_prefix("-R").filter(|v| !v.is_empty()))
            {
                if !r.is_empty() {
                    act.repo = Some(r.to_string());
                }
                flag = "";
            }
            continue;
        }
        if flag == "--repo" || flag == "-R" {
            act.repo = Some((*w).to_string());
        } else if flag.is_empty() && act.number.is_none() && act.url.is_none() {
            if let Some((k, u)) = gh_target(w) {
                act.url = (k == kind).then_some(u);
            } else if w.bytes().all(|b| b.is_ascii_digit()) {
                act.number = w.parse().ok().filter(|n| *n > 0);
            }
        }
        flag = "";
    }
    (create || merge || act.number.is_some() || act.url.is_some()).then_some(act)
}

/// GitHub item kind recognized by transcript extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GhKind {
    Pr,
    Issue,
}

impl GhKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Pr => "pr",
            Self::Issue => "issue",
        }
    }

    pub(crate) const fn url_segment(self) -> &'static str {
        match self {
            Self::Pr => "pull",
            Self::Issue => "issues",
        }
    }

    fn from_kind_str(s: &str) -> Option<Self> {
        match s {
            "pr" => Some(Self::Pr),
            "issue" => Some(Self::Issue),
            _ => None,
        }
    }
}

/// Bitmask-like scope describing which GitHub item kinds were listed/searched in a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct GhListScope {
    pub(crate) prs: bool,
    pub(crate) issues: bool,
}

impl GhListScope {
    pub(crate) const PR: Self = Self {
        prs: true,
        issues: false,
    };
    pub(crate) const ISSUE: Self = Self {
        prs: false,
        issues: true,
    };
    pub(crate) const BOTH: Self = Self {
        prs: true,
        issues: true,
    };

    pub(crate) fn union(&mut self, other: Self) {
        self.prs |= other.prs;
        self.issues |= other.issues;
    }

    pub(crate) const fn allows(self, kind: GhKind) -> bool {
        match kind {
            GhKind::Pr => self.prs,
            GhKind::Issue => self.issues,
        }
    }

    pub(crate) const fn single_kind(self) -> Option<GhKind> {
        match (self.prs, self.issues) {
            (true, false) => Some(GhKind::Pr),
            (false, true) => Some(GhKind::Issue),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct GhListAct {
    pub(super) scope: GhListScope,
    pub(super) repo: Option<String>,
}

/// Scans `words` for any `-R <val>`, `-R<val>`, `--repo <val>`, or `--repo=<val>` override.
fn scan_repo_flag(words: &[&str], repo: &mut Option<String>) {
    let mut i = 0;
    while let Some(&w) = words.get(i) {
        if w == "-R" || w == "--repo" {
            if let Some(&val) = words.get(i + 1) {
                if !val.is_empty() && !val.starts_with('-') {
                    *repo = Some(val.to_string());
                }
                i += 2;
                continue;
            }
            break;
        }
        if let Some(val) = w
            .strip_prefix("--repo=")
            .or_else(|| w.strip_prefix("-R").filter(|v| !v.is_empty()))
        {
            if !val.is_empty() && !val.starts_with('-') {
                *repo = Some(val.to_string());
            }
        }
        i += 1;
    }
}

/// Parses read-only `gh api` list/search endpoints (`search/issues`, `repos/o/r/pulls`,
/// `repos/o/r/issues`). Rejects explicit write methods and body fields without explicit GET.
fn gh_api_list_act(words: &[&str]) -> Option<GhListAct> {
    static SEARCH_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static REPO_LIST_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let search_re = SEARCH_RE
        .get_or_init(|| regex::Regex::new(r"^/?search/issues(?:\?.*)?$").expect("static regex"));
    let repo_list_re = REPO_LIST_RE.get_or_init(|| {
        regex::Regex::new(r"^/?repos/([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)/(pulls|issues)(?:\?.*)?$")
            .expect("static regex")
    });

    let mut explicit_get = false;
    let mut has_body_field = false;
    let mut endpoint: Option<&str> = None;
    let mut i = 0;
    while let Some(&w) = words.get(i) {
        if w == "-X" || w == "--method" {
            let method = words.get(i + 1)?.to_ascii_uppercase();
            match method.as_str() {
                "GET" => explicit_get = true,
                "POST" | "PUT" | "PATCH" | "DELETE" => return None,
                _ => return None,
            }
            i += 2;
            continue;
        }
        if let Some(method) = w
            .strip_prefix("--method=")
            .or_else(|| w.strip_prefix("-X").filter(|v| !v.is_empty()))
        {
            match method.to_ascii_uppercase().as_str() {
                "GET" => explicit_get = true,
                _ => return None,
            }
            i += 1;
            continue;
        }
        if matches!(w, "-f" | "-F" | "--field" | "--raw-field" | "--input") {
            has_body_field = true;
            i += 2;
            continue;
        }
        if w.starts_with("--field=")
            || w.starts_with("--raw-field=")
            || w.starts_with("--input=")
            || (w.len() > 2 && (w.starts_with("-f") || w.starts_with("-F")))
        {
            has_body_field = true;
            i += 1;
            continue;
        }
        if matches!(
            w,
            "-H" | "--header"
                | "-q"
                | "--jq"
                | "-t"
                | "--template"
                | "--cache"
                | "--hostname"
                | "--preview"
                | "-p"
        ) {
            i += 2;
            continue;
        }
        if w.starts_with('-') {
            i += 1;
            continue;
        }
        if endpoint.is_none() {
            endpoint = Some(w);
        }
        i += 1;
    }
    if has_body_field && !explicit_get {
        return None;
    }
    let ep = endpoint?;
    if search_re.is_match(ep) {
        return Some(GhListAct {
            scope: GhListScope::BOTH,
            repo: None,
        });
    }
    let caps = repo_list_re.captures(ep)?;
    let repo = caps[1].to_string();
    if !is_valid_gh_repo(&repo) {
        return None;
    }
    let scope = if &caps[2] == "pulls" {
        GhListScope::PR
    } else {
        GhListScope::ISSUE
    };
    Some(GhListAct {
        scope,
        repo: Some(repo),
    })
}

/// Recognizes GitHub list/search CLI commands whose results the agent may summarize in the
/// turn's final answer (`gh search prs|issues`, `gh pr|issue list|ls|status`, and read-only
/// `gh api` list/search endpoints).
pub(super) fn gh_list_act(words: &[&str]) -> Option<GhListAct> {
    let at = words.iter().position(|w| !is_prefix_word(w))?;
    let words = &words[at..];
    if words.first() != Some(&"gh") {
        return None;
    }
    if words[1..].iter().any(|w| matches!(*w, "-h" | "--help")) {
        return None;
    }
    let mut i = 1;
    let mut repo: Option<String> = None;
    consume_repo_flags(words, &mut i, &mut repo);
    let sub = *words.get(i)?;
    i += 1;
    if sub == "api" {
        return gh_api_list_act(&words[i..]);
    }
    consume_repo_flags(words, &mut i, &mut repo);
    let verb = *words.get(i)?;
    let scope = match (sub, verb) {
        ("search", "prs") | ("pr", "list" | "ls" | "status") => GhListScope::PR,
        ("search", "issues") | ("issue", "list" | "ls" | "status") => GhListScope::ISSUE,
        _ => return None,
    };
    scan_repo_flag(&words[i + 1..], &mut repo);
    Some(GhListAct { scope, repo })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum McpGithubKind {
    Create(GhKind),
    Item {
        kind: GhKind,
        owner: String,
        repo: String,
        number: u64,
    },
    List {
        scope: GhListScope,
        repo: Option<String>,
    },
}

/// Semantic representation of a GitHub MCP tool call shared across all agent backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpGithubCall {
    pub(super) kind: McpGithubKind,
}

impl McpGithubCall {
    /// Classifies a standard MCP tool call whose `args` is a JSON object (Claude, Codex).
    pub fn parse(name: &str, args: &serde_json::Value) -> Option<Self> {
        let str_field = |k: &str| {
            args[k]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let num_field = |keys: &[&str]| {
            keys.iter().find_map(|k| {
                args[*k]
                    .as_u64()
                    .or_else(|| args[*k].as_str().and_then(|s| s.trim().parse::<u64>().ok()))
                    .filter(|&n| n > 0)
            })
        };
        Self::classify(name, str_field, num_field)
    }

    /// Classifies an `agy` MCP tool call whose `args` values are double-encoded JSON strings.
    pub fn parse_agy(name: &str, args: &serde_json::Value) -> Option<Self> {
        let str_field = |k: &str| {
            let decoded = crate::activity::agy::unquote_arg(&args[k]);
            let trimmed = decoded.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let num_field = |keys: &[&str]| {
            keys.iter().find_map(|k| {
                args[*k]
                    .as_u64()
                    .or_else(|| {
                        let decoded = crate::activity::agy::unquote_arg(&args[k]);
                        decoded.trim().parse::<u64>().ok()
                    })
                    .filter(|&n| n > 0)
            })
        };
        Self::classify(name, str_field, num_field)
    }

    fn classify(
        name: &str,
        str_field: impl Fn(&str) -> Option<String>,
        num_field: impl Fn(&[&str]) -> Option<u64>,
    ) -> Option<Self> {
        let after_dunder = name.rsplit_once("__").map_or(name, |(_, tail)| tail);
        let action = after_dunder
            .rsplit(['.', ':', '/'])
            .next()
            .unwrap_or(after_dunder)
            .to_ascii_lowercase();
        let has_pr = action.contains("pull_request");
        let has_issue = action.contains("issue");
        if !has_pr && !has_issue {
            return None;
        }
        let owner = str_field("owner");
        let repo = str_field("repo");
        let repo_slug = match (&owner, &repo) {
            (Some(o), Some(r)) => Some(format!("{o}/{r}")),
            _ => None,
        };
        // Guard issue tools against non-GitHub trackers (Linear, Jira, etc.).
        let is_github_issue_tool =
            name.to_ascii_lowercase().contains("github") || (owner.is_some() && repo.is_some());

        if action.ends_with("create_pull_request") {
            return Some(Self {
                kind: McpGithubKind::Create(GhKind::Pr),
            });
        }
        if has_issue && is_github_issue_tool && action.ends_with("create_issue") {
            return Some(Self {
                kind: McpGithubKind::Create(GhKind::Issue),
            });
        }
        if has_pr {
            let number = num_field(&["pull_number", "pullNumber", "number"]);
            if let (Some(owner), Some(repo), Some(number)) = (owner.clone(), repo.clone(), number) {
                return Some(Self {
                    kind: McpGithubKind::Item {
                        kind: GhKind::Pr,
                        owner,
                        repo,
                        number,
                    },
                });
            }
            if action.contains("list_") || action.contains("search_") {
                return Some(Self {
                    kind: McpGithubKind::List {
                        scope: GhListScope::PR,
                        repo: repo_slug,
                    },
                });
            }
            return None;
        }
        if !is_github_issue_tool {
            return None;
        }
        if action.contains("search_issues") {
            return Some(Self {
                kind: McpGithubKind::List {
                    scope: GhListScope::BOTH,
                    repo: repo_slug,
                },
            });
        }
        let number = num_field(&["issue_number", "issueNumber", "number"]);
        if let (Some(owner), Some(repo), Some(number)) = (owner, repo, number) {
            return Some(Self {
                kind: McpGithubKind::Item {
                    kind: GhKind::Issue,
                    owner,
                    repo,
                    number,
                },
            });
        }
        if action.contains("list_") || action.contains("search_") {
            return Some(Self {
                kind: McpGithubKind::List {
                    scope: GhListScope::ISSUE,
                    repo: repo_slug,
                },
            });
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GhCandidate {
    kind: GhKind,
    repo: String,
    number: u64,
    url: String,
}

#[derive(Debug, Clone, Default)]
struct TurnGhListing {
    scope: GhListScope,
    candidates: Vec<GhCandidate>,
}

impl TurnGhListing {
    fn push(&mut self, kind: GhKind, repo: &str, number: u64) {
        if self.candidates.len() >= MAX_TURN_CANDIDATES || !is_valid_gh_repo(repo) || number == 0 {
            return;
        }
        let url = format!("https://github.com/{repo}/{}/{number}", kind.url_segment());
        if self.candidates.iter().any(|c| c.url == url) {
            return;
        }
        self.candidates.push(GhCandidate {
            kind,
            repo: repo.to_string(),
            number,
            url,
        });
    }

    fn harvest(&mut self, scope: GhListScope, repo: Option<&str>, output: &str) {
        static URL_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let url_re = URL_RE.get_or_init(|| {
            regex::Regex::new(
                r"https://github\.com/([A-Za-z0-9_-][A-Za-z0-9_.-]*/[A-Za-z0-9_.-]*[A-Za-z0-9_-])/(pull|issues)/([1-9]\d*)",
            )
            .expect("static regex")
        });
        self.scope.union(scope);
        let clean = strip_ansi_if_present(output);
        let bytes = clean.as_bytes();
        // 1. Explicit GitHub PR/issue URLs anywhere in output (plain text or compact JSON).
        for caps in url_re.captures_iter(&clean) {
            let Some(m) = caps.get(0) else { continue };
            if bytes.get(m.end()).is_some_and(u8::is_ascii_alphanumeric) {
                continue;
            }
            let kind = if &caps[2] == "pull" {
                GhKind::Pr
            } else {
                GhKind::Issue
            };
            if !scope.allows(kind) {
                continue;
            }
            if let Ok(number) = caps[3].parse::<u64>() {
                self.push(kind, &caps[1], number);
            }
        }
        let Some(kind) = scope.single_kind() else {
            return;
        };
        let default_repo = repo.filter(|r| is_valid_gh_repo(r));
        for line in clean.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // 2. Tabular `gh search prs|issues` line: `<owner>/<repo>\t[#]<num>\t...`.
            if let Some((col0, rest)) = trimmed.split_once('\t') {
                let r = col0.trim();
                let col1 = rest.split('\t').next().unwrap_or("").trim();
                let num_tok = col1.strip_prefix('#').unwrap_or(col1);
                if is_valid_gh_repo(r)
                    && !num_tok.is_empty()
                    && num_tok.bytes().all(|b| b.is_ascii_digit())
                {
                    if let Ok(number) = num_tok.parse::<u64>() {
                        self.push(kind, r, number);
                        continue;
                    }
                }
                // 3a. Tabular `gh pr|issue list` line: `[#]<num>\t...`.
                if let Some(r) = default_repo {
                    let col0_trimmed = col0.trim();
                    let num_tok = col0_trimmed.strip_prefix('#').unwrap_or(col0_trimmed);
                    if !num_tok.is_empty() && num_tok.bytes().all(|b| b.is_ascii_digit()) {
                        if let Ok(number) = num_tok.parse::<u64>() {
                            self.push(kind, r, number);
                            continue;
                        }
                    }
                }
            }
            // 3b. `gh pr|issue status` line: `#<num> ...`.
            if let Some(r) = default_repo {
                if let Some(after_hash) = trimmed.strip_prefix('#') {
                    let digits_len = after_hash
                        .bytes()
                        .take_while(|b| b.is_ascii_digit())
                        .count();
                    let next_ok = after_hash.as_bytes().get(digits_len).is_none_or(|b| {
                        b.is_ascii_whitespace() || matches!(*b, b':' | b'.' | b',' | b')')
                    });
                    if digits_len > 0 && next_ok {
                        if let Ok(number) = after_hash[..digits_len].parse::<u64>() {
                            self.push(kind, r, number);
                        }
                    }
                }
            }
        }
    }
}

/// A `gh` answer that names no PR even if the exit code got lost in a pipe.
fn gh_failed(text: &str) -> bool {
    [
        "Could not resolve to a",
        "no pull requests found",
        "HTTP 404",
    ]
    .iter()
    .any(|m| text.contains(m))
}

/// Maximum number of new PR/issue URLs collected from a single turn's final answer.
pub(super) const MAX_ANSWER_GH_ITEMS: usize = 50;
/// Maximum number of GitHub PR/issue candidates kept from list/search outputs within one turn.
const MAX_TURN_CANDIDATES: usize = 200;

/// Client-agnostic artifact accumulator and proof engine fed by a [`TranscriptParser`].
///
/// Owns deduplication, per-directory `git remote` caching, final-answer link/file extraction,
/// shown-image tracking, shell `gh` / MCP proof extraction, turn-scoped list/search candidate
/// correlation, and command-output banner recognition so new agent clients only translate their
/// transcript format into semantic calls.
#[derive(Clone)]
pub struct ArtifactSink {
    pub(super) out: Vec<Artifact>,
    /// `owner/repo` by directory: `git remote` once per checkout
    pub(super) repos: HashMap<String, Option<String>>,
    /// fallback cwd when a transcript format omits per-command cwd (e.g. `agy`)
    pub(super) default_cwd: String,
    /// the repo of the last action, for a `gh pr view 7` in a worktree that is gone
    pub(super) last_repo: Option<String>,
    /// the agent's last text so far, ts: the answer if no tool call follows
    last_text: Option<(String, String)>,
    /// images of the turn's last run of image reads: shown to the user with the answer
    shown: Vec<String>,
    /// whether the last tool call was an image read
    shown_last: bool,
    /// whether final turn answers and shown images are recorded (false for subagents)
    collect_answers: bool,
    /// GitHub list/search scope and output candidates gathered during the current turn
    turn_listing: TurnGhListing,
}

impl Default for ArtifactSink {
    fn default() -> Self {
        Self::new(true)
    }
}

impl ArtifactSink {
    /// Creates a new sink; pass `collect_answers = false` for subagent transcripts.
    pub fn new(collect_answers: bool) -> Self {
        Self {
            out: Vec::new(),
            repos: HashMap::new(),
            default_cwd: String::new(),
            last_repo: None,
            last_text: None,
            shown: Vec::new(),
            shown_last: false,
            collect_answers,
            turn_listing: TurnGhListing::default(),
        }
    }

    /// Sets the fallback working directory used when a command event omits its own `cwd`.
    pub fn set_default_cwd(&mut self, cwd: &str) {
        self.default_cwd = cwd.to_string();
    }

    fn add(&mut self, kind: &str, url: String, text: &str, ts: &str, created: bool) {
        if let Some(a) = self.out.iter_mut().find(|a| a.url == url) {
            a.count += 1;
            a.last_seen = ts.into();
            a.created |= created;
        } else {
            self.out.push(Artifact {
                kind: kind.into(),
                text: text.into(),
                url,
                first_seen: ts.into(),
                last_seen: ts.into(),
                count: 1,
                hyper: true,
                created,
                proven: true,
            });
        }
    }

    fn proof(&mut self, kind: &str, url: String, ts: &str, created: bool) {
        self.last_repo = url
            .strip_prefix("https://github.com/")
            .map(|r| r.split('/').take(2).collect::<Vec<_>>().join("/"));
        let text = url.clone();
        self.add(kind, url, &text, ts, created);
    }

    fn repo_at(&mut self, dir: &str) -> Option<String> {
        self.repos
            .entry(dir.to_string())
            .or_insert_with(|| {
                crate::github::repo_of(std::path::Path::new(dir)).map(|(o, r)| format!("{o}/{r}"))
            })
            .clone()
    }

    /// Records a file created or modified by an agent tool call.
    pub fn record_file(&mut self, path: &str, ts: &str, created: bool) {
        if !path.is_empty() {
            self.add("file", format!("file://{path}"), path, ts, created);
        }
    }

    /// Records that the agent invoked a tool, clearing pending answer text and tracking
    /// consecutive image reads shown to the user before the final answer.
    pub fn record_tool_use(&mut self, image_path: Option<&str>) {
        self.last_text = None;
        if let Some(f) = image_path {
            if !self.shown_last {
                self.shown.clear(); // a new run replaces the earlier one
            }
            self.shown.push(f.to_string());
        }
        self.shown_last = image_path.is_some();
    }

    /// Records evidence from a completed shell command and its output.
    pub fn record_shell_result(
        &mut self,
        cmd: &str,
        cwd: &str,
        output: &str,
        failed: bool,
        ts: &str,
    ) {
        let mut dir = if cwd.is_empty() {
            self.default_cwd.clone()
        } else {
            cwd.to_string()
        };
        let cleaned = strip_ansi_if_present(output);
        let res_text = cleaned.as_ref();
        // a failed `gh pr create` still names the PR it hit: "already exists:\n<url>"
        let printed = res_text
            .lines()
            .rev()
            .find_map(|l| l.split_whitespace().last().and_then(gh_target));
        let mut emitted: Vec<String> = Vec::new();
        for c in shell_commands(cmd) {
            let words: Vec<&str> = c
                .split_whitespace()
                .map(|w| w.trim_matches(['"', '\'']))
                .collect();
            if words.first() == Some(&"cd") && words.get(1).is_some_and(|d| d.starts_with('/')) {
                dir = words[1].to_string();
                continue;
            }
            if !failed && !gh_failed(res_text) {
                if let Some(list) = gh_list_act(&words) {
                    let repo = list
                        .repo
                        .or_else(|| self.repo_at(&dir))
                        .or_else(|| self.last_repo.clone());
                    self.turn_listing
                        .harvest(list.scope, repo.as_deref(), res_text);
                    continue;
                }
            }
            let Some(act) = gh_act(&words) else { continue };
            if act.create {
                if let Some((kind, url)) = printed.clone().filter(|(k, _)| *k == act.kind) {
                    emitted.push(url.clone());
                    self.proof(kind, url, ts, true);
                }
                continue;
            }
            if failed || gh_failed(res_text) {
                continue;
            }
            let repo = match act.repo {
                Some(r) => Some(r),
                None if act.url.is_some() => None,
                None => self.repo_at(&dir).or_else(|| self.last_repo.clone()),
            };
            let page = if act.kind == "pr" { "pull" } else { "issues" };
            let url = act
                .url
                .or_else(|| {
                    let (r, n) = (repo?, act.number?);
                    Some(format!("https://github.com/{r}/{page}/{n}"))
                })
                .or_else(|| {
                    (act.merge && act.number.is_none())
                        .then(|| {
                            printed
                                .clone()
                                .filter(|(k, _)| *k == act.kind)
                                .map(|(_, u)| u)
                        })
                        .flatten()
                });
            // `{owner}/{repo}` and the like fail the shape
            if let Some((k, u)) = url.as_deref().and_then(gh_target) {
                emitted.push(u.clone());
                self.proof(k, u, ts, false);
            }
        }
        if !is_read_only_shell(cmd) {
            for p in extract_output_pr_proofs(res_text) {
                if !emitted.iter().any(|u| u == &p.url) {
                    self.proof(p.kind, p.url, ts, true);
                }
            }
        }
    }

    /// Records PR/issue proofs recognized directly in raw command output (e.g. `git push`
    /// `remote:` lines or `gh pr create` banners from truncated or wrapped commands).
    pub fn record_command_output(&mut self, output: &str, ts: &str) {
        for p in extract_output_pr_proofs(output) {
            self.proof(p.kind, p.url, ts, true);
        }
    }

    /// Records evidence from a completed MCP GitHub PR/issue tool call.
    pub fn record_mcp_github(
        &mut self,
        call: &McpGithubCall,
        output: &str,
        failed: bool,
        ts: &str,
    ) {
        if failed {
            return;
        }
        match &call.kind {
            McpGithubKind::Create(kind) => {
                let want = kind.as_str();
                let url = output
                    .split(['"', ' ', '\n'])
                    .filter_map(gh_target)
                    .find(|(k, _)| *k == want);
                if let Some((k, u)) = url {
                    self.proof(k, u, ts, true);
                }
            }
            McpGithubKind::Item {
                kind,
                owner,
                repo,
                number,
            } => {
                let url = format!(
                    "https://github.com/{owner}/{repo}/{}/{number}",
                    kind.url_segment()
                );
                if let Some((k, u)) = gh_target(&url) {
                    self.proof(k, u, ts, false);
                }
            }
            McpGithubKind::List { scope, repo } => {
                let resolved_repo = repo
                    .clone()
                    .or_else(|| {
                        if self.default_cwd.is_empty() {
                            None
                        } else {
                            let dir = self.default_cwd.clone();
                            self.repo_at(&dir)
                        }
                    })
                    .or_else(|| self.last_repo.clone());
                self.turn_listing
                    .harvest(*scope, resolved_repo.as_deref(), output);
            }
        }
    }

    /// Records assistant text that may become the turn's final answer if no tool call follows.
    pub fn record_assistant_text(&mut self, text: &str, ts: &str) {
        self.last_text = Some((text.to_string(), ts.to_string()));
    }

    /// Ends the current turn, flushing the pending answer and shown images when enabled.
    pub fn end_turn(&mut self) {
        if let Some((text, at)) = self.last_text.take().filter(|_| self.collect_answers) {
            self.answer(&text, &at);
            self.shown(&at);
        }
        self.shown.clear();
        self.shown_last = false;
        self.turn_listing = TurnGhListing::default();
    }

    /// Flushes the pending answer and shown images at end-of-file.
    pub fn finish(&mut self) {
        if let Some((text, at)) = self.last_text.take().filter(|_| self.collect_answers) {
            self.answer(&text, &at);
            self.shown(&at);
        }
    }

    pub(crate) fn has_pending_answer(&self) -> bool {
        self.last_text.is_some()
    }

    pub(crate) fn artifacts(&self) -> &[Artifact] {
        &self.out
    }

    pub(crate) fn into_artifacts(self) -> Vec<Artifact> {
        self.out
    }

    /// The agent's answer of a turn: its last text with no tool call after it. A PR or issue
    /// named there counts only when a successful list/search command of the same kind ran in
    /// the turn (capped at `MAX_ANSWER_GH_ITEMS`); plain links and existing files are what it
    /// handed over.
    pub(super) fn answer(&mut self, text: &str, ts: &str) {
        let home = std::env::var("HOME").ok();
        self.answer_with_home(text, ts, home.as_deref());
    }

    fn record_answer_gh(
        &mut self,
        kind: GhKind,
        canonical: String,
        ts: &str,
        seen: &mut Vec<String>,
        gh_added: &mut usize,
    ) {
        if seen.iter().any(|u| u == &canonical) || !link_ok(&canonical) {
            return;
        }
        let already = self.out.iter().any(|a| a.url == canonical);
        if already || *gh_added < MAX_ANSWER_GH_ITEMS {
            self.add(kind.as_str(), canonical.clone(), &canonical, ts, false);
            if !already {
                *gh_added += 1;
            }
            seen.push(canonical);
        }
    }

    pub(super) fn answer_with_home(&mut self, text: &str, ts: &str, home: Option<&str>) {
        static URL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        static REPO_REF: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        static BARE_REF: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let url = URL.get_or_init(|| {
            regex::Regex::new(r#"https?://[^\s"'<>()\[\]{}`|\\]+"#).expect("static regex")
        });
        let mut seen_in_answer: Vec<String> = Vec::new();
        let mut gh_added = 0usize;
        for m in url.find_iter(text) {
            let u = m
                .as_str()
                .trim_end_matches(['.', ',', ';', ':', '!', '?', '*']);
            let gh_item = u.starts_with("https://github.com/")
                && (u.contains("/pull/") || u.contains("/issues/"));
            if gh_item {
                if let Some((k, canonical)) = gh_target(u) {
                    if let Some(kind) = GhKind::from_kind_str(k) {
                        if self.turn_listing.scope.allows(kind) {
                            self.record_answer_gh(
                                kind,
                                canonical,
                                ts,
                                &mut seen_in_answer,
                                &mut gh_added,
                            );
                        }
                    }
                }
                continue;
            }
            if link_ok(u) {
                self.add("link", u.into(), u, ts, false);
            }
        }
        // Correlate `owner/repo#N` and unambiguous bare `#N` refs in the answer against
        // candidates harvested from list/search outputs in this same turn.
        if !self.turn_listing.candidates.is_empty() {
            let repo_ref = REPO_REF.get_or_init(|| {
                regex::Regex::new(
                    r"([A-Za-z0-9_-][A-Za-z0-9_.-]*/[A-Za-z0-9_.-]*[A-Za-z0-9_-])#([1-9]\d*)",
                )
                .expect("static regex")
            });
            let bare_ref =
                BARE_REF.get_or_init(|| regex::Regex::new(r"#([1-9]\d*)").expect("static regex"));
            let mut matched: Vec<(GhKind, String)> = Vec::new();
            for caps in repo_ref.captures_iter(text) {
                let Some(m) = caps.get(0) else { continue };
                let prev_bad = text[..m.start()]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || matches!(c, '/' | '_' | '-' | '.'));
                let next_bad = text[m.end()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                if prev_bad || next_bad {
                    continue;
                }
                let repo = &caps[1];
                let Ok(number) = caps[2].parse::<u64>() else {
                    continue;
                };
                for c in &self.turn_listing.candidates {
                    if c.number == number && c.repo.eq_ignore_ascii_case(repo) {
                        matched.push((c.kind, c.url.clone()));
                    }
                }
            }
            for caps in bare_ref.captures_iter(text) {
                let Some(m) = caps.get(0) else { continue };
                let prev_bad = text[..m.start()].chars().next_back().is_some_and(|c| {
                    c.is_alphanumeric() || matches!(c, '/' | '_' | '-' | '.' | '&')
                });
                let next_bad = text[m.end()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                if prev_bad || next_bad {
                    continue;
                }
                let Ok(number) = caps[1].parse::<u64>() else {
                    continue;
                };
                let mut hit: Option<&GhCandidate> = None;
                let mut unique = true;
                for c in &self.turn_listing.candidates {
                    if c.number == number {
                        if hit.is_some() {
                            unique = false;
                            break;
                        }
                        hit = Some(c);
                    }
                }
                if let Some(c) = hit.filter(|_| unique) {
                    matched.push((c.kind, c.url.clone()));
                }
            }
            for (kind, canonical) in matched {
                self.record_answer_gh(kind, canonical, ts, &mut seen_in_answer, &mut gh_added);
            }
        }
        // files it handed over by path (`/...` or `~/...`) or `file://` link (made by a shell command, not Write)
        for w in text.split(|c: char| c.is_whitespace() || "`\"'()<>[]".contains(c)) {
            let f = w.trim_end_matches(['.', ',', ';', ':', '!', '?', '*']);
            let Some(path) = expand_answer_path(f, home) else {
                continue;
            };
            if std::path::Path::new(&path).is_file() {
                self.add("file", format!("file://{path}"), &path, ts, false);
            }
        }
    }

    /// Images the agent looked at right before its answer: it showed them to the user.
    fn shown(&mut self, ts: &str) {
        let files = std::mem::take(&mut self.shown);
        for f in files {
            self.add("file", format!("file://{f}"), &f, ts, false);
        }
    }
}

/// Per-client incremental transcript parser feeding semantic events into an [`ArtifactSink`].
pub trait TranscriptParser: Send {
    /// Parses complete or trailing transcript lines, pushing extracted events into `sink`.
    fn feed(&mut self, data: &str, sink: &mut ArtifactSink);

    /// Clones parser state for speculative trailing-line finalization without mutating the
    /// committed checkpoint.
    fn box_clone(&self) -> Box<dyn TranscriptParser>;
}
