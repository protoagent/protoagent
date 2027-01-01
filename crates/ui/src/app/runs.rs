//! Pipeline runs: the run screen's actions and the Pipelines tab. Daemon calls run in `perform`.

mod task;
pub(crate) use task::task_editor_id;
pub use task::TaskMsg;

use crate::*;
use protoagent_core::agent::AgentKind;
use protoagent_core::pipeline::Pipeline;
use protoagent_protocol::{DaemonError, RunVerb, ERR_UNTRUSTED};
use protoagent_ui_lib::pipeline_studio::{apply_draft, FindingsFilter, PipelinePreset, StepDraft};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Maximum bytes read when previewing a run document inline in the `Docs` tab.
const MAX_INLINE_DOC_BYTES: u64 = 64 * 1024;

/// Decodes raw document bytes for inline preview, truncating over `MAX_INLINE_DOC_BYTES`.
fn decode_doc_bytes(raw: &[u8]) -> String {
    let truncated = raw.len() as u64 > MAX_INLINE_DOC_BYTES;
    let slice = &raw[..raw.len().min(MAX_INLINE_DOC_BYTES as usize)];
    let mut text = String::from_utf8_lossy(slice).into_owned();
    if truncated {
        text.push_str("\n\n… (truncated at 64 KB)");
    }
    text
}

/// Active sub-tab on a finished/aborted/failed run screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OverTab {
    #[default]
    Summary,
    Step,
    Retro,
    Docs,
    History,
}

/// Filter pill for the runs list on the Pipelines tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RunFilter {
    #[default]
    All,
    Active,
    Finished,
}

/// Run screen and Pipelines tab messages, `Msg::Run`.
#[derive(Debug, Clone)]
pub enum RunMsg {
    /// a graph node was clicked: the panel shows that step; None: the run's own step
    Pick(Option<usize>),
    /// approve / reject / retry / skip / pause / resume / abort; `reason` is for reject
    Action {
        project: ProjectKey,
        run: String,
        verb: RunVerb,
        reason: String,
    },
    /// Reject…: asks for the reason
    RejectOpen {
        project: ProjectKey,
        run: String,
    },
    /// Delete run…: asks first
    DeleteOpen {
        project: ProjectKey,
        run: String,
    },
    Delete {
        project: ProjectKey,
        run: String,
    },
    /// Delete… on pipeline header: asks first
    DeletePipelineOpen {
        project: ProjectKey,
        name: String,
    },
    DeletePipeline {
        project: ProjectKey,
        name: String,
    },
    /// Clear finished… on Pipelines tab or rail pill: asks first when deleting multiple runs
    ClearFinishedOpen {
        project: ProjectKey,
        pipeline: Option<String>,
        count: usize,
    },
    ClearFinished {
        project: ProjectKey,
        pipeline: Option<String>,
    },
    /// Run screen finished-state tab switcher (`Summary | Step | Retro | Docs | History`)
    OverTab(OverTab),
    /// Switch between live formatted feed and raw JSON tail on a headless run step.
    RawView(bool),
    /// Human Takeover on a headless pipeline step: attach to live `feed_pane` or open in terminal.
    Takeover {
        project: ProjectKey,
        run: String,
        open_terminal: bool,
    },
    /// Toggle inline New run composer drawer on the run screen (`prefill` replaces task editor).
    ToggleNewRun {
        prefill: Option<String>,
    },
    /// Open a run document inline inside the `Docs` tab.
    OpenDoc {
        project: ProjectKey,
        name: String,
        path: String,
    },
    /// Async result of loading a run document for inline preview.
    DocLoaded {
        path: String,
        result: Result<String, String>,
    },
    /// Pipelines tab run filter pill (`All | Active | Finished`)
    FilterRuns(RunFilter),
    /// Writes `summary.md` (when `retro == false`) or launches a background retro session (`retro == true`).
    GeneratePostRun {
        project: ProjectKey,
        run: String,
        retro: bool,
    },
    /// `summary.md` was written (its markdown body) or failed.
    SummaryWritten {
        project: ProjectKey,
        run: String,
        result: Result<String, String>,
    },
    /// Background retro session was launched (its id) or failed to start.
    RetroStarted {
        project: ProjectKey,
        run: String,
        result: Result<String, String>,
    },
    /// the run screen's crumb: the project's Pipelines tab on this pipeline
    Back {
        project: ProjectKey,
        pipeline: String,
    },
    /// Pipelines tab: the pipeline shown
    Select(String),
    /// Pipelines tab: the sidebar's search
    Filter(String),
    /// Pipelines tab: the composer of the next run's task
    Task(TaskMsg),
    /// `trust`: the human confirmed the commands of the trust modal
    Start {
        project: ProjectKey,
        pipeline: String,
        trust: bool,
    },
    /// the run started (its id), or why not; `Err((true, text))` is an untrusted pipeline
    Started {
        project: ProjectKey,
        pipeline: String,
        result: Result<String, (bool, String)>,
    },
    /// the last lines of a step session: (execution key, lines)
    Tail(TailKey, Vec<(String, bool)>),
    /// Pipeline Studio `1B`: open/close preset creator panel
    OpenCreate,
    CloseCreate,
    SetNewName(String),
    PickPreset(PipelinePreset),
    CreatePipeline {
        project: ProjectKey,
    },
    /// Pipeline Studio `2B`: select a node in the preview graph to inspect
    PickPreviewStep(ProjectKey, Option<usize>),
    /// Step Inspector: the fields as the human changed them
    EditStep(StepDraft),
    /// writes the changed fields into the pipeline's TOML
    SaveStep,
    /// the pipeline as saved, or why not; `sent` is the draft that was written
    StepSaved {
        project: ProjectKey,
        pipeline: String,
        sent: StepDraft,
        result: Result<SavedStep, String>,
    },
    /// runs the steps from `step` on again; `feedback` goes to its agent
    Replay {
        project: ProjectKey,
        run: String,
        step: usize,
        feedback: String,
    },
    Replayed {
        project: ProjectKey,
        run: String,
        result: Result<(), String>,
    },
    /// Pipeline Studio `3B`: filter or dismiss findings in the run screen's Merged Findings card
    SetFindingsFilter(FindingsFilter),
    ToggleDismissFinding(String, usize),
}

/// A pipeline as `RunMsg::SaveStep` wrote it.
#[derive(Debug, Clone)]
pub struct SavedStep {
    pub spec: Box<Pipeline>,
    /// see `StepEdit::mtime_ms`
    pub mtime_ms: Option<i64>,
}

/// The step the Step Inspector edits.
pub struct StepEdit {
    pub project: ProjectKey,
    pub pipeline: String,
    /// when the file `base` comes from was last changed; a save is refused if it changed since.
    /// None (an older node's daemon does not say): the save is not checked
    pub mtime_ms: Option<i64>,
    /// the step as the inspector read it
    pub base: StepDraft,
    pub draft: StepDraft,
    pub saving: bool,
    /// why the last save was refused
    pub error: String,
}

impl StepEdit {
    pub fn of(&self, project: &ProjectKey, pipeline: &str) -> bool {
        self.project == *project && self.pipeline == pipeline
    }
}

/// Execution identity and lifecycle state for a polled step session tail.
///
/// Keying by attempt, daemon session instance id, timestamps, and `alive` ensures a step
/// that transitions from running to failed/stopped re-fetches its final screen and drops any
/// stale in-flight mid-run response instead of staying frozen on an early snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TailKey {
    session: String,
    attempt: u32,
    instance: String,
    started_at: String,
    finished_at: String,
    alive: bool,
    known: bool,
}

impl TailKey {
    pub(crate) fn for_step(
        session: &str,
        attempt: u32,
        info: Option<&protoagent_protocol::SessionInfo>,
        alive: bool,
    ) -> Self {
        match info {
            Some(s) => Self {
                session: session.to_string(),
                attempt,
                instance: s.id.clone(),
                started_at: s.started_at.clone(),
                finished_at: s.finished_at.clone(),
                alive,
                known: true,
            },
            None => Self {
                session: session.to_string(),
                attempt,
                known: false,
                ..Default::default()
            },
        }
    }

    /// True when both keys refer to the same run attempt and daemon session instance
    /// (differing only in lifecycle phase or `finished_at`).
    fn same_execution(&self, other: &Self) -> bool {
        self.session == other.session
            && self.attempt == other.attempt
            && self.instance == other.instance
            && self.started_at == other.started_at
            && self.known == other.known
    }
}

/// Run screen and Pipelines tab state of the window.
pub struct RunsUi {
    /// the step the user picked on the run screen
    pub sel: Option<usize>,
    /// the pipeline shown on the Pipelines tab
    pub pipeline: Option<String>,
    /// search text of the pipelines sidebar
    pub filter: String,
    /// the next run's task
    pub task_editor: iced::widget::text_editor::Content,
    /// the selected row of the task's `/` and `@` popover
    pub task_complete_idx: usize,
    /// the token whose popover Esc closed (`Query::raw_key`)
    pub task_dismissed: Option<String>,
    /// what `@` offers: a project and its files, empty until they are listed
    pub task_files: Option<(ProjectKey, Vec<String>)>,
    /// a `RunStart` is on its way
    pub starting: bool,
    /// the last lines of the step session the run screen shows: (session id, lines)
    pub tail: (String, Vec<(String, bool)>),
    /// execution key corresponding to `tail`, used to re-fetch after exit or retry
    pub(crate) tail_key: TailKey,
    /// reads of `tail`'s session so far: a session that is over and answers empty (gone, an old
    /// daemon) is asked `TAIL_TRIES` times, not on every tick
    pub tail_tries: u8,
    /// Pipeline Studio `1B`: whether the Create Pipeline panel is open
    pub creating: bool,
    pub new_name: String,
    pub new_preset: PipelinePreset,
    /// Pipeline Studio `2B`: selected step index in the pipeline preview graph
    pub preview_sel: Option<usize>,
    /// Cached preflight diagnostics for `preview_sel` (computed on selection, never in `view()`).
    pub preview_issues: Vec<String>,
    /// Unsaved fields of `preview_sel`.
    pub edit: Option<StepEdit>,
    /// Pipeline Studio `3B`: active filter and dismissed `(run_id, idx)` pairs in Merged Findings
    pub findings_filter: FindingsFilter,
    pub dismissed_findings: BTreeSet<(String, usize)>,
    /// Active tab on the finished run screen (`Summary | Retro | Docs`).
    pub over_tab: OverTab,
    /// Active run list filter on the Pipelines tab (`All | Active | Finished`).
    pub run_filter: RunFilter,
    /// Run ids currently generating `retro.md` mapped to their spawned session id
    /// (`None` while `AssignmentNew` is still in flight).
    pub retro_generating: BTreeMap<String, Option<String>>,
    /// Pipeline run rendered inline inside each project's `Pipelines` tab.
    pub open_runs: std::collections::HashMap<ProjectKey, String>,
    /// Whether the inline New run composer drawer is open on the run screen.
    pub new_run_open: bool,
    /// Document currently opened inline in the `Docs` tab: `(filename, absolute_path)`.
    pub doc_open: Option<(String, String)>,
    /// Loaded contents of `doc_open`; `None` while loading.
    pub doc_body: Option<Result<String, String>>,
    /// Live feed preview pane for the currently displayed headless pipeline step (when not already
    /// open as a terminal tab in `self.ws.terms`).
    pub feed: Option<crate::TermScreen>,
    /// Show raw JSON/terminal tail instead of the formatted feed on headless steps.
    pub raw_view: bool,
}

impl Default for RunsUi {
    fn default() -> Self {
        Self {
            sel: None,
            pipeline: None,
            filter: String::new(),
            task_editor: Default::default(),
            task_complete_idx: 0,
            task_dismissed: None,
            task_files: None,
            starting: false,
            tail: (String::new(), Vec::new()),
            tail_key: TailKey::default(),
            tail_tries: 0,
            creating: false,
            new_name: String::new(),
            new_preset: PipelinePreset::ParallelAuditAndFix,
            preview_sel: None,
            preview_issues: Vec::new(),
            edit: None,
            findings_filter: FindingsFilter::default(),
            dismissed_findings: BTreeSet::new(),
            over_tab: OverTab::default(),
            run_filter: RunFilter::default(),
            retro_generating: BTreeMap::new(),
            open_runs: std::collections::HashMap::new(),
            new_run_open: false,
            doc_open: None,
            doc_body: None,
            feed: None,
            raw_view: false,
        }
    }
}

impl RunsUi {
    /// The inline run id opened on `pk`'s `Pipelines` tab, if any.
    pub fn open_run_of(&self, pk: &ProjectKey) -> Option<&str> {
        self.open_runs.get(pk).map(String::as_str)
    }

    /// The pipeline the tab shows for `p`: the picked one, else the first.
    pub fn shown<'a>(&'a self, p: &'a ProjectState) -> Option<&'a str> {
        (self.pipeline.as_deref())
            .filter(|s| p.pipelines.iter().any(|(n, _)| n == s))
            .or_else(|| p.pipelines.first().map(|(n, _)| n.as_str()))
    }

    fn clear_tail(&mut self) {
        self.tail = Default::default();
        self.tail_key = TailKey::default();
        self.tail_tries = 0;
    }

    fn clear_preview(&mut self) {
        self.preview_sel = None;
        self.preview_issues.clear();
        self.edit = None;
    }
}

/// The project's profiles as preflight and the step pills take them.
pub(crate) fn known_profiles(p: &ProjectState) -> Vec<protoagent_core::profiles::Profile> {
    use protoagent_core::profiles::Profile;
    let known = |name: &str| {
        Profile::builtin(name).unwrap_or_else(|| Profile {
            name: name.into(),
            ..Default::default()
        })
    };
    p.profiles.iter().map(|i| known(&i.name)).collect()
}

/// A pipeline's file in the project at `path`.
pub(crate) fn toml_path(path: &str, name: &str) -> String {
    format!("{path}/.protoagent/pipelines/{name}.toml")
}

/// Sets the fields that differ between `base` and `new` in the pipeline at `path` on the node.
/// Fails with `ERR_CONFLICT` and writes nothing if the file is not the one of `mtime_ms`.
fn write_step(
    c: &mut protoagent_protocol::client::Connection,
    path: &str,
    roles: &[protoagent_core::roles::Role],
    base: &StepDraft,
    new: &StepDraft,
    mtime_ms: Option<i64>,
) -> anyhow::Result<SavedStep> {
    let mut raw = Vec::new();
    c.read_file(path, &mut raw)?;
    let (text, spec) =
        apply_draft(&String::from_utf8(raw)?, roles, base, new).map_err(anyhow::Error::msg)?;
    let entry = c.write_file(path, text.as_bytes(), mtime_ms)?;
    Ok(SavedStep {
        spec: Box::new(spec),
        // a symlink's entry has the time of the link, the node compares the target's
        mtime_ms: (entry.kind != protoagent_protocol::FileKind::Symlink).then_some(entry.mtime_ms),
    })
}

/// Why a step was not saved, for the inspector.
fn save_error(e: anyhow::Error) -> String {
    if protoagent_protocol::is_conflict(&e) {
        "Not saved: the file changed on disk. Pick the step again to reload it, then edit.".into()
    } else {
        format!("{e:#}")
    }
}

/// Metadata of a pull request associated with a run's branch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PrSummary {
    number: u64,
    title: String,
    url: String,
    state: String,
}

/// Optional VCS, PR, handoff, and artifact details enriching `summary.md`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct SummaryContext {
    pr: Option<PrSummary>,
    pr_url: Option<String>,
    diff_stat: Option<String>,
    changed_files: Vec<String>,
    extra_files: usize,
    handoff_excerpt: Option<String>,
    artifacts: Vec<String>,
}

const MAX_SUMMARY_FILES: usize = 12;
const MAX_HANDOFF_LINES: usize = 15;
const PR_LIST_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs a short command with closed stdin and stderr, killing and reaping it on timeout.
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Option<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = Vec::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_end(&mut stdout);
                }
                return Some(Output {
                    status,
                    stdout,
                    stderr: Vec::new(),
                });
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn extract_handoff_excerpt(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|l| {
            let trimmed = l.trim().to_ascii_lowercase();
            trimmed == "## what changed" || trimmed == "## changes"
        })
        .map(|i| i + 1);
    let slice = match start {
        Some(idx) => lines
            .iter()
            .skip(idx)
            .take_while(|l| !l.trim_start().starts_with("## "))
            .copied()
            .filter(|l| !l.trim().is_empty())
            .take(MAX_HANDOFF_LINES)
            .collect::<Vec<_>>(),
        None => lines
            .iter()
            .copied()
            .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
            .take(10)
            .collect::<Vec<_>>(),
    };
    (!slice.is_empty()).then(|| slice.join("\n"))
}

fn fetch_pr_summary(workdir: &str, branch: &str) -> Option<PrSummary> {
    if branch.is_empty() {
        return None;
    }
    let mut cmd = Command::new("gh");
    // Split with concat! so theme::audit does not confuse this env var with a GH_* color token.
    cmd.current_dir(workdir)
        .env(concat!("GH", "_", "PROMPT_DISABLED"), "1")
        .args([
            "pr",
            "list",
            "--head",
            branch,
            "--state",
            "all",
            "--json",
            "number,title,url,state",
            "--limit",
            "1",
        ]);
    let out = run_with_timeout(cmd, PR_LIST_TIMEOUT)?;
    if !out.status.success() {
        return None;
    }
    let list: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let item = list.as_array()?.first()?;
    let number = item.get("number")?.as_u64()?;
    let title = item.get("title")?.as_str()?.to_owned();
    let url = item.get("url")?.as_str()?.to_owned();
    let state = item
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("OPEN")
        .to_ascii_lowercase();
    Some(PrSummary {
        number,
        title,
        url,
        state,
    })
}

fn fetch_diff_summary(r: &protoagent_core::pipeline::Run) -> (Option<String>, Vec<String>, usize) {
    if r.base.is_empty() {
        return (None, Vec::new(), 0);
    }
    let (repo, range) = if !r.branch.is_empty()
        && Command::new("git")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .args([
                "-C",
                &r.workdir,
                "rev-parse",
                "--verify",
                "--quiet",
                &r.branch,
            ])
            .status()
            .is_ok_and(|s| s.success())
    {
        (r.workdir.as_str(), format!("{}..{}", r.base, r.branch))
    } else if !r.worktree.is_empty() && Path::new(&r.worktree).is_dir() {
        (r.worktree.as_str(), r.base.clone())
    } else {
        return (None, Vec::new(), 0);
    };

    let stat = Command::new("git")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .args(["-C", repo, "diff", "--shortstat", &range])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());

    let files_out = Command::new("git")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .args(["-C", repo, "diff", "--name-only", &range])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let extra = files_out.len().saturating_sub(MAX_SUMMARY_FILES);
    let files = files_out.into_iter().take(MAX_SUMMARY_FILES).collect();
    (stat, files, extra)
}

fn extract_pr_url(text: &str) -> Option<String> {
    for (start, _) in text.match_indices("https://") {
        let rest = &text[start..];
        let end = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, ')' | ']' | '`' | '>' | '"' | '\'' | '(' | '[' | '<')
            })
            .unwrap_or(rest.len());
        let candidate = rest[..end].trim_end_matches([')', ']', '.', ',', '`', '>', ';', ':']);
        let is_pr = ["/pull/", "/merge_requests/"].iter().any(|marker| {
            candidate
                .find(marker)
                .and_then(|pos| candidate[pos + marker.len()..].chars().next())
                .is_some_and(|c| c.is_ascii_digit())
        });
        if is_pr {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn extract_pr_url_from_dir(dir: &str) -> Option<String> {
    for name in ["handoff-pr.md", "pr-body.md"] {
        if let Ok(text) = std::fs::read_to_string(format!("{dir}/{name}")) {
            if let Some(url) = extract_pr_url(&text) {
                return Some(url);
            }
        }
    }
    let mut handoffs: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            (name.starts_with("handoff-") && name.ends_with(".md") && name != "handoff-pr.md")
                .then_some(name)
        })
        .collect();
    handoffs.sort();
    for name in handoffs {
        if let Ok(text) = std::fs::read_to_string(format!("{dir}/{name}")) {
            if let Some(url) = extract_pr_url(&text) {
                return Some(url);
            }
        }
    }
    None
}

fn collect_run_artifacts(dir: &str) -> Vec<String> {
    let mut artifacts: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            (!name.starts_with('.') && name != "summary.md" && name != "run.json").then_some(name)
        })
        .collect();
    artifacts.sort();
    artifacts
}

/// Best-effort PR, git diff, handoff, and artifact collection; runs off the UI thread.
fn collect_summary_context(
    r: &protoagent_core::pipeline::Run,
    dir: &str,
    is_local: bool,
) -> SummaryContext {
    if !is_local || r.workdir.is_empty() || !Path::new(&r.workdir).is_dir() {
        return SummaryContext::default();
    }
    let pr = fetch_pr_summary(&r.workdir, &r.branch);
    let pr_url = if pr.is_none() {
        extract_pr_url_from_dir(dir)
    } else {
        None
    };
    let (diff_stat, changed_files, extra_files) = fetch_diff_summary(r);
    let handoff_excerpt = std::fs::read_to_string(format!("{dir}/handoff-implement.md"))
        .ok()
        .and_then(|s| extract_handoff_excerpt(&s));
    let artifacts = collect_run_artifacts(dir);
    SummaryContext {
        pr,
        pr_url,
        diff_stat,
        changed_files,
        extra_files,
        handoff_excerpt,
        artifacts,
    }
}

/// Formats a token count compactly for summary output (e.g. `18.6M`, `140.1k`, `512`).
fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Deterministic markdown summary written to `<run_dir>/summary.md`.
fn build_summary_md(r: &protoagent_core::pipeline::Run, ctx: &SummaryContext) -> String {
    use protoagent_core::pipeline::{RunState, StepState};
    use std::fmt::Write as _;

    let state = match r.state {
        RunState::Running => "running",
        RunState::Paused => "paused",
        RunState::Done => "done",
        RunState::Failed => "failed",
        RunState::Aborted => "aborted",
    };
    let mut out = String::new();
    let _ = writeln!(out, "# Run `{}` — {}", r.id, r.pipeline.name);
    if let Some(pr) = &ctx.pr {
        let _ = writeln!(out, "\n## Pull Request");
        let _ = writeln!(
            out,
            "- #{} {} ({}) — {}",
            pr.number, pr.title, pr.state, pr.url
        );
    } else if let Some(url) = &ctx.pr_url {
        let _ = writeln!(out, "\n## Pull Request");
        let _ = writeln!(out, "- {url}");
    }
    if let Some(excerpt) = &ctx.handoff_excerpt {
        let _ = writeln!(out, "\n## What changed");
        let _ = writeln!(out, "{excerpt}");
    }
    if ctx.diff_stat.is_some() || !ctx.changed_files.is_empty() {
        let _ = writeln!(out, "\n## Changes");
        if let Some(stat) = &ctx.diff_stat {
            let _ = writeln!(out, "- {stat}");
        }
        for file in &ctx.changed_files {
            let _ = writeln!(out, "- `{file}`");
        }
        if ctx.extra_files > 0 {
            let _ = writeln!(out, "- ... and {} more", ctx.extra_files);
        }
    }
    if !ctx.artifacts.is_empty() {
        let _ = writeln!(out, "\n## Artifacts");
        for name in &ctx.artifacts {
            let _ = writeln!(out, "- `{name}`");
        }
    }
    let _ = writeln!(out, "\n## Run details");
    let _ = writeln!(out, "- State: `{state}`");
    if !r.branch.is_empty() {
        let _ = writeln!(out, "- Branch: `{}`", r.branch);
    }
    let total_cost = r.total_usd();
    if total_cost > 0.0 {
        let _ = writeln!(out, "- Cost: `${total_cost:.4}`");
    }
    let _ = writeln!(out, "\n## Completed steps");
    let mut done_any = false;
    let mut fail_lines = Vec::new();
    for (i, (step, sr)) in r.pipeline.steps.iter().zip(&r.steps).enumerate() {
        match &sr.state {
            StepState::Done { .. } => {
                done_any = true;
                let _ = write!(out, "- `{}`", step.id);
                if sr.attempt > 0 {
                    let _ = write!(out, " ({} attempts)", sr.attempt + 1);
                }
                let step_cost = r.step_usd(i);
                if step_cost > 0.0 {
                    let _ = write!(out, " — `${step_cost:.4}`");
                } else if sr.spend.input > 0 || sr.spend.output > 0 {
                    let _ = write!(
                        out,
                        " — {} in / {} out",
                        format_tokens(sr.spend.input),
                        format_tokens(sr.spend.output)
                    );
                }
                if let Some(v) = &sr.verdict {
                    let label = if v.ok {
                        "verdict ok"
                    } else {
                        "verdict rejected"
                    };
                    let _ = write!(out, " — {label}");
                }
                out.push('\n');
            }
            StepState::Failed { reason, .. } => {
                fail_lines.push(format!("- `{}` failed: {reason}", step.id));
            }
            _ => {}
        }
    }
    if !done_any {
        let _ = writeln!(out, "- None");
    }
    for h in &r.history {
        if h.event == "returned" && !h.detail.is_empty() {
            fail_lines.push(format!("- Returned to `{}` from `{}`", h.step, h.detail));
        }
    }
    let _ = writeln!(out, "\n## Failures & retries");
    if fail_lines.is_empty() {
        let _ = writeln!(out, "- None");
    } else {
        for line in fail_lines {
            let _ = writeln!(out, "{line}");
        }
    }
    out
}

/// Picks the agent to launch a retro session with: the run's first agent step, then the
/// window's selected launch agent, else `"claude"`.
fn retro_agent(r: &protoagent_core::pipeline::Run, fallback: &str) -> String {
    use protoagent_core::pipeline::StepKind;
    for step in &r.pipeline.steps {
        match &step.kind {
            StepKind::Agent { agent, .. } if !agent.is_empty() => return agent.clone(),
            StepKind::Role { role } => {
                if let Some(found) = r.roles.iter().find(|x| &x.id == role || &x.name == role) {
                    if !found.agent.is_empty() {
                        return found.agent.clone();
                    }
                }
            }
            _ => {}
        }
    }
    if !fallback.is_empty() {
        fallback.to_string()
    } else {
        "claude".to_string()
    }
}

/// What a retro on a local node reads, only files that exist: the run's documents, then the log
/// and the transcript of each of its step sessions. Reads the disk: call it off the UI thread.
fn retro_sources(r: &protoagent_core::pipeline::Run, dir: &str, home: &Path) -> Vec<String> {
    let mut docs: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            name == "run.json"
                || (name.ends_with(".md") && name != "retro.md")
                || (name.starts_with("unverified-") && name.ends_with(".txt"))
        })
        .collect();
    docs.sort();
    let logs = protoagent_core::paths::logs_dir(home);
    let mut seen = BTreeSet::new();
    let mut sessions = Vec::new();
    for step in &r.steps {
        for id in [step.state.assignment(), step.prev_assignment.as_deref()]
            .into_iter()
            .flatten()
        {
            if id.is_empty() || !seen.insert(id) {
                continue;
            }
            sessions.push(logs.join(format!("{id}.log")));
            if let Ok(Some((path, _))) = protoagent_core::project::transcript(home, &r.workdir, id)
            {
                sessions.push(path);
            }
        }
    }
    (docs.into_iter().chain(sessions))
        .filter(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// The prompt of a retro session. `sources` (`retro_sources`) are named one by one: file tools
/// cannot list a folder, and the prompt rules out shell commands.
fn retro_prompt(r: &protoagent_core::pipeline::Run, dir: &str, sources: &[String]) -> String {
    let read = if sources.is_empty() {
        format!(
            "Read `task.md`, `summary.md` (if present), `run.json`, `unverified-*.txt`, and `handoff-*.md` in `{dir}`."
        )
    } else {
        format!(
            "Read these files; you may read all of them without asking:\n{}\n\
             The `.log` and `.jsonl` files are the step sessions and can be large: read them in \
             parts (offset and limit) to find the cause of each retry.\n",
            sources
                .iter()
                .map(|p| format!("- `{p}`"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    format!(
        "Write a concise retrospective for pipeline run `{}` ({}) into `{dir}/retro.md`. \
         Use file tools only (do not run shell commands). \
         {read} \
         Match the language of `task.md` (for example, write in Russian if `task.md` is in Russian, \
         or English if it is in English). \
         Cover: what worked, what failed or caused retries, wasted cost/time, and 2-3 concrete pipeline improvements.",
        r.id, r.pipeline.name
    )
}

/// CLI arguments for a background retro session: Claude runs in `auto` mode (the user goes on
/// working in the session, and `acceptEdits` asks about nearly every shell command),
/// gets `--add-dir` for the run directory and run worktree (when distinct from `workdir`),
/// and `--allowedTools Read(//...)` for each of `sources` outside the run directory.
fn retro_args(
    agent: &str,
    r: &protoagent_core::pipeline::Run,
    dir: &str,
    sources: &[String],
) -> Vec<String> {
    let kind = AgentKind::from_name(agent);
    let caps = kind.caps();
    let mut args = Vec::new();
    if kind == AgentKind::Claude {
        args.extend(["--permission-mode".into(), "auto".into()]);
    }
    if caps.pipeline_add_dir {
        args.extend(["--add-dir".into(), dir.to_string()]);
        if !r.worktree.is_empty() && r.worktree != r.workdir && r.worktree != dir {
            args.extend(["--add-dir".into(), r.worktree.clone()]);
        }
    }
    if caps.pipeline_allowed_tools {
        for path in sources.iter().filter(|p| !Path::new(p).starts_with(dir)) {
            let rule = if path.starts_with('/') {
                // Claude Code uses `//` to anchor an absolute path rule.
                format!("Read(/{path})")
            } else {
                format!("Read({path})")
            };
            args.extend(["--allowedTools".into(), rule]);
        }
    }
    args
}

/// Lines of a step session's tail on the run screen.
const TAIL: u16 = 8;

impl App {
    pub(crate) fn handle_runs(&mut self, msg: RunMsg) -> Task<Msg> {
        match msg {
            RunMsg::Pick(i) => {
                self.runs.sel = i;
                match i {
                    Some(_) => self.runs.over_tab = OverTab::Step,
                    None if self.runs.over_tab == OverTab::Step => {
                        self.runs.over_tab = OverTab::Summary;
                    }
                    None => {}
                }
                self.run_tail_poll()
            }
            RunMsg::Action {
                project,
                run,
                verb,
                reason,
            } => {
                self.modal = None;
                let refresh = self.refresh(&project);
                let d = Daemon::for_node(&project.node);
                let what = format!("{verb:?} run {run}").to_lowercase();
                perform(
                    move || {
                        d.with_conn(|c| c.run_action(&project.path, &run, verb, &reason))
                            .map(|_| what)
                    },
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            RunMsg::RejectOpen { project, run } => {
                self.fields = modal::Fields::default();
                self.modal = Some(modal::Kind::Reject { project, run });
                iced::widget::operation::focus(modal::INPUT_ID)
            }
            RunMsg::DeleteOpen { project, run } => {
                self.modal = Some(modal::Kind::RunDelete { project, run });
                Task::none()
            }
            RunMsg::Delete { project, run } => {
                self.modal = None;
                let run_tab = SessionKey::run(&project, &run);
                let was_focused =
                    self.screen == Screen::Terminal && self.ws.focused_key() == Some(&run_tab);
                if self.ws.locate(&run_tab).is_some() {
                    self.ws.close_session(&run_tab);
                    let _ = self.after_close();
                }
                if was_focused {
                    let proj_tab = SessionKey::project(&project);
                    self.open_tool_tab(&project, &proj_tab);
                } else if matches!(&self.screen, Screen::Run(p, r) if *p == project && *r == run) {
                    self.screen = Screen::Project(project.clone());
                }
                let refresh = self.refresh(&project);
                let d = Daemon::for_node(&project.node);
                perform(
                    move || {
                        d.with_conn(|c| c.run_delete(&project.path, &run))
                            .map(|_| format!("deleted run {run} with its step sessions"))
                    },
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            RunMsg::DeletePipelineOpen { project, name } => {
                self.modal = Some(modal::Kind::PipelineDelete { project, name });
                Task::none()
            }
            RunMsg::DeletePipeline { project, name } => {
                self.modal = None;
                if self.runs.pipeline.as_deref() == Some(name.as_str()) {
                    self.runs.pipeline = None;
                    self.runs.clear_preview();
                }
                let file_path = toml_path(&project.path, &name);
                let refresh = self.refresh(&project);
                let d = Daemon::for_node(&project.node);
                perform(
                    move || {
                        let r = d.with_conn(|c| c.delete_path(&file_path, false));
                        match r {
                            Ok(()) => Ok(format!("deleted pipeline {name}.toml")),
                            Err(e) if protoagent_protocol::is_unknown_request(&e) => {
                                if d.node().is_local() {
                                    std::fs::remove_file(&file_path)?;
                                    Ok(format!("deleted pipeline {name}.toml"))
                                } else {
                                    anyhow::bail!(
                                        "this node's daemon cannot delete files yet: update it"
                                    );
                                }
                            }
                            Err(e) => Err(e),
                        }
                    },
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            RunMsg::ClearFinishedOpen {
                project,
                pipeline,
                count,
            } => {
                if count == 0 {
                    return Task::none();
                }
                self.modal = Some(modal::Kind::RunsClear {
                    project,
                    pipeline,
                    count,
                });
                Task::none()
            }
            RunMsg::ClearFinished { project, pipeline } => {
                self.modal = None;
                let ids: Vec<String> = self
                    .states
                    .get(&project)
                    .map(|p| {
                        p.runs
                            .iter()
                            .filter(|r| {
                                matches!(
                                    r.state,
                                    protoagent_core::pipeline::RunState::Done
                                        | protoagent_core::pipeline::RunState::Aborted
                                        | protoagent_core::pipeline::RunState::Failed
                                ) && pipeline
                                    .as_deref()
                                    .is_none_or(|name| r.pipeline.name == name)
                            })
                            .map(|r| r.id.clone())
                            .collect()
                    })
                    .unwrap_or_default();
                if ids.is_empty() {
                    return Task::none();
                }
                let mut closed_focused = false;
                for run in &ids {
                    let run_tab = SessionKey::run(&project, run);
                    if self.screen == Screen::Terminal && self.ws.focused_key() == Some(&run_tab) {
                        closed_focused = true;
                    }
                    if self.ws.locate(&run_tab).is_some() {
                        self.ws.close_session(&run_tab);
                        let _ = self.after_close();
                    }
                    if matches!(&self.screen, Screen::Run(p, r) if *p == project && r == run) {
                        self.screen = Screen::Project(project.clone());
                    }
                }
                if closed_focused {
                    let proj_tab = SessionKey::project(&project);
                    self.open_tool_tab(&project, &proj_tab);
                }
                let refresh = self.refresh(&project);
                let d = Daemon::for_node(&project.node);
                perform(
                    move || {
                        d.with_conn(|c| {
                            let mut deleted = 0usize;
                            let mut errors = Vec::new();
                            for run in &ids {
                                match c.run_delete(&project.path, run) {
                                    Ok(()) => deleted += 1,
                                    Err(e) => errors.push(format!("{run}: {e:#}")),
                                }
                            }
                            if errors.is_empty() {
                                let noun = if deleted == 1 { "run" } else { "runs" };
                                Ok(format!("cleared {deleted} finished {noun}"))
                            } else {
                                anyhow::bail!(
                                    "cleared {deleted} of {} runs; failed: {}",
                                    ids.len(),
                                    errors.join("; ")
                                )
                            }
                        })
                    },
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            RunMsg::OverTab(tab) => {
                self.runs.over_tab = tab;
                if tab == OverTab::Summary {
                    self.runs.sel = None;
                }
                Task::none()
            }
            RunMsg::RawView(raw) => {
                self.runs.raw_view = raw;
                if raw {
                    self.run_tail_poll()
                } else {
                    Task::none()
                }
            }
            RunMsg::Takeover {
                project,
                run,
                open_terminal,
            } => self.handle_run_takeover(project, run, open_terminal),
            RunMsg::ToggleNewRun { prefill } => {
                if let Some(text) = prefill {
                    self.runs.new_run_open = true;
                    self.runs.set_task(&text);
                } else {
                    self.runs.new_run_open = !self.runs.new_run_open;
                }
                Task::none()
            }
            RunMsg::OpenDoc {
                project,
                name,
                path,
            } => {
                self.runs.over_tab = OverTab::Docs;
                if self
                    .runs
                    .doc_open
                    .as_ref()
                    .is_some_and(|(_, open_path)| open_path == &path)
                    && self.runs.doc_body.is_some()
                {
                    return Task::none();
                }
                self.runs.doc_open = Some((name, path.clone()));
                self.runs.doc_body = None;
                let load_path = path.clone();
                let is_local = project.node.is_local();
                let d = Daemon::for_node(&project.node);
                perform(
                    move || {
                        let mut raw = Vec::new();
                        if is_local {
                            std::fs::File::open(&load_path)
                                .and_then(|f| {
                                    f.take(MAX_INLINE_DOC_BYTES + 1).read_to_end(&mut raw)
                                })
                                .map_err(|e| format!("{e}"))?;
                        } else {
                            d.with_conn(|c| c.read_file(&load_path, &mut raw))
                                .map_err(|e| format!("{e:#}"))?;
                        }
                        Ok(decode_doc_bytes(&raw))
                    },
                    move |result| Msg::Run(RunMsg::DocLoaded { path, result }),
                )
            }
            RunMsg::DocLoaded { path, result } => {
                if self
                    .runs
                    .doc_open
                    .as_ref()
                    .is_some_and(|(_, open_path)| open_path == &path)
                {
                    self.runs.doc_body = Some(result);
                }
                Task::none()
            }
            RunMsg::FilterRuns(filter) => {
                self.runs.run_filter = filter;
                Task::none()
            }
            RunMsg::GeneratePostRun {
                project,
                run,
                retro,
            } => {
                let Some(r) = self
                    .states
                    .get(&project)
                    .and_then(|p| p.runs.iter().find(|x| x.id == run))
                    .cloned()
                else {
                    return Task::none();
                };
                let dir = protoagent_core::pipeline::run_dir(&r);
                let d = Daemon::for_node(&project.node);
                if !retro {
                    self.runs.over_tab = OverTab::Summary;
                    let path = format!("{dir}/summary.md");
                    let pkey = project.clone();
                    let run_id = run.clone();
                    let is_local = project.node.is_local();
                    perform(
                        move || {
                            let mut ctx = collect_summary_context(&r, &dir, is_local);
                            let content = d
                                .with_conn(|c| {
                                    if !is_local && ctx.handoff_excerpt.is_none() {
                                        let mut raw = Vec::new();
                                        if c.read_file(
                                            &format!("{dir}/handoff-implement.md"),
                                            &mut raw,
                                        )
                                        .is_ok()
                                        {
                                            ctx.handoff_excerpt = extract_handoff_excerpt(
                                                &String::from_utf8_lossy(&raw),
                                            );
                                        }
                                    }
                                    let content = build_summary_md(&r, &ctx);
                                    c.write_file(&path, content.as_bytes(), None)
                                        .map(|_| content)
                                })
                                .map_err(|e| format!("{e:#}"))?;
                            Ok(content)
                        },
                        move |result| {
                            Msg::Run(RunMsg::SummaryWritten {
                                project: pkey,
                                run: run_id,
                                result,
                            })
                        },
                    )
                } else {
                    self.runs.over_tab = OverTab::Retro;
                    self.runs.retro_generating.insert(run.clone(), None);
                    let path = project.path.clone();
                    let pkey = project.clone();
                    let run_id = run.clone();
                    let agent = retro_agent(&r, &self.launch.agent);
                    let headless = AgentKind::from_name(&agent) == AgentKind::Claude;
                    let is_local = project.node.is_local();
                    perform(
                        move || {
                            let sources = if is_local {
                                retro_sources(&r, &dir, &protoagent_core::paths::home())
                            } else {
                                Vec::new()
                            };
                            let prompt = retro_prompt(&r, &dir, &sources);
                            let args = retro_args(&agent, &r, &dir, &sources);
                            let spec = protoagent_protocol::NewAssignment {
                                name: format!("retro-{}", r.id),
                                unique_name: true,
                                agent,
                                adhoc: true,
                                args,
                                prompt,
                                headless,
                                ..Default::default()
                            };
                            let a = d.with_conn(|c| {
                                protoagent_core::client::daemon::new_assignment(
                                    c, &path, spec, true, None,
                                )
                            })?;
                            Ok(a.id)
                        },
                        move |res: anyhow::Result<String>| {
                            Msg::Run(RunMsg::RetroStarted {
                                project: pkey,
                                run: run_id,
                                result: res.map_err(|e| format!("{e:#}")),
                            })
                        },
                    )
                }
            }
            RunMsg::SummaryWritten {
                project,
                run,
                result,
            } => match result {
                Ok(content) => {
                    if let Some(p) = self.states.get_mut(&project) {
                        p.run_files.entry(run.clone()).or_default().summary = content;
                    }
                    self.push_event(&format!("wrote summary.md for run {run}"), None);
                    self.refresh(&project)
                }
                Err(e) => {
                    self.push_event(&e, None);
                    Task::none()
                }
            },
            RunMsg::RetroStarted {
                project,
                run,
                result,
            } => match result {
                Ok(session_id) => {
                    self.runs
                        .retro_generating
                        .insert(run.clone(), Some(session_id));
                    self.push_event(&format!("generating retro.md for run {run}"), None);
                    self.refresh(&project)
                }
                Err(e) => {
                    self.runs.retro_generating.remove(&run);
                    self.push_event(&e, None);
                    Task::none()
                }
            },
            RunMsg::Back { project, pipeline } => {
                self.set_project_tab(project.clone(), ProjectTab::Pipelines);
                self.runs.open_runs.remove(&project);
                self.runs.clear_preview();
                self.runs.pipeline = Some(pipeline);
                Task::done(Msg::Nav(NavMsg::OpenProject(project)))
            }
            RunMsg::Select(p) => {
                self.runs.pipeline = Some(p);
                self.runs.clear_preview();
                self.runs.creating = false;
                Task::none()
            }
            RunMsg::Filter(q) => {
                self.runs.filter = q;
                Task::none()
            }
            RunMsg::Task(m) => self.handle_task(m),
            RunMsg::Start {
                project,
                pipeline,
                trust,
            } => {
                self.modal = None;
                self.runs.starting = true;
                let (d, task) = (
                    Daemon::for_node(&project.node),
                    self.runs.task_editor.text(),
                );
                let (path, name) = (project.path.clone(), pipeline.clone());
                let headless = self.prefs.headless_steps;
                perform(
                    move || {
                        let r = d.with_conn(|c| c.run_start(&path, &name, &task, trust, headless));
                        match r {
                            Ok(v) => Ok(v["id"].as_str().unwrap_or_default().to_string()),
                            Err(e) => Err((
                                e.downcast_ref::<DaemonError>()
                                    .is_some_and(|d| d.code.as_deref() == Some(ERR_UNTRUSTED)),
                                format!("{e:#}"),
                            )),
                        }
                    },
                    move |result| {
                        Msg::Run(RunMsg::Started {
                            project,
                            pipeline,
                            result,
                        })
                    },
                )
            }
            RunMsg::Started {
                project,
                pipeline,
                result,
            } => {
                self.runs.starting = false;
                match result {
                    Ok(id) => {
                        self.runs.set_task("");
                        self.runs.new_run_open = false;
                        self.push_event(&format!("started a {pipeline} run"), None);
                        let refresh = self.refresh(&project);
                        Task::done(Msg::View(ViewMsg::OpenRun(project, id))).chain(refresh)
                    }
                    Err((true, commands)) => {
                        self.modal = Some(modal::Kind::Trust {
                            project,
                            pipeline,
                            commands,
                        });
                        Task::none()
                    }
                    Err((false, e)) => {
                        self.push_event(&format!("error: {e}"), None);
                        Task::none()
                    }
                }
            }
            RunMsg::Tail(key, lines) => {
                if self.runs.tail_key == key {
                    self.runs.tail = (key.session, lines);
                }
                Task::none()
            }
            RunMsg::OpenCreate => {
                self.runs.creating = true;
                self.runs.clear_preview();
                if self.runs.new_name.is_empty() {
                    self.runs.new_name = "parallel-audit".into();
                }
                Task::none()
            }
            RunMsg::CloseCreate => {
                self.runs.creating = false;
                Task::none()
            }
            RunMsg::SetNewName(name) => {
                self.runs.new_name = name;
                Task::none()
            }
            RunMsg::PickPreset(preset) => {
                self.runs.new_preset = preset;
                Task::none()
            }
            RunMsg::CreatePipeline { project } => {
                let raw = self.runs.new_name.trim().trim_end_matches(".toml");
                let slug: String = raw
                    .chars()
                    .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
                    .collect();
                if slug.is_empty() {
                    self.push_event("pipeline name must match [a-z0-9-]+", None);
                    return Task::none();
                }
                let content = self.runs.new_preset.to_toml(&slug);
                let file_path = toml_path(&project.path, &slug);
                let d = Daemon::for_node(&project.node);
                self.runs.creating = false;
                self.runs.pipeline = Some(slug.clone());
                self.runs.clear_preview();
                let refresh = self.refresh(&project);
                let msg = format!("created pipeline {slug}.toml");
                perform(
                    move || {
                        d.with_conn(|c| c.write_file(&file_path, content.as_bytes(), None))
                            .map(|_| msg)
                    },
                    |r| done(r, None),
                )
                .chain(refresh)
            }
            RunMsg::PickPreviewStep(project, idx) => {
                self.runs.clear_preview();
                self.runs.preview_sel = idx;
                self.load_step_edit(&project);
                Task::none()
            }
            RunMsg::EditStep(draft) => {
                if let Some(e) = &mut self.runs.edit {
                    e.draft = draft;
                    e.error.clear();
                }
                Task::none()
            }
            RunMsg::SaveStep => self.save_step(),
            RunMsg::StepSaved {
                project,
                pipeline,
                sent,
                result,
            } => {
                let edit = (self.runs.edit.as_mut())
                    .filter(|e| e.of(&project, &pipeline) && e.base.id == sent.id);
                match result {
                    Ok(SavedStep { spec, mtime_ms }) => {
                        if let Some(e) = edit {
                            e.saving = false;
                            e.mtime_ms = mtime_ms;
                            let i = spec.steps.iter().position(|s| s.id == sent.id);
                            if let Some(now) = i.and_then(|i| StepDraft::of(&spec, i)) {
                                // what was typed while the save ran stays
                                if e.draft == sent {
                                    e.draft = now.clone();
                                }
                                e.base = now;
                            }
                        }
                        if let Some(p) = self.states.get_mut(&project) {
                            if let Some((_, slot)) =
                                p.pipelines.iter_mut().find(|(n, _)| *n == pipeline)
                            {
                                *slot = Ok(*spec);
                            }
                            match mtime_ms {
                                Some(t) => p.pipeline_mtimes.insert(pipeline.clone(), t),
                                None => p.pipeline_mtimes.remove(&pipeline),
                            };
                        }
                        self.runs.preview_issues = self.preview_issues(&project);
                        self.push_event(&format!("saved {} in {pipeline}.toml", sent.id), None);
                        self.refresh(&project)
                    }
                    Err(why) => {
                        match edit {
                            Some(e) => (e.saving, e.error) = (false, why),
                            None => self.push_event(&format!("error: {why}"), None),
                        }
                        // the file may have changed: picking the step again reads the new one
                        self.refresh(&project)
                    }
                }
            }
            RunMsg::Replay {
                project,
                run,
                step,
                feedback,
            } => {
                let d = Daemon::for_node(&project.node);
                let (path, id) = (project.path.clone(), run.clone());
                perform(
                    move || {
                        d.with_conn(|c| c.run_replay(&path, &id, step, &feedback))
                            .map_err(|e| format!("{e:#}"))
                    },
                    move |result| {
                        Msg::Run(RunMsg::Replayed {
                            project,
                            run,
                            result,
                        })
                    },
                )
            }
            RunMsg::Replayed {
                project,
                run,
                result,
            } => {
                if let Err(e) = result {
                    self.push_event(&format!("error: {e}"), None);
                    return Task::none();
                }
                self.runs.sel = None;
                // the next pass numbers its findings anew
                self.runs.dismissed_findings.retain(|(id, _)| *id != run);
                self.push_event(&format!("replaying run {run}"), None);
                self.refresh(&project)
            }
            RunMsg::SetFindingsFilter(f) => {
                self.runs.findings_filter = f;
                Task::none()
            }
            RunMsg::ToggleDismissFinding(run_id, idx) => {
                let key = (run_id, idx);
                if !self.runs.dismissed_findings.remove(&key) {
                    self.runs.dismissed_findings.insert(key);
                }
                Task::none()
            }
        }
    }

    /// The pipeline the tab shows for `project`, if its TOML parses.
    fn preview_spec(&self, project: &ProjectKey) -> Option<(&ProjectState, &str, &Pipeline)> {
        let p = self.states.get(project)?;
        let name = self.runs.shown(p)?;
        let (_, spec) = p.pipelines.iter().find(|(n, _)| n == name)?;
        Some((p, name, spec.as_ref().ok()?))
    }

    /// Fills the Step Inspector for `preview_sel`: its fields and the preflight diagnostics.
    fn load_step_edit(&mut self, project: &ProjectKey) {
        self.runs.edit = self.runs.preview_sel.and_then(|i| {
            let (p, name, spec) = self.preview_spec(project)?;
            let base = StepDraft::of(spec, i)?;
            Some(StepEdit {
                project: project.clone(),
                pipeline: name.to_owned(),
                mtime_ms: p.pipeline_mtimes.get(name).copied(),
                draft: base.clone(),
                base,
                saving: false,
                error: String::new(),
            })
        });
        self.runs.preview_issues = self.preview_issues(project);
    }

    /// Preflight diagnostics of the picked step using cached `node_configs` (never blocks UI thread).
    fn preview_issues(&self, project: &ProjectKey) -> Vec<String> {
        let shown = self.runs.preview_sel.zip(self.preview_spec(project));
        let Some((i, (p, _, spec))) = shown else {
            return Vec::new();
        };
        let Some(step) = spec.steps.get(i) else {
            return Vec::new();
        };
        let profiles = known_profiles(p);
        let clients = match self.fl.node_configs.get(&project.node) {
            Some(crate::app::NodeConfigStatus::Loaded(cfg)) => Some(cfg.clients.as_slice()),
            _ => None,
        };
        protoagent_core::pipeline::preflight::check_pipeline_with(
            spec,
            &p.roles,
            &profiles,
            |bin| {
                clients
                    .and_then(|list| {
                        list.iter()
                            .find(|c| {
                                c.binary_path
                                    .as_deref()
                                    .and_then(|path| std::path::Path::new(path).file_name())
                                    .and_then(|n| n.to_str())
                                    == Some(bin)
                                    || c.id == bin
                            })
                            .map(|c| c.installed)
                    })
                    .unwrap_or_else(|| {
                        if project.node.is_local() {
                            protoagent_sys::find_in_path(bin).is_some()
                        } else {
                            true
                        }
                    })
            },
            |bin| {
                clients.and_then(|list| {
                    list.iter()
                        .find(|c| {
                            c.binary_path
                                .as_deref()
                                .and_then(|path| std::path::Path::new(path).file_name())
                                .and_then(|n| n.to_str())
                                == Some(bin)
                                || c.id == bin
                        })
                        .and_then(|c| c.version.clone())
                })
            },
            |var| std::env::var_os(var).is_some_and(|v| !v.is_empty()),
        )
        .into_iter()
        .filter(|issue| issue.step == step.id)
        .map(|issue| issue.message)
        .collect()
    }

    /// Attaches a human directly to a headless pipeline step's live `feed_pane` or opens its
    /// session in a full terminal tab.
    fn handle_run_takeover(
        &mut self,
        project: ProjectKey,
        run_id: String,
        open_terminal: bool,
    ) -> Task<Msg> {
        let Some(p) = self.states.get(&project) else {
            return Task::none();
        };
        let Some(r) = p.runs.iter().find(|r| r.id == run_id) else {
            return Task::none();
        };
        let cursor = r.cursor;
        let session_id =
            protoagent_ui_lib::pipeline_view::step_session(r, cursor).map(str::to_string);
        self.runs.sel = Some(cursor);
        if !open_terminal {
            self.runs.raw_view = false;
            self.screen = Screen::Run(project, run_id);
            return Task::none();
        }
        if let Some(sid) = session_id {
            return self.update(Msg::Session(SessionMsg::OpenTerminal {
                project: project.clone(),
                session: project.session(&sid),
            }));
        }
        Task::none()
    }

    /// Writes the inspector's changed fields into the TOML, unless it changed on the node since
    /// the inspector read it.
    fn save_step(&mut self) -> Task<Msg> {
        let Some(e) = (self.runs.edit.as_mut()).filter(|e| !e.saving && e.draft != e.base) else {
            return Task::none();
        };
        e.saving = true;
        e.error.clear();
        let (project, pipeline) = (e.project.clone(), e.pipeline.clone());
        let (base, sent, mtime_ms) = (e.base.clone(), e.draft.clone(), e.mtime_ms);
        let roles = (self.states.get(&project)).map_or_else(Vec::new, |p| p.roles.clone());
        let d = Daemon::for_node(&project.node);
        let path = toml_path(&project.path, &pipeline);
        let new = sent.clone();
        perform(
            move || {
                d.with_conn(|c| write_step(c, &path, &roles, &base, &new, mtime_ms))
                    .map_err(save_error)
            },
            move |result| {
                Msg::Run(RunMsg::StepSaved {
                    project,
                    pipeline,
                    sent,
                    result,
                })
            },
        )
    }

    /// The run on the screen with the step its panel shows.
    pub(crate) fn run_on_screen(&self) -> Option<(&ProjectState, &protoagent_core::pipeline::Run)> {
        if let Screen::Run(key, id) = &self.screen {
            let p = self.states.get(key)?;
            return Some((p, p.runs.iter().find(|r| r.id == *id)?));
        }
        if self.screen == Screen::Terminal {
            if let Some((key, id)) = self.ws.focused_key().and_then(SessionKey::run_key) {
                let p = self.states.get(&key)?;
                return Some((p, p.runs.iter().find(|r| r.id == id)?));
            }
        }
        let active_proj = self.active_project_key()?;
        if self.project_tab_of(&active_proj) == ProjectTab::Pipelines {
            if let Some(rid) = self.runs.open_run_of(&active_proj) {
                let p = self.states.get(&active_proj)?;
                return Some((p, p.runs.iter().find(|r| r.id == rid)?));
            }
        }
        None
    }

    /// The run whose step panel is up: the queue's run card over the screen, else the run
    /// screen; with the step picked there.
    fn run_shown(
        &self,
    ) -> Option<(
        &ProjectState,
        &protoagent_core::pipeline::Run,
        Option<usize>,
    )> {
        if let Overlay::Run(key, id) = &self.queue.overlay {
            let p = self.states.get(key)?;
            return Some((p, p.runs.iter().find(|r| r.id == *id)?, None));
        }
        let (p, r) = self.run_on_screen()?;
        Some((p, r, self.runs.sel))
    }

    /// Enter on the run screen: the panel's primary action.
    pub(crate) fn run_primary(&self) -> Option<Msg> {
        use protoagent_ui_lib::pipeline_view::{panel, primary, step_session, Primary};
        let (p, r) = self.run_on_screen()?;
        let (i, pan) = panel(r, self.runs.sel);
        let act = |verb| {
            Some(Msg::Run(RunMsg::Action {
                project: p.key(),
                run: r.id.clone(),
                verb,
                reason: String::new(),
            }))
        };
        match primary(r, pan, i) {
            Primary::OpenTerminal => Some(Msg::Session(SessionMsg::OpenTerminal {
                project: p.key(),
                session: p.key().session(step_session(r, i)?),
            })),
            Primary::Approve => act(RunVerb::Approve),
            Primary::Retry => act(RunVerb::Retry),
            Primary::Resume => act(RunVerb::Resume),
            Primary::None => None,
        }
    }

    /// Returns the `TermScreen` backing a pipeline step's feed: the open terminal tab if present,
    /// otherwise the run screen's transient feed preview.
    pub(crate) fn run_feed_pane(&self, session: &SessionKey) -> Option<&crate::TermScreen> {
        self.ws
            .terms
            .get(session)
            .or_else(|| self.runs.feed.as_ref().filter(|t| &t.session == session))
    }

    /// Mutable counterpart to [`Self::run_feed_pane`].
    pub(crate) fn run_feed_pane_mut(
        &mut self,
        session: &SessionKey,
    ) -> Option<&mut crate::TermScreen> {
        self.ws
            .terms
            .get_mut(session)
            .or_else(|| self.runs.feed.as_mut().filter(|t| &t.session == session))
    }

    /// Called on every tick: the last lines of the session of the step the run panel shows,
    /// or a live feed preview for headless pipeline steps.
    pub(crate) fn run_tail_poll(&mut self) -> Task<Msg> {
        use protoagent_ui_lib::pipeline_view::step_session;
        let (pk, id, attempt, info, alive) = {
            let Some((p, r, sel)) = self.run_shown() else {
                self.runs.feed = None;
                return Task::none();
            };
            let (i, _) = protoagent_ui_lib::pipeline_view::panel(r, sel);
            let id = step_session(r, i).map(str::to_string);
            let attempt = r.steps.get(i).map_or(0, |s| s.attempt);
            let info = id.as_ref().and_then(|id| p.info_of(id)).cloned();
            let alive = info.as_ref().is_some_and(|s| {
                matches!(
                    s.status,
                    protoagent_protocol::Status::Running | protoagent_protocol::Status::Restarting
                )
            });
            (p.key(), id, attempt, info, alive)
        };
        let Some(id) = id else {
            self.runs.feed = None;
            self.runs.clear_tail();
            return Task::none();
        };
        let sk = pk.session(&id);
        if self.shows_feed(&sk) {
            let kind = self
                .known_feed_spec(&sk)
                .map(|(_, k)| k)
                .unwrap_or(protoagent_core::agent::AgentKind::Claude);
            if self.ws.terms.contains_key(&sk) {
                self.runs.feed = None;
            } else if self.runs.feed.as_ref().map(|t| &t.session) != Some(&sk) {
                let t = crate::TermScreen::new(pk.clone(), sk);
                let scrollback = self.prefs.scrollback;
                let feed_buf = {
                    let mut s = t.shared.lock().unwrap();
                    s.set_scrollback(scrollback);
                    s.set_feed_view(true);
                    std::sync::Arc::clone(&s.feed)
                };
                feed_buf.lock().unwrap().set_kind(kind);
                self.runs.feed = Some(t);
            } else if let Some(t) = &self.runs.feed {
                let feed_buf = {
                    let mut s = t.shared.lock().unwrap();
                    if s.feed_view != Some(true) {
                        s.set_feed_view(true);
                    }
                    std::sync::Arc::clone(&s.feed)
                };
                feed_buf.lock().unwrap().set_kind(kind);
            }
            if !self.runs.raw_view {
                self.runs.clear_tail();
                return Task::none();
            }
        } else {
            self.runs.feed = None;
        }
        let key = TailKey::for_step(&id, attempt, info.as_ref(), alive);
        let key_changed = self.runs.tail_key != key;
        if !alive && !key_changed && !views::tail_stale(&self.runs.tail, &id, self.runs.tail_tries)
        {
            return Task::none();
        }
        let d = Daemon::for_node(&pk.node);
        if self.runs.tail.0 != id || (key_changed && !self.runs.tail_key.same_execution(&key)) {
            self.runs.tail = (id.clone(), Vec::new());
            self.runs.tail_tries = 0;
        } else if key_changed {
            self.runs.tail_tries = 0;
        }
        self.runs.tail_key = key.clone();
        self.runs.tail_tries = self.runs.tail_tries.saturating_add(1);
        perform(
            move || {
                let lines = d
                    .with_conn_retry(|c| c.screen(&id, TAIL))
                    .map(views::tail_lines)
                    // an old daemon or a session it no longer holds: no tail
                    .unwrap_or_default();
                (key, lines)
            },
            |(key, lines)| Msg::Run(RunMsg::Tail(key, lines)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::pipeline::parse;

    const FILE: &str = "name = \"p\"\n[[step]]\nid = \"code\"\nagent = \"claude\"\n";

    /// Two projects whose first pipeline has a step of the same name; the first one's is picked.
    fn picked() -> (App, ProjectKey, ProjectKey) {
        let mut app = App::default();
        let mut add = |path: &str| {
            let st = ProjectState {
                path: path.into(),
                pipelines: vec![("p".into(), Ok(parse(FILE, &[]).unwrap()))],
                pipeline_mtimes: [("p".to_string(), 10)].into(),
                ..Default::default()
            };
            let key = st.key();
            app.states.insert(key.clone(), st);
            key
        };
        let (a, b) = (add("/a"), add("/b"));
        let _ = app.handle_runs(RunMsg::PickPreviewStep(a.clone(), Some(0)));
        (app, a, b)
    }

    fn edit(app: &mut App, model: &str) -> StepDraft {
        let mut d = app
            .runs
            .edit
            .as_ref()
            .expect("a step is picked")
            .draft
            .clone();
        d.model = model.into();
        let _ = app.handle_runs(RunMsg::EditStep(d.clone()));
        d
    }

    #[test]
    fn a_saved_step_becomes_the_base_and_keeps_later_typing() {
        let (mut app, a, _) = picked();
        let sent = edit(&mut app, "opus");
        let _ = app.handle_runs(RunMsg::SaveStep);
        assert!(app.runs.edit.as_ref().unwrap().saving);
        edit(&mut app, "sonnet");
        let toml = format!("{FILE}model = \"opus\"\n");
        let _ = app.handle_runs(RunMsg::StepSaved {
            project: a.clone(),
            pipeline: "p".into(),
            sent,
            result: Ok(SavedStep {
                spec: Box::new(parse(&toml, &[]).unwrap()),
                mtime_ms: Some(20),
            }),
        });
        let e = app.runs.edit.as_ref().unwrap();
        assert!(!e.saving);
        assert_eq!(e.mtime_ms, Some(20), "the next save checks our own write");
        assert_eq!(app.states[&a].pipeline_mtimes["p"], 20);
        assert_eq!(
            (e.base.model.as_str(), e.draft.model.as_str()),
            ("opus", "sonnet")
        );
        let spec = app.states[&a].pipelines[0].1.as_ref().unwrap();
        assert_eq!(spec.steps[0].model.as_deref(), Some("opus"));
    }

    /// A node with one file, `(text, mtime)`, that refuses a write as `write_fs_file` does.
    #[allow(clippy::disallowed_methods)]
    fn node(
        file: std::sync::Arc<std::sync::Mutex<(String, i64)>>,
    ) -> protoagent_protocol::client::Connection {
        use protoagent_protocol::{
            read_json, write_json, FileChunk, FileKind, Hello, HelloAck, Request, Response,
            WireRequest, ERR_CONFLICT, PROTO_VERSION,
        };
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sock = std::env::temp_dir().join(format!("pa-step-{}-{n}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _: Hello = read_json(&mut s).unwrap();
            let ack = HelloAck {
                proto: PROTO_VERSION,
                server: "fake".into(),
                caps: None,
            };
            write_json(&mut s, &ack).unwrap();
            while let Ok::<WireRequest, _>(req) = read_json(&mut s) {
                let mut f = file.lock().unwrap();
                let mut resp = Response {
                    id: req.id,
                    ok: true,
                    ..Default::default()
                };
                match req.action {
                    Request::ReadFile { .. } => {
                        let chunk = FileChunk::new(f.0.len() as u64, f.0.as_bytes());
                        resp.data = Some(serde_json::to_value(chunk).unwrap());
                    }
                    Request::WriteFile {
                        expected_mtime_ms: Some(t),
                        ..
                    } if t != f.1 => {
                        resp.ok = false;
                        resp.code = Some(ERR_CONFLICT.into());
                    }
                    Request::WriteFile { data, .. } => {
                        let bytes = FileChunk::decode_b64(&data).unwrap();
                        *f = (String::from_utf8(bytes).unwrap(), f.1 + 1);
                        resp.data = Some(serde_json::json!({
                            "name": "p.toml", "path": "/a/p.toml", "kind": FileKind::File,
                            "size": f.0.len(), "mode": 0o644, "mtime_ms": f.1,
                            "ext": "toml", "hidden": false
                        }));
                    }
                    other => panic!("unexpected {other:?}"),
                }
                write_json(&mut s, &resp).unwrap();
            }
        });
        let c = protoagent_protocol::client::Connection::connect_to(&sock).unwrap();
        let _ = std::fs::remove_file(&sock);
        c
    }

    #[test]
    fn a_step_is_not_saved_over_a_file_changed_since_it_was_picked() {
        let (mut app, _, _) = picked();
        let new = edit(&mut app, "opus");
        let e = app.runs.edit.as_ref().unwrap();
        assert_eq!(
            e.mtime_ms,
            Some(10),
            "from the snapshot the draft came from"
        );
        let file = std::sync::Arc::new(std::sync::Mutex::new((FILE.to_string(), 10)));
        let mut c = node(file.clone());
        let mut save = |t| write_step(&mut c, "/a/p.toml", &[], &e.base, &new, t);

        // unchanged: written, and the answer's time lets the next save through
        let saved = save(e.mtime_ms).unwrap();
        assert_eq!(saved.spec.steps[0].model.as_deref(), Some("opus"));
        assert_eq!(saved.mtime_ms, Some(11));
        assert!(file.lock().unwrap().0.contains("model = \"opus\""));
        save(saved.mtime_ms).unwrap();

        // someone else wrote it: refused, their text stays
        let theirs = format!("# theirs\n{FILE}");
        *file.lock().unwrap() = (theirs.clone(), 50);
        let err = save(Some(12)).unwrap_err();
        assert!(protoagent_protocol::is_conflict(&err), "{err:#}");
        assert_eq!(*file.lock().unwrap(), (theirs, 50));
        assert!(save_error(err).contains("changed on disk"));
    }

    #[test]
    fn a_refused_save_keeps_the_draft_and_says_why() {
        let (mut app, a, b) = picked();
        let sent = edit(&mut app, "opus");
        let _ = app.handle_runs(RunMsg::SaveStep);
        let answer = |project: &ProjectKey| RunMsg::StepSaved {
            project: project.clone(),
            pipeline: "p".into(),
            sent: sent.clone(),
            result: Err("no".into()),
        };
        let _ = app.handle_runs(answer(&b));
        assert!(
            app.runs.edit.as_ref().unwrap().saving,
            "another project's answer"
        );
        let _ = app.handle_runs(answer(&a));
        let e = app.runs.edit.as_ref().unwrap();
        assert_eq!((e.saving, e.error.as_str(), &e.draft), (false, "no", &sent));
        assert!(!e.of(&b, "p"), "the other project does not show this draft");
        let _ = app.handle_runs(RunMsg::Select("p".into()));
        assert!(app.runs.edit.is_none());
    }

    #[test]
    fn a_replay_forgets_the_dismissed_findings_of_its_run() {
        let (mut app, a, _) = picked();
        app.runs.sel = Some(1);
        for run in ["r1", "r2"] {
            let _ = app.handle_runs(RunMsg::ToggleDismissFinding(run.into(), 0));
        }
        let answer = |result| RunMsg::Replayed {
            project: a.clone(),
            run: "r1".into(),
            result,
        };
        let _ = app.handle_runs(answer(Err("busy".into())));
        assert_eq!(app.runs.dismissed_findings.len(), 2, "nothing was replayed");
        let _ = app.handle_runs(answer(Ok(())));
        assert_eq!(app.runs.sel, None);
        let left: Vec<_> = app.runs.dismissed_findings.iter().collect();
        assert_eq!(left, [&("r2".to_string(), 0)]);
    }

    #[test]
    fn summary_markdown_formats_state_steps_retries_and_cost() {
        use protoagent_core::pipeline::{HistoryItem, Run, RunState, StepSpend, StepState};
        let mut run: Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        run.id = "16cdfcd5".into();
        run.state = RunState::Aborted;
        run.steps[0].attempt = 2;
        run.steps[0].spend = StepSpend {
            cost_usd: 1.25,
            input: 1000,
            output: 200,
            seen_usd: 1.25,
        };
        run.steps[4].state = StepState::Failed {
            assignment: None,
            reason: "exit code 128".into(),
        };
        run.history.push(HistoryItem {
            at: "2026-11-05T10:30:00Z".into(),
            step: "plan".into(),
            attempt: 2,
            event: "returned".into(),
            detail: "test".into(),
            spent: Default::default(),
        });

        let md = build_summary_md(&run, &SummaryContext::default());
        assert!(md.contains("- State: `aborted`"));
        assert!(md.contains("- Cost: `$1.2500`"));
        assert!(md.contains("- `plan` (3 attempts) — `$1.2500`"));
        assert!(md.contains("- `test` failed: exit code 128"));
        assert!(md.contains("- Returned to `plan` from `test`"));
    }

    #[test]
    fn summary_markdown_shows_two_attempts_and_tokens_without_cost() {
        use protoagent_core::pipeline::{Run, StepSpend};
        let mut run: Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        run.steps[0].attempt = 1;
        run.steps[0].spend = StepSpend {
            cost_usd: 0.0,
            input: 18_622_165,
            output: 140_069,
            seen_usd: 0.0,
        };
        let md = build_summary_md(&run, &SummaryContext::default());
        assert!(md.contains("- `plan` (2 attempts) — 18.6M in / 140.1k out"));
    }

    #[test]
    fn summary_markdown_includes_pr_diff_and_handoff_context() {
        let run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        let ctx = SummaryContext {
            pr: Some(PrSummary {
                number: 885,
                title: "Pipeline Studio follow-ups".into(),
                url: "https://github.com/org/repo/pull/885".into(),
                state: "open".into(),
            }),
            pr_url: None,
            diff_stat: Some("4 files changed, 80 insertions(+), 10 deletions(-)".into()),
            changed_files: vec!["crates/ui/src/app/runs.rs".into()],
            extra_files: 3,
            handoff_excerpt: Some("- Added PR info to summary".into()),
            artifacts: vec![
                "handoff-audit.md".into(),
                "handoff-implement.md".into(),
                "task.md".into(),
            ],
        };
        let md = build_summary_md(&run, &ctx);
        assert!(md.contains("## Pull Request"));
        assert!(md.contains(
            "#885 Pipeline Studio follow-ups (open) — https://github.com/org/repo/pull/885"
        ));
        assert!(md.contains("## What changed"));
        assert!(md.contains("- Added PR info to summary"));
        assert!(md.contains("## Changes"));
        assert!(md.contains("4 files changed, 80 insertions(+), 10 deletions(-)"));
        assert!(md.contains("- `crates/ui/src/app/runs.rs`"));
        assert!(md.contains("- ... and 3 more"));
        assert!(md.contains("## Artifacts"));
        assert!(md.contains("- `handoff-audit.md`"));
        assert!(md.contains("- `handoff-implement.md`"));
        assert!(md.contains("- `task.md`"));
        assert!(md.contains("## Run details"));

        let idx_pr = md.find("## Pull Request").expect("pr section");
        let idx_what = md.find("## What changed").expect("what changed section");
        let idx_changes = md.find("## Changes").expect("changes section");
        let idx_artifacts = md.find("## Artifacts").expect("artifacts section");
        let idx_details = md.find("## Run details").expect("run details section");
        let idx_steps = md
            .find("## Completed steps")
            .expect("completed steps section");
        assert!(idx_pr < idx_what);
        assert!(idx_what < idx_changes);
        assert!(idx_changes < idx_artifacts);
        assert!(idx_artifacts < idx_details);
        assert!(idx_details < idx_steps);
    }

    #[test]
    fn summary_markdown_renders_pr_url_fallback() {
        let run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        let ctx = SummaryContext {
            pr: None,
            pr_url: Some("https://github.com/org/repo/pull/912".into()),
            ..SummaryContext::default()
        };
        let md = build_summary_md(&run, &ctx);
        assert!(md.contains("## Pull Request\n- https://github.com/org/repo/pull/912\n"));
        assert!(md.find("## Pull Request").unwrap() < md.find("## Run details").unwrap());
    }

    #[test]
    fn extract_pr_url_parses_and_trims_punctuation() {
        assert_eq!(
            extract_pr_url(
                "Docs: https://example.com/docs and PR (https://github.com/org/repo/pull/42)."
            )
            .as_deref(),
            Some("https://github.com/org/repo/pull/42")
        );
        assert_eq!(
            extract_pr_url("See [MR](https://gitlab.com/org/repo/-/merge_requests/17), done.")
                .as_deref(),
            Some("https://gitlab.com/org/repo/-/merge_requests/17")
        );
        assert_eq!(
            extract_pr_url("Open https://github.com/org/repo/pull/new/branch"),
            None
        );
        assert_eq!(
            extract_pr_url("No PR link here: https://github.com/org/repo/issues/5"),
            None
        );
    }

    #[test]
    fn collect_run_artifacts_filters_internal_and_hidden_files() {
        let dir = std::env::temp_dir().join(format!(
            "protoagent-summary-artifacts-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        for name in [
            "summary.md",
            "run.json",
            ".hidden",
            "task.md",
            "handoff-implement.md",
            "handoff-audit.md",
            "retro.md",
        ] {
            std::fs::write(dir.join(name), "ok").unwrap();
        }
        let dir_str = dir.to_str().unwrap();
        let artifacts = collect_run_artifacts(dir_str);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            artifacts,
            vec![
                "handoff-audit.md",
                "handoff-implement.md",
                "retro.md",
                "task.md",
            ]
        );
    }

    #[test]
    fn summary_written_updates_run_files_and_retro_error_clears_flag() {
        let (mut app, a, _) = picked();
        let _ = app.handle_runs(RunMsg::SummaryWritten {
            project: a.clone(),
            run: "r1".into(),
            result: Ok("# Run `r1`".into()),
        });
        assert_eq!(app.states[&a].run_files["r1"].summary, "# Run `r1`");

        app.runs.retro_generating.insert("r1".into(), None);
        let _ = app.handle_runs(RunMsg::RetroStarted {
            project: a.clone(),
            run: "r1".into(),
            result: Ok("s-retro".into()),
        });
        assert_eq!(
            app.runs
                .retro_generating
                .get("r1")
                .and_then(Option::as_deref),
            Some("s-retro")
        );

        let _ = app.handle_runs(RunMsg::RetroStarted {
            project: a,
            run: "r1".into(),
            result: Err("boom".into()),
        });
        assert!(!app.runs.retro_generating.contains_key("r1"));
    }

    #[test]
    fn collect_summary_context_skips_non_local_nodes() {
        let run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        let ctx = collect_summary_context(&run, "/tmp", false);
        assert_eq!(ctx, SummaryContext::default());
    }

    #[test]
    fn extract_handoff_excerpt_prefers_what_changed_section() {
        let text = "# Handoff\n\nIntro\n\n## What changed\n\n- One\n- Two\n\n## Verified\n- Ok\n";
        assert_eq!(
            extract_handoff_excerpt(text).as_deref(),
            Some("- One\n- Two")
        );
    }

    #[test]
    fn over_tab_and_run_filter_default_cleanly() {
        assert_eq!(OverTab::default(), OverTab::Summary);
        assert_eq!(RunFilter::default(), RunFilter::All);
    }

    #[test]
    fn retro_agent_prefers_first_run_agent_then_fallback() {
        let run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        assert_eq!(retro_agent(&run, "opencode"), "claude");
        let mut no_agent = run;
        no_agent.pipeline.steps.clear();
        assert_eq!(retro_agent(&no_agent, "opencode"), "opencode");
        assert_eq!(retro_agent(&no_agent, ""), "claude");
    }

    #[test]
    fn retro_args_grants_run_dir_to_claude_only() {
        let mut run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        let sources = [
            "/tmp/run/task.md".to_string(),
            "/home/user/.protoagent/logs/a-plan.log".into(),
            "/home/user/.claude/projects/-w/s1.jsonl".into(),
        ];

        assert_eq!(
            retro_args("claude", &run, "/tmp/run", &sources),
            vec![
                "--permission-mode",
                "auto",
                "--add-dir",
                "/tmp/run",
                "--add-dir",
                "/home/user/proj/.protoagent/worktrees/pa-add-json-flag",
                "--allowedTools",
                "Read(//home/user/.protoagent/logs/a-plan.log)",
                "--allowedTools",
                "Read(//home/user/.claude/projects/-w/s1.jsonl)",
            ]
        );

        // Remote node: no local Read rules.
        assert_eq!(
            retro_args("claude", &run, "/tmp/run", &[]),
            vec![
                "--permission-mode",
                "auto",
                "--add-dir",
                "/tmp/run",
                "--add-dir",
                "/home/user/proj/.protoagent/worktrees/pa-add-json-flag",
            ]
        );

        // Empty or workdir-equal worktree is not passed as a redundant --add-dir.
        run.worktree.clear();
        assert_eq!(
            retro_args("claude", &run, "/tmp/run", &[]),
            vec!["--permission-mode", "auto", "--add-dir", "/tmp/run"]
        );
        run.worktree = run.workdir.clone();
        assert_eq!(
            retro_args("claude", &run, "/tmp/run", &[]),
            vec!["--permission-mode", "auto", "--add-dir", "/tmp/run"]
        );

        assert!(retro_args("opencode", &run, "/tmp/run", &sources).is_empty());
    }

    #[test]
    fn retro_runs_claude_in_auto_mode_and_sets_no_mode_for_others() {
        let run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        let args = retro_args("claude", &run, "/tmp/run", &[]);
        assert_eq!(args[..2], ["--permission-mode", "auto"]);
        for agent in ["agy", "codex", "opencode"] {
            let args = retro_args(agent, &run, "/tmp/run", &[]);
            assert!(
                !args.iter().any(|a| a == "--permission-mode" || a == "auto"),
                "{agent}: {args:?}"
            );
        }
    }

    #[test]
    fn retro_reads_the_runs_files_and_sessions() {
        let mut run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        // a duplicate and an earlier session
        run.steps[0].prev_assignment = Some("a-prev".into());
        run.steps[2].prev_assignment = Some("a-plan".into());
        let home = std::env::temp_dir().join(format!("pa-retro-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let dir = home.join("run");
        let logs = protoagent_core::paths::logs_dir(&home);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        for f in [
            "task.md",
            "handoff-code.md",
            "feedback-code-1.md",
            "run.json",
            "unverified-gate.txt",
        ] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        std::fs::write(dir.join("retro.md"), "old").unwrap();
        std::fs::write(dir.join("in.log"), "x").unwrap();
        for f in ["a-plan.log", "a-prev.log", "other-run.log"] {
            std::fs::write(logs.join(f), "x").unwrap();
        }
        let dir_s = dir.to_string_lossy().into_owned();
        let sources = retro_sources(&run, &dir_s, &home);
        let at = |d: &Path, f: &str| d.join(f).to_string_lossy().into_owned();
        assert_eq!(
            sources,
            [
                at(&dir, "feedback-code-1.md"),
                at(&dir, "handoff-code.md"),
                at(&dir, "run.json"),
                at(&dir, "task.md"),
                at(&dir, "unverified-gate.txt"),
                at(&logs, "a-plan.log"),
                at(&logs, "a-prev.log"),
            ]
        );
        let prompt = retro_prompt(&run, &dir_s, &sources);
        assert!(
            sources.iter().all(|p| prompt.contains(p.as_str())),
            "{prompt}"
        );
        // a remote node: nothing is listed from here
        let fallback = retro_prompt(&run, &dir_s, &[]);
        assert!(fallback.contains("run.json"));
        assert!(fallback.contains("unverified-*.txt"));
        assert!(fallback.contains("handoff-*.md"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn pick_and_over_tab_stay_in_sync() {
        let mut app = App::default();
        let _ = app.handle_runs(RunMsg::Pick(Some(2)));
        assert_eq!(app.runs.sel, Some(2));
        assert_eq!(app.runs.over_tab, OverTab::Step);

        let _ = app.handle_runs(RunMsg::Pick(None));
        assert_eq!(app.runs.sel, None);
        assert_eq!(app.runs.over_tab, OverTab::Summary);

        let _ = app.handle_runs(RunMsg::Pick(Some(1)));
        let _ = app.handle_runs(RunMsg::OverTab(OverTab::Summary));
        assert_eq!(app.runs.sel, None);
        assert_eq!(app.runs.over_tab, OverTab::Summary);
    }

    #[test]
    fn toggle_new_run_prefills_and_toggles() {
        let mut app = App::default();
        assert!(!app.runs.new_run_open);

        let _ = app.handle_runs(RunMsg::ToggleNewRun {
            prefill: Some("Fix flaky test".into()),
        });
        assert!(app.runs.new_run_open);
        assert_eq!(app.runs.task_editor.text().trim(), "Fix flaky test");

        let _ = app.handle_runs(RunMsg::ToggleNewRun { prefill: None });
        assert!(!app.runs.new_run_open);
    }

    #[test]
    fn doc_loaded_ignores_stale_path() {
        let mut app = App::default();
        app.runs.doc_open = Some(("b.md".into(), "/tmp/b.md".into()));
        app.runs.doc_body = None;

        let _ = app.handle_runs(RunMsg::DocLoaded {
            path: "/tmp/a.md".into(),
            result: Ok("stale".into()),
        });
        assert!(app.runs.doc_body.is_none());

        let _ = app.handle_runs(RunMsg::DocLoaded {
            path: "/tmp/b.md".into(),
            result: Ok("fresh".into()),
        });
        assert_eq!(app.runs.doc_body.as_ref(), Some(&Ok("fresh".into())));
    }

    #[test]
    fn decode_doc_bytes_truncates_over_limit() {
        assert_eq!(decode_doc_bytes(b"hello"), "hello");
        let big = vec![b'a'; (MAX_INLINE_DOC_BYTES + 10) as usize];
        let out = decode_doc_bytes(&big);
        assert!(out.starts_with("aaaa"));
        assert!(out.ends_with("… (truncated at 64 KB)"));
    }

    #[test]
    fn run_tail_poll_manages_headless_feed_preview() {
        use protoagent_core::pipeline::{Run, StepState};
        use protoagent_core::store::Assignment;

        let mut app = App::default();
        let mut run: Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        run.id = "r1".into();
        run.cursor = 0;
        run.steps[0].state = StepState::Running {
            assignment: "step-headless".into(),
            since: "2026-11-05T10:00:00Z".into(),
        };

        let headless = Assignment {
            id: "step-headless".into(),
            agent: "claude".into(),
            headless: true,
            ..Default::default()
        };
        let pty = Assignment {
            id: "step-pty".into(),
            agent: "claude".into(),
            headless: false,
            ..Default::default()
        };

        let st = ProjectState {
            path: "/proj".into(),
            assignments: vec![headless, pty],
            runs: vec![run],
            ..Default::default()
        };
        let pk = st.key();
        app.states.insert(pk.clone(), st);
        app.screen = Screen::Run(pk.clone(), "r1".into());
        app.runs.tail = ("old".into(), vec![("line".into(), false)]);

        // Headless step in Feed mode populates `runs.feed` and clears `runs.tail`.
        let _ = app.run_tail_poll();
        let sk_headless = pk.session("step-headless");
        assert_eq!(
            app.runs.feed.as_ref().map(|t| &t.session),
            Some(&sk_headless)
        );
        assert!(app.runs.tail.0.is_empty() && app.runs.tail.1.is_empty());
        assert_eq!(
            app.runs
                .feed
                .as_ref()
                .expect("feed preview initialized")
                .shared
                .lock()
                .unwrap()
                .feed_view,
            Some(true)
        );

        // Switching to a non-headless step clears `runs.feed`.
        app.states.get_mut(&pk).expect("project exists").runs[0].steps[0].state =
            StepState::Running {
                assignment: "step-pty".into(),
                since: "2026-11-05T10:00:00Z".into(),
            };
        let _ = app.run_tail_poll();
        assert!(app.runs.feed.is_none());

        // Leaving the run screen clears `runs.feed`.
        app.states.get_mut(&pk).expect("project exists").runs[0].steps[0].state =
            StepState::Running {
                assignment: "step-headless".into(),
                since: "2026-11-05T10:00:00Z".into(),
            };
        let _ = app.run_tail_poll();
        assert!(app.runs.feed.is_some());
        app.screen = Screen::Project(pk);
        let _ = app.run_tail_poll();
        assert!(app.runs.feed.is_none());
    }

    #[test]
    fn run_tail_poll_refetches_after_exit_and_drops_stale_inflight_tail() {
        use protoagent_core::pipeline::{Run, RunState, StepState};
        use protoagent_protocol::{ScreenLine, Segment, SessionInfo, Status};

        let mut app = App::default();
        let mut run: Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-step-failed.json"
        ))
        .expect("run-step-failed.json parses");
        run.id = "249cf6aa".into();
        run.state = RunState::Running;
        let idx = run.cursor;
        run.steps[idx].attempt = 2;
        run.steps[idx].state = StepState::Running {
            assignment: "c76afb19".into(),
            since: "2026-12-30T18:00:00Z".into(),
        };

        let live_info = SessionInfo {
            id: "inst-2".into(),
            name: "c76afb19".into(),
            status: Status::Running,
            started_at: "2026-12-30T18:00:00Z".into(),
            ..Default::default()
        };
        let mut st = ProjectState {
            path: "/proj".into(),
            runs: vec![run],
            ..Default::default()
        };
        st.set_sessions(&std::sync::Arc::new(vec![live_info.clone()]));
        let pk = st.key();
        app.states.insert(pk.clone(), st);
        app.screen = Screen::Run(pk.clone(), "249cf6aa".into());

        // Mid-run poll captures only the first line of the retry.
        let _ = app.run_tail_poll();
        let live_key = TailKey::for_step("c76afb19", 2, Some(&live_info), true);
        assert_eq!(app.runs.tail_key, live_key);
        let _ = app.handle_runs(RunMsg::Tail(
            live_key.clone(),
            vec![("== arch-check ==".into(), false)],
        ));
        assert_eq!(app.runs.tail.1, vec![("== arch-check ==".into(), false)]);

        // Gate fails after printing arch-check OK and a fmt diff.
        let failed_info = SessionInfo {
            status: Status::Failed,
            exit_code: 1,
            finished_at: "2026-12-30T18:00:05Z".into(),
            ..live_info
        };
        let st = app.states.get_mut(&pk).expect("project exists");
        st.runs[0].state = RunState::Paused;
        st.runs[0].steps[idx].state = StepState::Failed {
            assignment: Some("c76afb19".into()),
            reason: "exit 1".into(),
        };
        st.set_sessions(&std::sync::Arc::new(vec![failed_info.clone()]));

        // Transition from alive -> failed must invalidate the cached mid-run tail and re-poll.
        let _ = app.run_tail_poll();
        let done_key = TailKey::for_step("c76afb19", 2, Some(&failed_info), false);
        assert_eq!(app.runs.tail_key, done_key);
        assert_eq!(app.runs.tail_tries, 1);

        // Late response from the mid-run poll must be ignored.
        let _ = app.handle_runs(RunMsg::Tail(
            live_key,
            vec![("== arch-check ==".into(), false)],
        ));

        // Simulate the daemon's post-exit tail for a multi-section gate log where arch-check
        // succeeded and fmt failed.
        let row = |text: &str| -> ScreenLine {
            vec![Segment {
                text: text.into(),
                ..Default::default()
            }]
        };
        let screen = vec![
            row("== arch-check =="),
            row("arch-check: passed (5 checks)"),
            row("== fmt =="),
            row("Diff in /repo/crates/daemon/src/driver_runtime.rs:535:"),
            row("-    let a = 1;"),
            row("+    let a=1;"),
            row(""),
        ];
        let fmt_tail = views::tail_lines(screen);
        let _ = app.handle_runs(RunMsg::Tail(done_key, fmt_tail));
        assert_eq!(app.runs.tail.0, "c76afb19");
        let rendered: Vec<&str> = app.runs.tail.1.iter().map(|(s, _)| s.as_str()).collect();
        assert!(rendered.contains(&"== fmt =="), "{rendered:?}");
        assert!(
            rendered
                .iter()
                .any(|l| l.contains("Diff in /repo/crates/daemon/src/driver_runtime.rs:535:")),
            "{rendered:?}"
        );

        // Once the final tail is populated, subsequent ticks must stop polling.
        let _ = app.run_tail_poll();
        assert_eq!(app.runs.tail_tries, 1);
    }

    #[test]
    fn run_tail_poll_clears_previous_attempt_on_fast_retry_failure() {
        use protoagent_core::pipeline::{Run, RunState, StepState};
        use protoagent_protocol::{SessionInfo, Status};

        let mut app = App::default();
        let mut run: Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-step-failed.json"
        ))
        .expect("run-step-failed.json parses");
        run.id = "249cf6aa".into();
        run.state = RunState::Paused;
        let idx = run.cursor;
        run.steps[idx].attempt = 1;
        run.steps[idx].state = StepState::Failed {
            assignment: Some("c76afb19".into()),
            reason: "exit 1".into(),
        };

        let attempt1 = SessionInfo {
            id: "inst-1".into(),
            name: "c76afb19".into(),
            status: Status::Failed,
            started_at: "2026-12-30T17:59:00Z".into(),
            finished_at: "2026-12-30T17:59:10Z".into(),
            ..Default::default()
        };
        let mut st = ProjectState {
            path: "/proj".into(),
            runs: vec![run],
            ..Default::default()
        };
        st.set_sessions(&std::sync::Arc::new(vec![attempt1.clone()]));
        let pk = st.key();
        app.states.insert(pk.clone(), st);
        app.screen = Screen::Run(pk.clone(), "249cf6aa".into());

        let _ = app.run_tail_poll();
        let key1 = TailKey::for_step("c76afb19", 1, Some(&attempt1), false);
        let _ = app.handle_runs(RunMsg::Tail(key1, vec![("== gate ok ==".into(), false)]));
        assert_eq!(app.runs.tail.1, vec![("== gate ok ==".into(), false)]);

        // Retry finishes before any tick observes Status::Running.
        let attempt2 = SessionInfo {
            id: "inst-2".into(),
            name: "c76afb19".into(),
            status: Status::Failed,
            started_at: "2026-12-30T18:00:00Z".into(),
            finished_at: "2026-12-30T18:00:02Z".into(),
            ..Default::default()
        };
        let st = app.states.get_mut(&pk).expect("project exists");
        st.runs[0].steps[idx].attempt = 2;
        st.set_sessions(&std::sync::Arc::new(vec![attempt2.clone()]));

        let _ = app.run_tail_poll();
        let key2 = TailKey::for_step("c76afb19", 2, Some(&attempt2), false);
        assert_eq!(app.runs.tail_key, key2);
        assert_eq!(app.runs.tail_tries, 1);
        assert!(app.runs.tail.1.is_empty(), "previous attempt tail cleared");
    }

    #[test]
    fn runs_takeover_attaches_live_feed_or_opens_terminal() {
        let mut app = App::default();
        let mut run: protoagent_core::pipeline::Run = serde_json::from_str(include_str!(
            "../../../core/tests/fixtures/pipeline/run-running.json"
        ))
        .expect("run-running.json parses");
        run.id = "takeover-1".into();
        let cursor = run.cursor;
        let st = ProjectState {
            path: "/proj".into(),
            runs: vec![run],
            ..Default::default()
        };
        let pk = st.key();
        app.states.insert(pk.clone(), st);
        app.runs.raw_view = true;

        let _ = app.handle_runs(RunMsg::Takeover {
            project: pk.clone(),
            run: "takeover-1".into(),
            open_terminal: false,
        });
        assert!(!app.runs.raw_view);
        assert_eq!(app.runs.sel, Some(cursor));
        assert_eq!(app.screen, Screen::Run(pk.clone(), "takeover-1".into()));

        // Missing run is a safe no-op.
        let _ = app.handle_runs(RunMsg::Takeover {
            project: pk,
            run: "does-not-exist".into(),
            open_terminal: true,
        });
    }
}
