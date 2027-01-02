use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use protoagent_core::store::{project_exists, project_init};
use protoagent_protocol::client::Connection;
use std::path::Path;

#[derive(Parser)]
#[command(
    name = "protoagent",
    version = protoagent_protocol::VERSION,
    about = "agentic development session manager"
)]
struct Cli {
    /// talk to the daemon of this node (`protoagent node ls`) through its SSH tunnel
    #[arg(long, global = true)]
    node: Option<String>,
    /// project folder for commands that name an assignment (default: the current one); with
    /// `--node`, a path on the node
    #[arg(long, global = true)]
    workdir: Option<String>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// initialize a project in the current directory
    Init {
        #[arg(short = 'n', long)]
        name: Option<String>,
        #[arg(short = 'd', long)]
        description: Option<String>,
    },
    /// create an assignment and start an agent
    New {
        #[arg(short = 'a', long, default_value = "claude")]
        agent: String,
        #[arg(short = 'n', long)]
        name: Option<String>,
        #[arg(short = 'd', long)]
        dir: Option<String>,
        #[arg(long)]
        no_attach: bool,
        /// run the agent in a new git worktree on branch pa/<name>
        #[arg(long)]
        worktree: bool,
        /// start from a role of the project (id or name): its agent, args, prompt and worktree
        #[arg(long, conflicts_with_all = ["agent", "worktree"])]
        role: Option<String>,
    },
    /// open an assignment (ensure + attach)
    Open {
        name: String,
        #[arg(long)]
        no_attach: bool,
    },
    /// attach to live session output (raw mode)
    Attach { name: String },
    /// list assignments
    Ls {
        #[arg(short = 'a', long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// remove an assignment
    Rm { name: String },
    /// bind agent session id manually
    SetId { name: String, session_id: String },
    /// print agent session id
    Id { name: String },
    /// stream session output (without raw mode)
    Log { name: String },
    /// send a structured prompt to a headless ACP/RPC session
    Prompt { name: String, text: String },
    /// inspect daemon status and redacted ACP/RPC wire diagnostics (`*.wire.jsonl`)
    Doctor {
        /// Optional session id/name to dump only its `<session>.wire.jsonl`
        session: Option<String>,
        /// Output diagnostics as JSON
        #[arg(long)]
        json: bool,
    },
    /// send a signal to the session process group
    Signal {
        name: String,
        #[arg(default_value_t = 15)]
        sig: i32,
    },
    /// report from an agent hook that its session waits for the user (or no longer does);
    /// the session comes from PROTOAGENT_SESSION, a Claude hook's JSON from stdin.
    /// Always exits 0: a hook must never break the agent.
    Notify {
        #[arg(long, default_value = "wait", value_parser = ["wait", "stop", "clear"])]
        kind: String,
        message: Option<String>,
    },
    /// an agent hook's JSON from stdin, forwarded to the daemon as is; the session comes from
    /// PROTOAGENT_SESSION. Always exits 0: a hook must never break the agent.
    /// Internal: report a hook event from an agent (Claude stdin JSON or Codex notify arg).
    Hook {
        /// Optional JSON payload passed as a CLI argument (Codex `notify`).
        payload: Option<String>,
    },
    /// inspect supported PTY HookAdapters and render fail-safe native hook configs
    Hooks {
        #[command(subcommand)]
        cmd: HooksCmd,
    },
    /// `halt on` stops every session of the daemon and blocks all starts until `halt off`;
    /// without an argument prints whether work is halted
    Halt {
        #[arg(value_parser = ["on", "off"])]
        to: Option<String>,
    },
    /// pipelines of the project, with parse errors; `pipelines trust <name>` confirms a pipeline
    Pipelines {
        #[command(subcommand)]
        cmd: Option<PipelinesCmd>,
    },
    /// the project's `.protoagent/triggers.toml`
    Triggers {
        #[command(subcommand)]
        cmd: TriggersCmd,
    },
    /// local wave queue (`.protoagent/changes/<slug>/queue.json`) for `local_waves` triggers
    Queue {
        /// waves directory relative to the project root (default: `.protoagent/changes`)
        #[arg(long)]
        dir: Option<String>,
        #[command(subcommand)]
        cmd: QueueCmd,
    },
    /// `run <pipeline> "<task>"` (or `--task-file F`) starts a run;
    /// `run <approve|reject|retry|skip|pause|resume|abort|rm> <run> [reason]` acts on one;
    /// `run replay <run> <step> [feedback]` runs a paused or finished one again from that step;
    /// `run link <key> <value>` (from a step session) attaches metadata such as `pr`
    Run {
        #[arg(required = true, num_args = 1..=4)]
        args: Vec<String>,
        /// read the task from this file
        #[arg(long)]
        task_file: Option<String>,
        /// link the new run to a ticket URL or identifier
        #[arg(long)]
        ticket: Option<String>,
        /// confirm the pipeline's commands
        #[arg(long)]
        trust: bool,
        /// kept for backwards compatibility; headless mode is now on by default
        #[arg(long, hide = true)]
        headless: bool,
        /// run headless-capable steps in a PTY terminal instead of headless mode
        #[arg(long)]
        no_headless: bool,
    },
    /// runs of the project
    Runs {
        /// print aggregated metrics across the project's runs
        #[arg(long)]
        stats: bool,
    },
    /// from a pipeline step: the step is done (its handoff file is written), blocked, or
    /// carries a structured review verdict (`--verdict ok|reject`). Waits up to 5 s for daemon
    /// ack and exits non-zero on failure.
    Handoff {
        #[arg(long)]
        blocked: Option<String>,
        #[arg(long)]
        verdict: Option<String>,
        #[arg(long = "finding")]
        findings: Vec<String>,
        #[arg(long)]
        findings_file: Option<std::path::PathBuf>,
    },
    /// move a session from node `--from` to this machine: its conversation, and the branch of
    /// its worktree (a dirty one is committed as WIP); the source stays stopped, marked moved
    Move {
        /// the assignment on the node, by id or name (`--workdir`: its project there; default:
        /// searched in all its projects)
        name: String,
        #[arg(long)]
        from: String,
        /// project here (default: the one with the same `origin` remote)
        #[arg(long)]
        dest: Option<String>,
    },
    /// remote nodes reached over SSH
    Node {
        #[command(subcommand)]
        cmd: NodeCmd,
    },
    /// print this machine's daemon socket and protocol version as JSON (run by `node add`
    /// over ssh); starts the daemon if needed
    NodeInfo,
    /// start the daemon
    Daemon {
        /// restart the running daemon (sessions resume automatically)
        #[arg(long)]
        restart: bool,
    },
    /// check for or install the latest protoagent release
    Update {
        /// only check whether a newer release is available
        #[arg(long)]
        check: bool,
        /// install a specific release tag (e.g. v0.8.8)
        #[arg(long)]
        version: Option<String>,
    },
}

#[derive(Subcommand)]
enum HooksCmd {
    /// list supported PTY HookAdapters, event counts, exit policies, and skipped agents
    List {
        /// Output adapter metadata as JSON
        #[arg(long)]
        json: bool,
    },
    /// print a fail-safe native hook config snippet for an agent (no daemon required)
    Config {
        /// Agent name (claude, codex, gemini, qwen, kimi, cursor, vibe)
        agent: String,
        /// Optional hook command override (defaults to fail-safe `protoagent hook`)
        #[arg(long)]
        cmd: Option<String>,
    },
}

#[derive(Subcommand)]
enum PipelinesCmd {
    /// validate and confirm a pipeline locally (human-only; refused inside a protoagent session)
    Trust {
        /// pipeline name (`.protoagent/pipelines/<name>.toml`)
        name: String,
    },
}

#[derive(Subcommand)]
enum TriggersCmd {
    /// parse the file, check that the pipelines it names exist, and print whether it is trusted;
    /// exits 1 if the file is missing or wrong. Works without a daemon
    Check,
    /// confirm the file as it is now, so that the daemon starts runs from it; an edit needs
    /// a new confirmation. For the human: refused inside a protoagent session
    Trust,
}

#[derive(Subcommand)]
enum QueueCmd {
    /// enqueue a wave pack (`.protoagent/changes/<slug>/wave-*.md`) or update its entry
    Add {
        slug: String,
        /// lower values run first
        #[arg(long, default_value_t = 0)]
        priority: i32,
        /// first wave number to execute (1-based)
        #[arg(long = "from", default_value_t = 1)]
        from_wave: u32,
        /// optional label passed to `route_by_label` (repeatable)
        #[arg(long = "label")]
        labels: Vec<String>,
        /// enqueue in paused state
        #[arg(long)]
        paused: bool,
    },
    /// list queued packs and their wave statuses (best-effort run lookup, never starts daemon)
    Ls {
        #[arg(long)]
        json: bool,
    },
    /// pause a queued pack without removing its queue entry
    Pause { slug: String },
    /// resume a paused pack
    Resume { slug: String },
    /// remove `queue.json` from a pack (leaves `spec.md` and `wave-*.md` intact)
    Rm { slug: String },
}

#[derive(Subcommand)]
enum NodeCmd {
    /// check the node step by step and remember it
    Add {
        id: String,
        /// what ssh gets: an alias from ~/.ssh/config or user@host
        host: String,
    },
    /// forget a node; tunnels to it close
    Rm { id: String },
    /// give a node a new id; nothing on the node changes
    Rename { id: String, new_id: String },
    /// known nodes
    Ls,
    /// connect to a known node and print its state
    Info { id: String },
}

/// The tunnel of `--node`; dropped before exit so its ssh goes with us.
static TUNNEL: std::sync::Mutex<Option<protoagent_core::client::tunnel::Tunnel>> =
    std::sync::Mutex::new(None);

fn main() {
    let cli = Cli::parse();
    type Hook = Box<dyn FnOnce() -> Result<()> + Send>;
    let hook: Option<(&str, Hook)> = match &cli.command {
        Cmd::Notify { kind, message } => {
            let (kind, message) = (kind.clone(), message.clone());
            Some(("notify", Box::new(move || notify(&kind, message))))
        }
        Cmd::Hook { payload } => {
            let payload = payload.clone();
            Some(("hook", Box::new(move || hook_cmd(payload))))
        }
        _ => None,
    };
    if let Some((what, f)) = hook {
        // the daemon may be gone or stuck: give up after 1 s either way
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(f()));
        if let Ok(Err(e)) = rx.recv_timeout(std::time::Duration::from_secs(1)) {
            eprintln!("protoagent {what}: {e:#}");
        }
        std::process::exit(0);
    }
    let result = run(cli);
    drop(TUNNEL.lock().unwrap().take());
    if let Err(e) = result {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

const MAX_HOOK_STDIN_BYTES: usize = 1024 * 1024;

/// Reads stdin up to [`MAX_HOOK_STDIN_BYTES`], dropping oversized or blank payloads fail-safely.
fn read_bounded_stdin() -> std::io::Result<Option<String>> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::io::stdin()
        .take((MAX_HOOK_STDIN_BYTES + 1) as u64)
        .read_to_end(&mut buf)?;
    if buf.len() > MAX_HOOK_STDIN_BYTES {
        return Ok(None);
    }
    let raw = String::from_utf8_lossy(&buf).into_owned();
    if raw.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(raw))
}

fn hook_cmd(payload: Option<String>) -> Result<()> {
    use std::io::IsTerminal;
    let Ok(name) = std::env::var("PROTOAGENT_SESSION") else {
        return Ok(()); // not started by protoagent
    };
    let raw = match payload {
        Some(raw) => {
            if raw.len() > MAX_HOOK_STDIN_BYTES || raw.trim().is_empty() {
                return Ok(());
            }
            raw
        }
        None => {
            if std::io::stdin().is_terminal() {
                return Ok(());
            }
            let Some(raw) = read_bounded_stdin()? else {
                return Ok(());
            };
            raw
        }
    };
    let mut conn = Connection::connect()?;
    let hook = protoagent_protocol::Request::Hook {
        name: name.clone(),
        raw: raw.clone(),
    };
    if let Some(r) = send_hook(&mut conn, &hook) {
        return r;
    }
    if let Some((kind, message, worker)) = hook_fallback(&raw) {
        conn.call(&notify_request(name, kind, message, worker)?)?;
    }
    Ok(())
}

fn notify(kind: &str, message: Option<String>) -> Result<()> {
    use std::io::IsTerminal;
    let Ok(name) = std::env::var("PROTOAGENT_SESSION") else {
        return Ok(()); // not started by protoagent
    };
    let mut conn = Connection::connect()?;
    let request = match message {
        Some(message) => notify_request(name, kind, message, false),
        None if !std::io::stdin().is_terminal() => {
            // a hook's JSON (also from `notify --kind` of a session started by an older
            // build): the daemon reads it
            let Some(raw) = read_bounded_stdin()? else {
                return Ok(());
            };
            let hook = protoagent_protocol::Request::Hook {
                name: name.clone(),
                raw: raw.clone(),
            };
            if let Some(r) = send_hook(&mut conn, &hook) {
                return r;
            }
            match hook_fallback(&raw) {
                Some((kind, message, worker)) => notify_request(name, kind, message, worker),
                None => return Ok(()),
            }
        }
        None => notify_request(name, kind, String::new(), false),
    };
    // a daemon older than Notify rejects it: nothing to do about it
    conn.call(&request?)?;
    Ok(())
}

/// Sends the hook to a daemon that takes it; `None`: it lacks `Hook` (by its capabilities or
/// by rejecting the request), so the caller falls back to `Notify`.
fn send_hook(conn: &mut Connection, hook: &protoagent_protocol::Request) -> Option<Result<()>> {
    if !conn.lacks(protoagent_protocol::cap::HOOK) {
        match conn.call(hook) {
            Err(e) if protoagent_protocol::is_unknown_request(&e) => {}
            r => return Some(r.map(drop)),
        }
    }
    None
}

fn notify_request(
    name: String,
    kind: &str,
    message: String,
    worker: bool,
) -> Result<protoagent_protocol::Request> {
    Ok(protoagent_protocol::Request::Notify {
        name,
        kind: serde_json::from_value(serde_json::json!(kind))?,
        message,
        worker,
    })
}

const HANDOFF_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

fn handoff(
    blocked: Option<String>,
    verdict: Option<String>,
    findings: Vec<String>,
    findings_file: Option<std::path::PathBuf>,
) -> Result<()> {
    let has_verdict_input = verdict.is_some() || !findings.is_empty() || findings_file.is_some();
    if blocked.is_some() && has_verdict_input {
        bail!("cannot combine --blocked with --verdict, --finding, or --findings-file");
    }
    // what the ack below stands for: the daemon took it, not that the step was still waiting
    let mut sent = if blocked.is_some() { "blocked" } else { "done" }.to_string();
    let wire_verdict = if has_verdict_input {
        let run_dir = std::env::var_os("PROTOAGENT_RUN_DIR")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from);
        let file_arg = findings_file.as_deref().map(|p| (p, run_dir.as_deref()));
        let v = protoagent_core::pipeline::verdict::from_inputs(
            verdict.as_deref(),
            &findings,
            file_arg,
        )?;
        sent = if v.ok {
            "verdict ok".into()
        } else {
            format!("verdict reject, findings: {}", v.findings.len())
        };
        Some(protoagent_protocol::HandoffVerdict {
            ok: v.ok,
            findings: v.findings,
            deliverables: v.deliverables,
        })
    } else {
        None
    };
    let name = std::env::var("PROTOAGENT_SESSION")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("PROTOAGENT_SESSION is not set (not running in a protoagent session)")
        })?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(
            Connection::connect()
                .and_then(|mut c| c.handoff_with_verdict(&name, blocked, wire_verdict)),
        );
    });
    match rx.recv_timeout(HANDOFF_TIMEOUT) {
        Ok(res) => res?,
        Err(_) => anyhow::bail!("handoff timed out waiting for daemon ack (5s)"),
    }
    println!("handoff received by the daemon ({sent})");
    Ok(())
}

/// An old daemon cannot parse pipeline requests: say what to do instead of serde's text.
fn pipeline_err(e: anyhow::Error) -> anyhow::Error {
    if protoagent_protocol::is_unknown_request(&e) {
        anyhow::anyhow!(
            "this daemon does not know pipelines; update it with `protoagent daemon --restart`"
        )
    } else {
        e
    }
}

const RUN_VERBS: [&str; 8] = [
    "approve", "reject", "retry", "skip", "pause", "resume", "abort", "rm",
];

const REPLAY_USAGE: &str = "usage: protoagent run replay <run> <step> [feedback]";

/// `run replay <run> <step> [feedback]`; `step` is a step id of the run.
fn replay_cmd(conn: &mut Connection, wd: &str, args: &[String]) -> Result<()> {
    let (Some(run), Some(step)) = (args.get(1), args.get(2)) else {
        bail!(REPLAY_USAGE);
    };
    let runs = conn.runs(wd).map_err(pipeline_err)?;
    let steps = (runs.as_array().into_iter().flatten())
        .find(|r| r["id"] == run.as_str())
        .and_then(|r| r["pipeline"]["step"].as_array())
        .ok_or_else(|| anyhow::anyhow!("no run `{run}` in this project"))?;
    let Some(i) = steps.iter().position(|s| s["id"] == step.as_str()) else {
        let ids: Vec<&str> = steps.iter().filter_map(|s| s["id"].as_str()).collect();
        bail!(
            "run `{run}` has no step `{step}`; its steps: {}",
            ids.join(", ")
        );
    };
    let feedback = args.get(3).map_or("", String::as_str);
    conn.run_replay(wd, run, i, feedback).map_err(pipeline_err)
}

/// `protoagent triggers check | trust`: the text that is parsed is the one whose trust is
/// reported or confirmed. `wd` is canonical, as it keys the trust record.
fn triggers_cmd(home: &Path, wd: &Path, cmd: &TriggersCmd) -> Result<()> {
    use protoagent_core::pipeline::{self, triggers, trust};
    let confirm = matches!(cmd, TriggersCmd::Trust);
    let in_session = std::env::var_os("PROTOAGENT_SESSION").is_some_and(|s| !s.is_empty())
        || protoagent_protocol::client::ctl_sock_path().is_some();
    if confirm && in_session {
        bail!("triggers trust is for the human: run it outside a protoagent session");
    }
    let snap = trust::snapshot_triggers(wd)?;
    let cfg = triggers::parse(&snap.toml)?;
    // only the names matter here; `protoagent pipelines` reports what is wrong inside them
    let known = pipeline::list(wd, &[]);
    let missing: Vec<String> = (cfg.triggers.iter())
        .flat_map(|t| t.pipelines().map(move |p| (t, p)))
        .filter(|(_, p)| !known.iter().any(|(name, _)| name == p))
        .map(|(t, p)| format!("trigger `{}`: no pipeline `{p}`", t.id))
        .collect();
    if !missing.is_empty() {
        bail!("{}", missing.join("\n"));
    }
    if confirm {
        // the human sees what is confirmed
        println!("{}", snap.toml.trim_end());
        trust::trust_triggers(home, &snap)?;
    }
    let trusted = trust::triggers_trusted(home, &snap);
    println!(
        "{}: ok, {} trigger(s)",
        snap.path.display(),
        cfg.triggers.len()
    );
    println!("trusted: {}", if trusted { "yes" } else { "no" });
    Ok(())
}

/// `protoagent queue add|ls|pause|resume|rm`: manages local wave packs for `local_waves` triggers.
fn wave_status_tag(st: &protoagent_core::pipeline::waves::WaveStatus) -> &'static str {
    use protoagent_core::pipeline::waves::WaveStatus;
    match st {
        WaveStatus::Skipped => "skip",
        WaveStatus::Pending => "pending",
        WaveStatus::Running { waiting: true, .. } => "waiting",
        WaveStatus::Running { waiting: false, .. } => "running",
        WaveStatus::Paused { .. } => "paused",
        WaveStatus::Done { .. } => "done",
        WaveStatus::Failed { .. } => "failed",
        WaveStatus::Aborted { .. } => "aborted",
    }
}

/// `protoagent pipelines trust <name>`: validates and confirms a pipeline locally outside
/// agent sessions (human-only; never spawns the daemon).
fn pipelines_trust_cmd(home: &Path, wd: &Path, name: &str) -> Result<()> {
    use protoagent_core::pipeline::{self, trust, StepKind};
    let in_session = std::env::var_os("PROTOAGENT_SESSION").is_some_and(|s| !s.is_empty())
        || protoagent_protocol::client::ctl_sock_path().is_some();
    if in_session {
        bail!("pipelines trust is for the human: run it outside a protoagent session");
    }
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        bail!("invalid pipeline name `{name}`");
    }
    let snap = trust::snapshot(wd, name)?;
    let roles = protoagent_core::roles::load_readonly(&wd.to_string_lossy());
    let wd_buf = wd.to_path_buf();
    let (profiles, _) = protoagent_core::profiles::load_all(home, Some(&wd_buf));
    let spec = pipeline::parse_with_profiles(&snap.toml, &roles, &profiles)?;
    println!("pipeline \"{name}\" ({}):", snap.path.display());
    for step in &spec.steps {
        if let StepKind::Run { run } = &step.kind {
            let node = step
                .node
                .as_ref()
                .map(|n| format!(" (on node {n})"))
                .unwrap_or_default();
            println!("  {}{}: {run}", step.id, node);
        }
    }
    for (path, text) in &snap.scripts {
        let state = if text.is_some() { "" } else { " (missing)" };
        println!("  script {path}{state}");
    }
    for (dir, resolved) in &snap.holdouts {
        let target = resolved
            .as_ref()
            .map_or_else(|| format!("{dir} (missing)"), |p| p.display().to_string());
        println!("  holdout {dir} -> {target}");
    }
    for (path, text) in &snap.profiles {
        let state = if text.is_some() { "" } else { " (missing)" };
        println!("  profile {path}{state}");
    }
    for (key, role) in &snap.roles {
        match role {
            Some(r) => {
                let args = if r.args.is_empty() {
                    String::new()
                } else {
                    format!(" {}", r.args.join(" "))
                };
                println!("  role {key}: {}{args}", r.agent);
            }
            None => println!("  role {key} (missing)"),
        }
    }
    trust::trust(home, &snap)?;
    let trusted = trust::trusted(home, &snap);
    println!("{}: ok, {} step(s)", snap.path.display(), spec.steps.len());
    println!("trusted: {}", if trusted { "yes" } else { "no" });
    Ok(())
}

/// If `dir` sits inside a linked git worktree, returns the canonical main repository root.
fn git_linked_worktree_common_root(dir: &Path) -> Option<std::path::PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--git-dir",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let common = std::fs::canonicalize(lines.next()?).ok()?;
    let git_dir = std::fs::canonicalize(lines.next()?).ok()?;
    if common == git_dir {
        return None;
    }
    if common.file_name().is_none_or(|n| n != ".git") {
        return None;
    }
    let root = common.parent()?;
    root.is_dir()
        .then(|| std::fs::canonicalize(root).ok())
        .flatten()
}

/// Resolves the project root for `protoagent queue`: honors explicit `--workdir`, otherwise
/// auto-resolves the git common root when run inside a linked worktree.
fn resolve_queue_workdir(given_wd: Option<&str>, fallback_wd: &str) -> Result<std::path::PathBuf> {
    if let Some(dir) = given_wd {
        return Ok(std::path::PathBuf::from(abs_path(dir)?));
    }
    let cur = std::path::PathBuf::from(abs_path(fallback_wd)?);
    Ok(git_linked_worktree_common_root(&cur).unwrap_or(cur))
}

/// Prints read-only preflight blockers and warnings to stderr so stdout (including `--json`)
/// stays clean and parseable.
fn print_queue_preflight(home: &Path, wd: &Path) {
    use protoagent_protocol::IntakeFindingLevel;
    let report = protoagent_core::pipeline::triggers::preflight(home, wd, true);
    let blockers: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.level == IntakeFindingLevel::Blocker)
        .collect();
    let warnings: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.level == IntakeFindingLevel::Warning)
        .collect();
    if !blockers.is_empty() {
        eprintln!(
            "preflight: intake is blocked ({} blocker(s)):",
            blockers.len()
        );
        let here = std::env::current_dir().and_then(std::fs::canonicalize).ok();
        let root = std::fs::canonicalize(wd).unwrap_or_else(|_| wd.to_path_buf());
        if here.as_deref() != Some(root.as_path()) {
            let quoted = root.to_string_lossy().replace('\'', r"'\''");
            eprintln!("  run the fixes from the project root: cd '{quoted}'");
        }
        for f in blockers {
            eprintln!("  - {}", f.message);
            if let Some(fix) = &f.fix_cmd {
                eprintln!("    fix: {fix}");
            }
        }
    }
    for f in warnings {
        eprintln!("preflight warning: {}", f.message);
    }
}

fn queue_cmd(home: &Path, wd: &Path, dir: Option<&str>, cmd: &QueueCmd) -> Result<()> {
    use anyhow::Context;
    use protoagent_core::pipeline::{waves, Run};
    let rel_dir = dir.unwrap_or(waves::DEFAULT_DIR);
    waves::validate_relative_dir(rel_dir).map_err(anyhow::Error::msg)?;
    let mutates = !matches!(cmd, QueueCmd::Ls { .. });
    if mutates && protoagent_protocol::client::ctl_sock_path().is_some() {
        bail!("modifying the wave queue is not allowed from a step session");
    }
    let base_dir = wd.join(rel_dir);

    let require_pack_dir = |slug: &str| -> Result<(std::path::PathBuf, std::path::PathBuf)> {
        if !waves::valid_slug(slug) {
            bail!("invalid pack slug `{slug}` (expected [A-Za-z0-9._-]+, not `.` or `..`)");
        }
        let Some(base_canon) = waves::resolve_waves_dir(wd, rel_dir)? else {
            bail!("waves directory not found: {}", base_dir.display());
        };
        let pack_dir = base_dir.join(slug);
        if !pack_dir.is_dir() {
            bail!("pack `{slug}` not found in {}", base_dir.display());
        }
        let pack_canon = std::fs::canonicalize(&pack_dir)
            .with_context(|| format!("cannot resolve {}", pack_dir.display()))?;
        if !pack_canon.starts_with(&base_canon) {
            bail!(
                "pack `{slug}` escapes waves directory {}",
                base_dir.display()
            );
        }
        Ok((base_canon, pack_canon))
    };

    match cmd {
        QueueCmd::Add {
            slug,
            priority,
            from_wave,
            labels,
            paused,
        } => {
            if *from_wave < 1 {
                bail!("--from must be at least 1");
            }
            let (base_canon, pack_canon) = require_pack_dir(slug)?;
            let found = waves::discover_waves(&pack_canon, &base_canon)?;
            if !found.iter().any(|(n, _)| *n >= *from_wave) {
                bail!(
                    "pack `{slug}` has no wave-*.md files from wave {from_wave} in {}",
                    pack_canon.display()
                );
            }
            let existing = if pack_canon.join(waves::QUEUE_FILE).exists() {
                waves::read_queue_entry(&pack_canon, &base_canon).ok()
            } else {
                None
            };
            let entry = waves::QueueEntry {
                v: 1,
                enqueued_at: existing
                    .as_ref()
                    .map_or_else(protoagent_core::time::unix_now, |e| e.enqueued_at),
                priority: *priority,
                paused: *paused,
                from_wave: *from_wave,
                labels: labels.clone(),
            };
            waves::write_queue_entry(&pack_canon, &entry)?;
            let action = if existing.is_some() {
                "updated"
            } else {
                "queued"
            };
            let state = if entry.paused { "paused" } else { "ready" };
            println!(
                "{action} {slug} ({} wave(s), from={from_wave}, priority={priority}, state={state})",
                found.len()
            );
            print_queue_preflight(home, wd);
            Ok(())
        }
        QueueCmd::Ls { json } => {
            let (packs, warnings) = waves::load_queue(wd, rel_dir);
            for w in &warnings {
                eprintln!("warning: {w}");
            }
            let wd_str = wd.to_string_lossy();
            let runs: Vec<Run> = Connection::connect()
                .and_then(|mut c| c.runs(&wd_str))
                .ok()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            if *json {
                let items: Vec<serde_json::Value> = packs
                    .iter()
                    .map(|p| {
                        let statuses: Vec<serde_json::Value> = waves::wave_statuses(p, &runs)
                            .into_iter()
                            .map(|(wave, status)| {
                                let mut obj = serde_json::to_value(&status)
                                    .expect("WaveStatus serialization cannot fail");
                                if let Some(map) = obj.as_object_mut() {
                                    map.insert("wave".into(), serde_json::json!(wave));
                                }
                                obj
                            })
                            .collect();
                        serde_json::json!({
                            "slug": p.slug,
                            "priority": p.entry.priority,
                            "enqueued_at": p.entry.enqueued_at,
                            "paused": p.entry.paused,
                            "from_wave": p.entry.from_wave,
                            "labels": p.entry.labels,
                            "waves": statuses,
                        })
                    })
                    .collect();
                print_json(&serde_json::Value::Array(items))?;
                print_queue_preflight(home, wd);
                return Ok(());
            }
            println!(
                "{:<24} {:>5} {:<8} {:<16} WAVES",
                "SLUG", "PRIO", "STATE", "LABELS"
            );
            for p in &packs {
                let state = if p.entry.paused { "paused" } else { "ready" };
                let labels = if p.entry.labels.is_empty() {
                    "-".to_owned()
                } else {
                    p.entry.labels.join(",")
                };
                let summary: Vec<String> = waves::wave_statuses(p, &runs)
                    .into_iter()
                    .map(|(n, st)| format!("{n}:{}", wave_status_tag(&st)))
                    .collect();
                println!(
                    "{:<24} {:>5} {:<8} {:<16} {}",
                    p.slug,
                    p.entry.priority,
                    state,
                    labels,
                    summary.join(" ")
                );
            }
            print_queue_preflight(home, wd);
            Ok(())
        }
        QueueCmd::Pause { slug } | QueueCmd::Resume { slug } => {
            let pause = matches!(cmd, QueueCmd::Pause { .. });
            let (base_canon, pack_canon) = require_pack_dir(slug)?;
            let queue_path = pack_canon.join(waves::QUEUE_FILE);
            if !queue_path.exists() && std::fs::symlink_metadata(&queue_path).is_err() {
                bail!("pack `{slug}` is not queued");
            }
            let mut entry = waves::read_queue_entry(&pack_canon, &base_canon)?;
            entry.paused = pause;
            waves::write_queue_entry(&pack_canon, &entry)?;
            println!("{} {slug}", if pause { "paused" } else { "resumed" });
            Ok(())
        }
        QueueCmd::Rm { slug } => {
            let (_, pack_canon) = require_pack_dir(slug)?;
            let queue_path = pack_canon.join(waves::QUEUE_FILE);
            if !queue_path.exists() && std::fs::symlink_metadata(&queue_path).is_err() {
                bail!("pack `{slug}` is not queued");
            }
            std::fs::remove_file(&queue_path)
                .with_context(|| format!("cannot remove {}", queue_path.display()))?;
            println!("removed {slug} from queue");
            Ok(())
        }
    }
}

/// `protoagent run …`: a verb first acts on a run, anything else names a pipeline.
fn run_cmd(
    conn: &mut Connection,
    wd: &str,
    args: &[String],
    task_file: Option<String>,
    ticket: Option<String>,
    trust: bool,
    headless: bool,
) -> Result<()> {
    let verb = args[0].as_str();
    if verb == "replay" {
        return replay_cmd(conn, wd, args);
    }
    if verb == "link" {
        let (Some(key), Some(value)) = (args.get(1), args.get(2)) else {
            bail!("usage: protoagent run link <key> <value>");
        };
        if args.len() > 3 {
            bail!("usage: protoagent run link <key> <value>");
        }
        let session = std::env::var("PROTOAGENT_SESSION")
            .ok()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "PROTOAGENT_SESSION is not set (run `protoagent run link` inside a pipeline step session)"
                )
            })?;
        return conn.run_link(&session, key, value).map_err(pipeline_err);
    }
    if args.len() > 3 {
        bail!("too many arguments; quote the task or the reason");
    }
    if RUN_VERBS.contains(&verb) {
        let Some(run) = args.get(1) else {
            bail!("usage: protoagent run {verb} <run> [reason]");
        };
        let reason = args.get(2).map_or("", String::as_str);
        if verb == "rm" {
            return conn.run_delete(wd, run).map_err(pipeline_err);
        }
        let verb = serde_json::from_value(serde_json::json!(verb))?;
        return conn.run_action(wd, run, verb, reason).map_err(pipeline_err);
    }
    let task = match (args.get(1), task_file) {
        (Some(t), None) if args.len() == 2 => t.clone(),
        (None, Some(f)) => {
            std::fs::read_to_string(&f).map_err(|e| anyhow::anyhow!("--task-file {f}: {e}"))?
        }
        _ => bail!("usage: protoagent run <pipeline> \"<task>\" | --task-file F"),
    };
    let r = conn
        .run_start_with_ticket(
            wd,
            verb,
            &task,
            trust,
            headless,
            ticket.as_deref().unwrap_or(""),
        )
        .map_err(pipeline_err)?;
    if let Some(items) = r["history"].as_array() {
        for item in items {
            if item["event"] == "warning" {
                if let Some(detail) = item["detail"].as_str() {
                    eprintln!("warning: {detail}");
                }
            }
        }
    }
    print_json(&r)
}

// shortcut: pipeline answers print as JSON; a table once the engine (T6) serves real runs
fn print_json(v: &serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn hooks_cmd(cmd: HooksCmd) -> Result<()> {
    use protoagent_core::backend::hooks::is_cline_profile;
    use protoagent_core::backend::{all_hook_adapters, hook_adapter_for};

    match cmd {
        HooksCmd::List { json } => {
            let adapters = all_hook_adapters();
            if json {
                let items: Vec<serde_json::Value> = adapters
                    .iter()
                    .map(|a| {
                        serde_json::json!({
                            "agent": a.agent_name(),
                            "format": a.config_format().as_str(),
                            "events": a.events().len(),
                            "exit_policy": a.exit_policy().as_str(),
                            "subagent_id": a.supports_subagent_id(),
                            "config_paths": a.config_paths(),
                            "placeholder": (!a.placeholder().is_empty()).then_some(a.placeholder()),
                        })
                    })
                    .collect();
                print_json(&serde_json::json!({
                    "adapters": items,
                    "skipped": [{
                        "agent": "cline",
                        "reason": "upstream Cline 3.0.77 ignores CLINE_HOOKS_DIR / --hooks-dir",
                    }],
                }))
            } else {
                println!(
                    "{:<8} {:<6} {:>6}  {:<24} {:<8} PATHS / INJECTION",
                    "AGENT", "FORMAT", "EVENTS", "EXIT POLICY", "SUBAGENT"
                );
                for a in adapters {
                    let mut where_parts: Vec<&str> = a.config_paths().to_vec();
                    if !a.placeholder().is_empty() {
                        where_parts.push(a.placeholder());
                    }
                    let loc = if where_parts.is_empty() {
                        "HooksToml sources".to_string()
                    } else {
                        where_parts.join(", ")
                    };
                    println!(
                        "{:<8} {:<6} {:>6}  {:<24} {:<8} {}",
                        a.agent_name(),
                        a.config_format().as_str(),
                        a.events().len(),
                        a.exit_policy().as_str(),
                        if a.supports_subagent_id() {
                            "yes"
                        } else {
                            "no"
                        },
                        loc,
                    );
                }
                println!(
                    "skipped: cline (upstream Cline 3.0.77 ignores CLINE_HOOKS_DIR / --hooks-dir)"
                );
                println!(
                    "Run `protoagent hooks config <agent>` to print a fail-safe config snippet."
                );
                Ok(())
            }
        }
        HooksCmd::Config { agent, cmd } => {
            if is_cline_profile(&agent) {
                bail!("cline hooks are intentionally skipped (CLINE_HOOKS_DIR is unread in upstream Cline 3.0.77)");
            }
            let Some(adapter) = hook_adapter_for(&agent) else {
                let supported: Vec<&str> =
                    all_hook_adapters().iter().map(|a| a.agent_name()).collect();
                bail!(
                    "unknown hook adapter \"{agent}\" (supported: {})",
                    supported.join(", ")
                );
            };
            println!("{}", adapter.render_config(cmd.as_deref().unwrap_or("")));
            Ok(())
        }
    }
}

/// For a daemon without `Request::Hook`: the hook as an old `Notify` (kind, message, someone
/// other than the main agent asks), or `None` for a hook an old daemon cannot express.
fn hook_fallback(raw: &str) -> Option<(&'static str, String, bool)> {
    use protoagent_core::backend::hooks::{parse_hook_payload, HookAsker, HookSignal};
    let sig = parse_hook_payload(None, raw)?.signal?;
    match sig {
        HookSignal::Prompt { asker, message } => {
            Some(("wait", message, !matches!(asker, HookAsker::Main)))
        }
        HookSignal::TurnEnd { message } => Some(("stop", message, false)),
        HookSignal::Submit => Some(("clear", String::new(), false)),
        HookSignal::Denied { .. } | HookSignal::AgentDone { .. } => None,
    }
}

#[cfg(test)]
mod hook_tests {
    /// Removes a test's temp dir when the test ends, failed assertions included.
    struct RmDir(std::path::PathBuf);
    impl Drop for RmDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    use super::hook_fallback;

    /// A daemon that reports its capabilities without `hook` is not sent the hook: `notify`
    /// falls back to `Notify` without a request the daemon would reject (#625).
    #[test]
    fn hook_skips_the_request_a_daemon_lacks() {
        use protoagent_protocol::{read_json, write_json, Hello, HelloAck, Response};
        let dir = std::env::temp_dir().join(format!("pa-caps-hook-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let _rm = RmDir(dir.clone());
        let sock = dir.join("d.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let _: Hello = read_json(&mut s).expect("hello");
            let ack = HelloAck {
                proto: protoagent_protocol::PROTO_VERSION,
                server: "new".into(),
                caps: Some(vec![protoagent_protocol::cap::LINEAR.into()]),
            };
            write_json(&mut s, &ack).expect("ack");
            // any request that arrives is one the client should have skipped: accept it, so
            // sending it shows up as a handled hook
            if let Ok::<serde_json::Value, _>(req) = read_json(&mut s) {
                let ok = Response {
                    id: req["id"].as_u64().unwrap_or(0),
                    ok: true,
                    ..Default::default()
                };
                let _ = write_json(&mut s, &ok);
            }
        });
        let mut conn = super::Connection::connect_to(&sock).expect("connect");
        let hook = protoagent_protocol::Request::Hook {
            name: "s".into(),
            raw: "{}".into(),
        };
        assert!(super::send_hook(&mut conn, &hook).is_none());
    }

    #[test]
    fn an_old_daemon_gets_what_notify_can_say() {
        let sub = r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","agent_id":"a1"}"#;
        assert_eq!(
            hook_fallback(sub),
            Some((
                "wait",
                "Claude needs your permission to use Bash".into(),
                true
            ))
        );
        let stop = r#"{"hook_event_name":"Stop","last_assistant_message":"Done?"}"#;
        assert_eq!(hook_fallback(stop), Some(("stop", "Done?".into(), false)));
        let codex = r#"{"type":"agent-turn-complete","last-assistant-message":"All done"}"#;
        let (kind, msg, worker) = hook_fallback(codex).expect("codex fallback");
        assert_eq!((kind, msg.as_str(), worker), ("stop", "", false));
        assert_eq!(
            serde_json::from_value::<protoagent_protocol::NotifyKind>(serde_json::json!(kind))
                .expect("valid NotifyKind"),
            protoagent_protocol::NotifyKind::Stop
        );
        let bg = r#"{"hook_event_name":"Notification","message":"m","notification_type":"agent_needs_input"}"#;
        assert_eq!(hook_fallback(bg), Some(("wait", "m".into(), true)));
        let done = r#"{"hook_event_name":"SubagentStop","agent_id":"a1"}"#;
        assert_eq!(
            hook_fallback(done),
            None,
            "an old daemon would end the main turn"
        );
        let gemini =
            r#"{"hook_event_name":"AfterAgent","session_id":"g1","prompt_response":"Done."}"#;
        assert_eq!(hook_fallback(gemini), Some(("stop", String::new(), false)));
        let qwen = r#"{"hook_event_name":"PermissionRequest","agent_id":"a2","tool_name":"Shell","source_type":"cli"}"#;
        assert_eq!(
            hook_fallback(qwen),
            Some((
                "wait",
                "Qwen needs your permission to use Shell".into(),
                true
            ))
        );
        let kimi = r#"{"hook_event_name":"TurnStarted","session_id":"k1","session_title":"Task"}"#;
        assert_eq!(hook_fallback(kimi), Some(("clear", String::new(), false)));
        let cursor = r#"{"hook_event_name":"beforeSubmitPrompt","conversation_id":"c1"}"#;
        assert_eq!(hook_fallback(cursor), Some(("clear", String::new(), false)));
        let vibe = r#"{"hook_event_name":"notification","notification_type":"question_asked","message":"Bearer secretval123"}"#;
        let (kind, msg, worker) = hook_fallback(vibe).expect("vibe fallback");
        assert_eq!((kind, worker), ("wait", false));
        assert!(msg.contains("[REDACTED]"), "{msg}");
        assert!(!msg.contains("secretval123"), "{msg}");
        let codex14 = r#"{"hook_event_name":"interrupt","thread_id":"t1","reason":"cancelled"}"#;
        assert_eq!(hook_fallback(codex14), Some(("stop", String::new(), false)));
        let cline = r#"{"clineVersion":"3.0.77","hookName":"TaskComplete","taskId":"t1"}"#;
        assert_eq!(hook_fallback(cline), None);
    }
}

fn new_short() -> String {
    let mut id = protoagent_core::store::new_id();
    id.truncate(4);
    id
}

fn cwd() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".into())
}

fn connect_with_daemon_autostart() -> Result<Connection> {
    use protoagent_core::client::daemon::{connect_fresh, DaemonBuild};
    if let Some(ctl) = protoagent_protocol::client::ctl_sock_path() {
        return Connection::connect_to(&ctl);
    }
    if let Some(t) = TUNNEL.lock().unwrap().as_ref() {
        return t.connect();
    }
    let (conn, build) = connect_fresh()?;
    if build == DaemonBuild::Stale {
        eprintln!(
            "[protoagent] daemon is running an older binary; `protoagent daemon --restart` \
             will update it (running sessions will resume)"
        );
    }
    Ok(conn)
}

fn abs_path(dir: &str) -> Result<String> {
    Ok(std::fs::canonicalize(dir)?.to_string_lossy().to_string())
}

/// Brings up the tunnel of `--node` for the commands that talk to a daemon.
fn open_node(home: &Path, id: &str) -> Result<()> {
    let tunnel = protoagent_core::client::tunnel::Tunnel::start(
        home,
        protoagent_core::client::nodes::get(home, id)?,
        true,
    );
    if let Err(st) = tunnel.wait_connected(std::time::Duration::from_secs(30)) {
        bail!("node {id}: {}\n{}", st.word(), st.detail());
    }
    *TUNNEL.lock().unwrap() = Some(tunnel);
    Ok(())
}

/// An assignment of the project at `wd`, by id or name, as the daemon reads it.
fn find_assignment(
    conn: &mut Connection,
    wd: &str,
    key: &str,
) -> Result<protoagent_core::store::Assignment> {
    protoagent_core::client::daemon::assignments(conn, wd)?
        .into_iter()
        .find(|a| a.id == key || a.name == key)
        .ok_or_else(|| anyhow::anyhow!("assignment \"{key}\" not found"))
}

/// `move`: the source is node `from` (its tunnel), the target the local daemon.
fn move_cmd(
    home: &Path,
    workdir: Option<String>,
    name: &str,
    from: &str,
    dest: Option<String>,
) -> Result<()> {
    use protoagent_core::client::moves::{self, MovePhase, MoveReq};
    open_node(home, from)?;
    let mut src = connect_with_daemon_autostart()?;
    let mut dst = protoagent_core::client::daemon::connect_fresh()?.0;
    let (workdir, a) = match workdir {
        Some(wd) => {
            let a = find_assignment(&mut src, &wd, name)?;
            (wd, a)
        }
        None => {
            let mut found: Vec<_> = (protoagent_core::client::daemon::projects(&mut src)?)
                .into_iter()
                .flat_map(|p| p.assignments.into_iter().map(move |a| (p.path.clone(), a)))
                .filter(|(_, a)| a.id == name || a.name == name)
                .collect();
            match found.len() {
                0 => bail!("no assignment \"{name}\" on {from}"),
                1 => found.remove(0),
                _ => bail!("\"{name}\" is in several projects on {from}: pass --workdir"),
            }
        }
    };
    let plan = moves::plan(&mut src, &workdir, &a.id, from)?;
    let dest = match dest {
        Some(d) => abs_path(&d)?,
        None => moves::project_for_remote(&mut dst, &plan.remote)?.ok_or_else(|| {
            anyhow::anyhow!(
                "no project here has origin \"{}\"; pass --dest <path>",
                plan.remote
            )
        })?,
    };
    if plan.dirty && plan.branch.is_empty() {
        eprintln!("note: uncommitted changes in the checkout on {from} stay there");
    }
    let to = moves::this_node_name();
    let m = MoveReq {
        workdir: &workdir,
        key: &a.id,
        dest: &dest,
        from,
        to: &to,
    };
    let moved = moves::move_session(&mut src, &mut dst, &m, |p| match p {
        MovePhase::Packing => eprintln!("packing on {from}…"),
        MovePhase::Copying { done, total } if done == 0 || done == total => {
            eprintln!("copying {} KB of {} KB", done / 1024, total / 1024)
        }
        MovePhase::Copying { .. } => {}
        MovePhase::Copied(s) => eprintln!(
            "copied {} KB in {:.1}s: {} KB read, {} KB written",
            s.bytes / 1024,
            s.ms as f64 / 1000.0,
            s.read_wire / 1024,
            s.write_wire / 1024
        ),
        MovePhase::Starting => eprintln!("starting in {dest}…"),
    })?;
    println!("moved {} from {from} into {dest} as {}", a.name, moved.id);
    Ok(())
}

fn print_step(
    step: protoagent_core::client::nodes::Step,
    r: Result<String, &protoagent_core::client::nodes::NodeState>,
) {
    match r {
        Ok(s) => println!("  ok    {:<22} {s}", step.label()),
        Err(st) => {
            println!("  FAIL  {:<22} {}", step.label(), st.word());
            for l in st.detail().lines() {
                println!("        {l}");
            }
        }
    }
}

fn node_cmd(home: &Path, cmd: NodeCmd) -> Result<()> {
    use protoagent_core::client::nodes;
    match cmd {
        NodeCmd::Add { id, host } => {
            if nodes::list(home)?
                .iter()
                .any(|n| n.id == id || n.host == host)
            {
                bail!("node {id:?} or host {host:?} is already known; `protoagent node rm` first");
            }
            let node = nodes::check(home, &id, &host, &mut print_step)
                .map_err(|st| anyhow::anyhow!("node {id} not added: {}", st.word()))?;
            nodes::add(home, node)?;
            println!("added node {id}");
        }
        NodeCmd::Rm { id } => {
            if !nodes::remove(home, &id)? {
                bail!("no node {id:?}");
            }
            println!("removed node {id}");
        }
        NodeCmd::Rename { id, new_id } => {
            nodes::rename(home, &id, &new_id)?;
            println!("renamed node {id} to {new_id}");
        }
        NodeCmd::Ls => {
            println!("{:<16} {:<32} SOCKET", "ID", "HOST");
            for n in nodes::list(home)? {
                println!("{:<16} {:<32} {}", n.id, n.host, n.socket);
            }
        }
        NodeCmd::Info { id } => {
            let n = nodes::get(home, &id)?;
            let node = nodes::check(home, &n.id, &n.host, &mut print_step)
                .map_err(|st| anyhow::anyhow!("node {id}: {}", st.word()))?;
            if node.socket != n.socket {
                println!("note: the node's socket moved to {}", node.socket);
            }
            println!("node {id}: connected");
            open_node(home, &id)?;
            let mut conn = connect_with_daemon_autostart()?;
            let m = protoagent_core::client::daemon::machine(&mut conn)?;
            const GB: f64 = (1u64 << 30) as f64;
            println!(
                "cpu {:.0}% of {} cores, load {:.2}\nmem {:.1} / {:.1} GB\ndisk {:.1} / {:.1} GB ({})\nup {}h{:02}m, {} agents running",
                m.cpu_pct, m.cores, m.load1,
                m.mem_used as f64 / GB, m.mem_total as f64 / GB,
                m.disk_used as f64 / GB, m.disk_total as f64 / GB, m.disk_path,
                m.uptime_s / 3600, m.uptime_s / 60 % 60, m.agents,
            );
        }
    }
    Ok(())
}

fn update_cmd(check: bool, version: Option<String>) -> Result<()> {
    use protoagent_core::update::{self, UpdateOutcome};
    let current = protoagent_protocol::VERSION;
    if check {
        match update::check_latest_cached(current, true)? {
            Some(rel) => println!(
                "update available: {} (current: {current})\n{}",
                rel.tag, rel.url
            ),
            None => println!("up to date ({current})"),
        }
        return Ok(());
    }
    match update::apply_update(version.as_deref())? {
        UpdateOutcome::Updated { tag } => {
            println!("updated to {tag}");
            if protoagent_protocol::client::daemon_pid().is_some() {
                println!("run `protoagent daemon --restart` to restart the daemon (sessions will resume)");
            }
        }
        UpdateOutcome::UpToDate(v) => println!("already up to date ({v})"),
        UpdateOutcome::Manual { command, reason } => {
            println!("cannot auto-update ({reason}); run:\n  {command}");
        }
    }
    Ok(())
}

impl Cmd {
    /// Whether the global `--node` applies: only the commands that talk to a daemon. No `_`
    /// arm on purpose, so a new subcommand has to decide here.
    fn takes_node(&self) -> bool {
        match self {
            Cmd::New { .. }
            | Cmd::Open { .. }
            | Cmd::Attach { .. }
            | Cmd::Ls { .. }
            | Cmd::Rm { .. }
            | Cmd::SetId { .. }
            | Cmd::Id { .. }
            | Cmd::Log { .. }
            | Cmd::Prompt { .. }
            | Cmd::Signal { .. }
            | Cmd::Halt { .. }
            | Cmd::Pipelines { cmd: None }
            | Cmd::Run { .. }
            | Cmd::Runs { .. } => true,
            Cmd::Init { .. }
            | Cmd::Notify { .. }
            | Cmd::Hook { .. }
            | Cmd::Hooks { .. }
            | Cmd::Handoff { .. }
            | Cmd::Move { .. }
            | Cmd::Pipelines {
                cmd: Some(PipelinesCmd::Trust { .. }),
            }
            | Cmd::Triggers { .. }
            | Cmd::Queue { .. }
            | Cmd::Node { .. }
            | Cmd::NodeInfo
            | Cmd::Daemon { .. }
            | Cmd::Doctor { .. }
            | Cmd::Update { .. } => false,
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    // the env is read once here; the client's own daemon socket (`Connection::connect`,
    // `connect_or_spawn`) follows the same env in protocol
    let home = protoagent_core::paths::home();
    let remote = cli.node.is_some();
    if let Some(id) = &cli.node {
        if protoagent_protocol::client::ctl_sock_path().is_some() {
            bail!("--node is not allowed from a step session");
        }
        if !cli.command.takes_node() {
            bail!("this command does not take --node");
        }
        open_node(&home, id)?;
    }
    let given_wd = cli.workdir.clone();
    let wd = cli.workdir.unwrap_or_else(cwd);
    let connect = connect_with_daemon_autostart;
    match cli.command {
        Cmd::Init { name, description } => init(&home, name, description),
        Cmd::Update { check, version } => update_cmd(check, version),
        Cmd::New {
            agent,
            name,
            dir,
            no_attach,
            worktree,
            role,
        } => new(
            &home,
            agent,
            name,
            dir.unwrap_or(wd),
            no_attach,
            worktree,
            role,
            remote,
        ),
        Cmd::Open { name, no_attach } => open(&mut connect()?, &wd, &name, no_attach),
        Cmd::Attach { name } => attach(&mut connect()?, &wd, &name),
        Cmd::Ls { all: true, json } => ls_projects(&mut connect()?, json),
        Cmd::Ls { all: false, json } => ls(&mut connect()?, &wd, json),
        Cmd::Rm { name } => rm(&mut connect()?, &wd, &name),
        Cmd::SetId { name, session_id } => set_id(&mut connect()?, &wd, &name, session_id),
        Cmd::Id { name } => id(&mut connect()?, &wd, &name),
        Cmd::Log { name } => log(connect()?, &wd, &name),
        Cmd::Prompt { name, text } => {
            let mut conn = connect()?;
            let a = find_assignment(&mut conn, &wd, &name)?;
            conn.session_prompt(&a.id, &text, Vec::new())
        }
        Cmd::Doctor { session, json } => doctor(&home, session.as_deref(), json),
        Cmd::Signal { name, sig } => signal(&mut connect()?, &wd, &name, sig),
        Cmd::Halt { to } => halt(&mut connect()?, to.as_deref()),
        Cmd::Notify { .. } | Cmd::Hook { .. } => Ok(()), // handled in main: always exit 0
        Cmd::Hooks { cmd } => hooks_cmd(cmd),
        Cmd::Handoff {
            blocked,
            verdict,
            findings,
            findings_file,
        } => handoff(blocked, verdict, findings, findings_file),
        Cmd::Pipelines { cmd: None } => {
            print_json(&connect()?.pipelines(&wd).map_err(pipeline_err)?)
        }
        Cmd::Pipelines {
            cmd: Some(PipelinesCmd::Trust { name }),
        } => pipelines_trust_cmd(&home, Path::new(&abs_path(&wd)?), &name),
        Cmd::Triggers { cmd } => triggers_cmd(&home, Path::new(&abs_path(&wd)?), &cmd),
        Cmd::Queue { dir, cmd } => {
            let queue_wd = resolve_queue_workdir(given_wd.as_deref(), &wd)?;
            queue_cmd(&home, &queue_wd, dir.as_deref(), &cmd)
        }
        Cmd::Runs { stats } => {
            let v = connect()?.runs(&wd).map_err(pipeline_err)?;
            if stats {
                let runs: Vec<protoagent_core::pipeline::Run> = serde_json::from_value(v)?;
                let m = protoagent_core::pipeline::metrics::aggregate(&runs);
                print_json(&serde_json::to_value(m)?)
            } else {
                print_json(&v)
            }
        }
        Cmd::Run {
            args,
            task_file,
            ticket,
            trust,
            headless: _,
            no_headless,
        } => run_cmd(
            &mut connect()?,
            &wd,
            &args,
            task_file,
            ticket,
            trust,
            !no_headless,
        ),
        Cmd::Move { name, from, dest } => move_cmd(&home, given_wd, &name, &from, dest),
        Cmd::Node { cmd } => node_cmd(&home, cmd),
        Cmd::NodeInfo => node_info(),
        Cmd::Daemon { restart } => daemon(restart),
    }
}

/// `init` always works on the current folder: `--workdir` is not for it.
fn init(home: &Path, name: Option<String>, description: Option<String>) -> Result<()> {
    use anyhow::Context;
    let wd = cwd();
    let old = if protoagent_core::store::project_exists(&wd) {
        Some(
            protoagent_core::store::project_load(&wd)
                .with_context(|| format!("read existing .protoagent/project.json in {wd}"))?,
        )
    } else {
        None
    };
    let name = name
        .or_else(|| old.as_ref().map(|i| i.name.clone()))
        .unwrap_or_default();
    let description = description
        .or_else(|| old.map(|i| i.description))
        .unwrap_or_default();
    let info = project_init(&wd, &name, &description)?;
    println!("initialized protoagent project \"{}\" in {wd}", info.name);
    protoagent_core::store::recent_add(home, &abs_path(&wd)?, &info)?;
    Ok(())
}

/// Connects only after the local checks, so a missing `init` fails without a daemon.
#[allow(clippy::too_many_arguments)] // one per `new` flag
fn new(
    home: &Path,
    agent: String,
    name: Option<String>,
    workdir: String,
    no_attach: bool,
    worktree: bool,
    role: Option<String>,
    remote: bool,
) -> Result<()> {
    // a path on the node is checked by the node's daemon
    let workdir = if remote {
        workdir
    } else {
        if !project_exists(&workdir) {
            bail!("no .protoagent in {workdir} — run `protoagent init` first");
        }
        // the daemon has its own cwd: send an absolute path
        abs_path(&workdir)?
    };
    let mut conn = connect_with_daemon_autostart()?;
    let role = match role {
        Some(key) => {
            let roles =
                protoagent_core::client::daemon::project(&mut conn, &workdir, false, false)?.roles;
            Some(
                roles
                    .into_iter()
                    .find(|r| r.id == key || r.name == key)
                    .ok_or_else(|| anyhow::anyhow!("no role `{key}` in {workdir}"))?,
            )
        }
        None => None,
    };
    let agent = role.as_ref().map_or(agent, |r| r.agent.clone());
    if protoagent_core::profiles::Profile::builtin(&agent)
        .is_some_and(|p| !protoagent_core::profiles::pickable(&p))
    {
        bail!("`{agent}` runs pipeline steps only; pick another agent");
    }
    let short = new_short();
    let spec = if let Some(r) = &role {
        protoagent_protocol::NewAssignment {
            // without -n the role's name, made unique by the daemon
            name: name.unwrap_or_else(|| r.name.clone()),
            ..r.assignment()
        }
    } else {
        let name = name.unwrap_or_else(|| format!("{agent}-{short}"));
        let caps = protoagent_core::agent::AgentKind::from_name(&agent).caps();
        protoagent_protocol::NewAssignment {
            name,
            agent: agent.clone(),
            // match UI default: claude/agy without permission prompts
            args: match caps.permissions.filter(|_| caps.default_bypass) {
                Some(p) => vec![p.bypass.into()],
                None => Vec::new(),
            },
            worktree,
            ..Default::default()
        }
    };
    // without an explicit id, the daemon finds it via background discovery
    let a = protoagent_core::client::daemon::new_assignment(&mut conn, &workdir, spec, true, None)?;
    println!("launched {agent} session \"{}\" ({})", a.name, a.id);
    if let Some(r) = &role {
        // the session runs either way; a lost "last run" is not worth failing for
        if let Err(e) = protoagent_core::client::daemon::role_mark_run(&mut conn, &workdir, &r.id) {
            if !remote && protoagent_protocol::is_unknown_request(&e) {
                let _ = protoagent_core::roles::mark_run(&workdir, &r.id);
            }
        }
    }
    if !remote {
        let info = protoagent_core::store::project_load(&workdir)?;
        protoagent_core::store::recent_add(home, &workdir, &info)?;
    }
    if !a.worktree.is_empty() {
        println!("worktree {} on branch {}", a.worktree, a.branch);
    }

    if !no_attach {
        run_attach(&a.id)?;
    }
    Ok(())
}

fn open(conn: &mut Connection, wd: &str, name: &str, no_attach: bool) -> Result<()> {
    let a = protoagent_core::client::daemon::open_assignment(conn, wd, name)?;
    if !no_attach {
        run_attach(&a.id)?;
    }
    Ok(())
}

fn attach(conn: &mut Connection, wd: &str, name: &str) -> Result<()> {
    let a = find_assignment(conn, wd, name)?;
    conn.ensure(
        &a.id,
        &a.agent,
        &a.workdir,
        Some(a.agent_session_id.clone()),
    )?;
    run_attach(&a.id)
}

/// `ls --all`: the recents as the daemon reads them, in the old `recent.json` shape.
fn ls_projects(conn: &mut Connection, json: bool) -> Result<()> {
    let rec: Vec<protoagent_core::store::RecentEntry> =
        protoagent_core::client::daemon::projects(conn)?
            .into_iter()
            .filter(|p| !p.general)
            .map(|p| protoagent_core::store::RecentEntry {
                path: p.path,
                name: p.name,
                description: p.description,
                last_opened: p.last_opened,
            })
            .collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&rec)?);
        return Ok(());
    }
    let hdr = ("NAME", "AGENT", "STATUS", "FOLDER");
    println!("{:<16} {:<9} {:<10} {}", hdr.0, hdr.1, hdr.2, hdr.3);
    for e in &rec {
        println!("{:<16} {:<9} {:<10} {}", e.name, "-", "-", e.path);
    }
    Ok(())
}

/// `ls`: the assignments of the project at `wd`.
fn ls(conn: &mut Connection, wd: &str, json: bool) -> Result<()> {
    let assignments = protoagent_core::client::daemon::assignments(conn, wd)?;
    let infos = conn.list()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&assignments)?);
        return Ok(());
    }
    let hdr = ("NAME", "AGENT", "STATUS", "SESSION ID", "UPDATED");
    println!(
        "{:<16} {:<9} {:<10} {:<18} {}",
        hdr.0, hdr.1, hdr.2, hdr.3, hdr.4
    );
    for a in &assignments {
        let status = a.effective_status(&infos);
        let sid = short_sid(&a.agent_session_id);
        println!(
            "{:<16} {:<9} {:<10} {:<18} {}",
            a.name, a.agent, status, sid, a.updated_at
        );
    }
    Ok(())
}

/// The `ls` column: 16 chars and `…`; by chars, since `set-id` takes any string.
fn short_sid(sid: &str) -> String {
    if sid.is_empty() {
        return "-".into();
    }
    match sid.char_indices().nth(16) {
        Some((cut, _)) => format!("{}…", &sid[..cut]),
        None => sid.into(),
    }
}

fn rm(conn: &mut Connection, wd: &str, name: &str) -> Result<()> {
    let a = protoagent_core::client::daemon::delete_assignment(conn, wd, name)?;
    println!("deleted {}", a.name);
    if !a.worktree.is_empty() {
        println!(
            "worktree kept (uncommitted or unmerged work): {} on branch {}",
            a.worktree, a.branch
        );
    }
    Ok(())
}

fn set_id(conn: &mut Connection, wd: &str, name: &str, session_id: String) -> Result<()> {
    let patch = protoagent_protocol::AssignmentPatch {
        agent_session_id: Some(session_id),
        ..Default::default()
    };
    let a = protoagent_core::client::daemon::update_assignment(conn, wd, name, patch)?;
    println!("linked {} -> {}", a.name, a.agent_session_id);
    Ok(())
}

fn id(conn: &mut Connection, wd: &str, name: &str) -> Result<()> {
    println!("{}", find_assignment(conn, wd, name)?.agent_session_id);
    Ok(())
}

/// `log`: the session's output without raw mode, until the session ends.
fn log(mut conn: Connection, wd: &str, name: &str) -> Result<()> {
    use protoagent_protocol::client::AttachEvent;
    let a = find_assignment(&mut conn, wd, name)?;
    let mut stream =
        conn.attach_mode(&a.id, 0, false, protoagent_protocol::AttachMode::ReadOnly)?;
    let mut stdout = std::io::stdout();
    loop {
        match stream.pump(&mut stdout) {
            Ok(Some(AttachEvent::Status { .. })) => break,
            Ok(Some(_)) => continue, // TailEnd, Size, Gap: keep streaming immediately
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(8)),
            Err(e) => {
                // Stop cleanly on channel disconnect (daemon closed the stream) or broken stdout pipe.
                let clean = protoagent_protocol::client::is_connection_closed(&e)
                    || e.downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe);
                if clean {
                    break;
                }
                return Err(e);
            }
        }
    }
    Ok(())
}

fn signal(conn: &mut Connection, wd: &str, name: &str, sig: i32) -> Result<()> {
    let a = find_assignment(conn, wd, name)?;
    conn.signal(&a.id, sig)?;
    println!("signal {sig} → {name}");
    Ok(())
}

fn node_info() -> Result<()> {
    let info = protoagent_core::client::nodes::NodeInfo::here()?;
    println!("{}", serde_json::to_string(&info)?);
    Ok(())
}

/// `halt [on|off]`: switches when asked, then prints the daemon's state.
fn halt(c: &mut Connection, to: Option<&str>) -> Result<()> {
    if let Some(to) = to {
        c.call_halt(to == "on")?;
    }
    let data = c.call(&protoagent_protocol::Request::Health)?.data;
    let h: protoagent_protocol::Health = serde_json::from_value(data.unwrap_or_default())?;
    println!(
        "{}",
        match h.halted {
            true => "halted: no session starts until `protoagent halt off`",
            false => "running: sessions can start",
        }
    );
    Ok(())
}

fn daemon(restart: bool) -> Result<()> {
    if restart {
        protoagent_protocol::client::restart_daemon()?;
        println!("daemon restarted; running sessions resume");
        return Ok(());
    }
    // the daemon is a separate protoagentd binary (next to the cli)
    let daemon_bin = protoagent_protocol::client::sibling_bin("protoagentd")?;
    std::process::Command::new(daemon_bin).status()?;
    Ok(())
}

fn run_attach(assignment_id: &str) -> Result<()> {
    use crossterm::event::{Event as CtEvent, KeyCode, KeyEventKind, KeyModifiers};

    let stream = connect_with_daemon_autostart()?.attach(assignment_id)?;

    crossterm::terminal::enable_raw_mode()?;

    let (tx, rx) = std::sync::mpsc::channel::<AttachInput>();
    std::thread::spawn(move || loop {
        match crossterm::event::read() {
            Ok(CtEvent::Key(k)) if k.kind == KeyEventKind::Press => {
                if k.modifiers.contains(KeyModifiers::CONTROL)
                    && k.modifiers.contains(KeyModifiers::SHIFT)
                {
                    continue; // leave copy to the terminal app? v1: ignore
                }
                let msg: Option<AttachInput> = match k.code {
                    KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        Some(AttachInput::Data(vec![0x03]))
                    }
                    KeyCode::Char(']') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        None // detach signal
                    }
                    KeyCode::Char(c) => {
                        if k.modifiers.contains(KeyModifiers::CONTROL) {
                            let b = (c.to_ascii_uppercase() as u8) & 0x1f;
                            Some(AttachInput::Data(vec![b]))
                        } else {
                            let mut buf = [0u8; 4];
                            Some(AttachInput::Data(
                                c.encode_utf8(&mut buf).as_bytes().to_vec(),
                            ))
                        }
                    }
                    KeyCode::Enter => Some(AttachInput::Data(b"\r".to_vec())),
                    KeyCode::Backspace => Some(AttachInput::Data(b"\x7f".to_vec())),
                    KeyCode::Tab => Some(AttachInput::Data(b"\t".to_vec())),
                    KeyCode::Esc => Some(AttachInput::Data(b"\x1b".to_vec())),
                    KeyCode::Up => Some(AttachInput::Data(b"\x1b[A".to_vec())),
                    KeyCode::Down => Some(AttachInput::Data(b"\x1b[B".to_vec())),
                    KeyCode::Right => Some(AttachInput::Data(b"\x1b[C".to_vec())),
                    KeyCode::Left => Some(AttachInput::Data(b"\x1b[D".to_vec())),
                    KeyCode::Home => Some(AttachInput::Data(b"\x1b[H".to_vec())),
                    KeyCode::End => Some(AttachInput::Data(b"\x1b[F".to_vec())),
                    _ => None,
                };
                match msg {
                    Some(m) => {
                        if tx.send(m).is_err() {
                            return;
                        }
                    }
                    None => return, // Ctrl-] — detach
                }
            }
            Ok(CtEvent::Resize(c, r)) => {
                let _ = tx.send(AttachInput::Resize(c, r));
            }
            _ => {}
        }
    });

    let result = attach_loop(assignment_id, stream, &rx);

    crossterm::terminal::disable_raw_mode()?;
    println!("\r\n[protoagent] detached — session continues running in the background");
    result
}

enum AttachInput {
    Data(Vec<u8>),
    Resize(u16, u16),
}

fn format_attach_status(status: &str, exit_code: i32) -> String {
    if let Some(sig) = protoagent_protocol::exit_signal_name(exit_code) {
        format!("[protoagent] session: {status} ({sig})")
    } else if exit_code < protoagent_protocol::EXIT_UNKNOWN {
        format!(
            "[protoagent] session: {status} (signal {})",
            exit_code.unsigned_abs()
        )
    } else {
        format!("[protoagent] session: {status} (exit code {exit_code})")
    }
}

fn attach_loop(
    assignment_id: &str,
    mut stream: protoagent_protocol::client::AttachStream,
    rx: &std::sync::mpsc::Receiver<AttachInput>,
) -> Result<()> {
    use protoagent_protocol::client::AttachEvent;
    let mut stdout = std::io::stdout();
    // this terminal's size, and the PTY's when another client resized it since
    let mut own = crossterm::terminal::size().unwrap_or((80, 24));
    let mut pty = own;
    loop {
        loop {
            match rx.try_recv() {
                Ok(AttachInput::Data(d)) => {
                    // a terminal cannot take the PTY's size: typing here takes the PTY back
                    if pty != own {
                        let _ = stream.send_resize(own.0, own.1);
                        pty = own;
                    }
                    let _ = stream.send_input(&d);
                }
                Ok(AttachInput::Resize(c, r)) => {
                    own = (c, r);
                    let _ = stream.send_resize(c, r);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                // input stream closed — Ctrl-] pressed
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        match stream.pump(&mut stdout) {
            Ok(Some(AttachEvent::Status { status, exit_code })) => {
                println!("\r\n{}", format_attach_status(&status, exit_code));
                return Ok(());
            }
            // cursor expired — full tail follows: clear screen
            Ok(Some(AttachEvent::Gap { .. })) => {
                let _ = std::io::Write::write_all(&mut stdout, b"\x1b[2J\x1b[H");
            }
            Ok(Some(AttachEvent::Size { cols, rows })) => pty = (cols, rows),
            Ok(_) => {}
            // disconnected (fell behind stream / daemon restart) — reconnect from cursor
            Err(_) => match reattach(assignment_id, stream.cursor, rx) {
                Some(s) => {
                    stream = s;
                    // reattach dropped the resizes queued while away and adopts the daemon's initial Size
                    own = crossterm::terminal::size().unwrap_or(own);
                }
                None => return Ok(()),
            },
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
}

/// Reconnect from the same cursor; returns None if Ctrl-] was pressed while waiting.
fn reattach(
    assignment_id: &str,
    cursor: u64,
    rx: &std::sync::mpsc::Receiver<AttachInput>,
) -> Option<protoagent_protocol::client::AttachStream> {
    print!("\r\n[protoagent] connection lost — reconnecting…\r\n");
    loop {
        let attached =
            connect_with_daemon_autostart().and_then(|c| c.attach_at(assignment_id, cursor));
        if let Ok(mut stream) = attached {
            stream.cursor = cursor;
            return Some(stream);
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        // keys typed while away are dropped, not replayed into the agent on return
        loop {
            match rx.try_recv() {
                Ok(_) => {}
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return None,
            }
        }
    }
}

fn doctor(home: &Path, session: Option<&str>, json: bool) -> Result<()> {
    let logs = protoagent_core::paths::logs_dir(home);
    let sock = protoagent_core::paths::daemon_sock(home);
    let mut flushed_live = false;
    let daemon_reachable = match Connection::connect() {
        Ok(mut conn) => {
            if let Some(s) = session {
                if !s.is_empty()
                    && !s.contains('/')
                    && !s.contains('\\')
                    && !s.contains('\0')
                    && !s.contains("..")
                {
                    flushed_live = conn.flush_wire_ring(Some(s)).unwrap_or(false);
                }
            } else {
                flushed_live = conn.flush_wire_ring(None).unwrap_or(false);
            }
            true
        }
        Err(_) => false,
    };

    let wire_files: Vec<std::path::PathBuf> = if let Some(s) = session {
        if s.is_empty()
            || s.contains('/')
            || s.contains('\\')
            || s.contains('\0')
            || s.contains("..")
        {
            bail!("invalid session name: {s}");
        }
        let p = logs.join(format!("{s}.wire.jsonl"));
        if !p.exists() {
            bail!("no wire diagnostic dump found at {}", p.display());
        }
        vec![p]
    } else {
        let mut found = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&logs) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(".wire.jsonl"))
                {
                    found.push(p);
                }
            }
        }
        found.sort();
        found
    };

    if json {
        let mut dumps = Vec::with_capacity(wire_files.len());
        for p in &wire_files {
            let content = std::fs::read_to_string(p).unwrap_or_default();
            let lines: Vec<&str> = content.lines().collect();
            let bytes = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .strip_suffix(".wire.jsonl")
                .unwrap_or_default();
            dumps.push(serde_json::json!({
                "session": name,
                "path": p.display().to_string(),
                "bytes": bytes,
                "lines": lines.len(),
                "frames": lines,
            }));
        }
        print_json(&serde_json::json!({
            "home": home.display().to_string(),
            "logs_dir": logs.display().to_string(),
            "daemon_sock": sock.display().to_string(),
            "daemon_reachable": daemon_reachable,
            "flushed_live": flushed_live,
            "wire_dumps": dumps,
        }))?;
        return Ok(());
    }

    println!("home:             {}", home.display());
    println!("logs_dir:         {}", logs.display());
    println!(
        "daemon:           {} ({})",
        if daemon_reachable {
            "reachable"
        } else {
            "unreachable"
        },
        sock.display()
    );
    if daemon_reachable {
        println!(
            "live_wire_flush:  {}",
            if flushed_live {
                "flushed"
            } else {
                "unsupported by daemon"
            }
        );
    }
    if wire_files.is_empty() {
        println!("wire diagnostics: none");
        return Ok(());
    }
    println!("wire diagnostics: {}", wire_files.len());
    for p in &wire_files {
        let bytes = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let content = std::fs::read_to_string(p).unwrap_or_default();
        let line_count = content.lines().count();
        println!(
            "--- {} ({} bytes, {} frames) ---",
            p.display(),
            bytes,
            line_count
        );
        for line in content.lines() {
            println!("{line}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn takes_node(args: &[&str]) -> bool {
        let argv = std::iter::once(&"protoagent").chain(args);
        Cli::try_parse_from(argv)
            .expect("valid args")
            .command
            .takes_node()
    }

    #[test]
    fn node_only_for_daemon_commands() {
        for args in [
            &["new"][..],
            &["open", "x"],
            &["attach", "x"],
            &["ls"],
            &["rm", "x"],
            &["set-id", "x", "y"],
            &["id", "x"],
            &["log", "x"],
            &["signal", "x"],
            &["pipelines"],
            &["run", "p", "t"],
            &["runs"],
        ] {
            assert!(takes_node(args), "{args:?}");
        }
        for args in [
            &["init"][..],
            &["notify"],
            &["hooks", "list"],
            &["hooks", "config", "gemini"],
            &["handoff"],
            &["pipelines", "trust", "p"],
            &["triggers", "check"],
            &["triggers", "trust"],
            &["queue", "ls"],
            &["node", "ls"],
            &["node-info"],
            &["daemon"],
            &["doctor"],
        ] {
            assert!(!takes_node(args), "{args:?}");
        }
    }

    #[test]
    fn short_sid_cuts_by_chars() {
        assert_eq!(short_sid(""), "-");
        assert_eq!(short_sid("0123456789abcdef"), "0123456789abcdef");
        assert_eq!(short_sid("0123456789abcdefX"), "0123456789abcdef…");
        // byte 16 falls inside a two-byte char: this used to panic
        assert_eq!(short_sid("aжжжжжжжжжжжжжжжжж"), "aжжжжжжжжжжжжжжж…");
    }

    #[test]
    fn doctor_rejects_traversal_and_reads_wire_dumps() {
        let home = std::env::temp_dir().join(format!("pa-cli-doctor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let logs = protoagent_core::paths::logs_dir(&home);
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("s1.wire.jsonl"),
            "{\"ts_ms\":1,\"dir\":\"in\",\"frame\":\"{\\\"ok\\\":true}\"}\n",
        )
        .unwrap();

        assert!(doctor(&home, Some("../evil"), false).is_err());
        assert!(doctor(&home, Some("missing"), false).is_err());
        assert!(doctor(&home, None, false).is_ok());
        assert!(doctor(&home, Some("s1"), true).is_ok());

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn wave_status_tag_formats_waiting_and_all_states() {
        use protoagent_core::pipeline::waves::WaveStatus;
        assert_eq!(wave_status_tag(&WaveStatus::Skipped), "skip");
        assert_eq!(wave_status_tag(&WaveStatus::Pending), "pending");
        assert_eq!(
            wave_status_tag(&WaveStatus::Running {
                run_id: "r1".into(),
                waiting: true,
            }),
            "waiting"
        );
        assert_eq!(
            wave_status_tag(&WaveStatus::Running {
                run_id: "r1".into(),
                waiting: false,
            }),
            "running"
        );
        assert_eq!(
            wave_status_tag(&WaveStatus::Paused {
                run_id: "r1".into(),
            }),
            "paused"
        );
        assert_eq!(
            wave_status_tag(&WaveStatus::Done {
                run_id: "r1".into(),
            }),
            "done"
        );
        assert_eq!(
            wave_status_tag(&WaveStatus::Failed {
                run_id: "r1".into(),
            }),
            "failed"
        );
        assert_eq!(
            wave_status_tag(&WaveStatus::Aborted {
                run_id: "r1".into(),
            }),
            "aborted"
        );
    }

    #[test]
    fn format_attach_status_formats_signals_and_exit_codes() {
        assert_eq!(
            format_attach_status("stopped", -2),
            "[protoagent] session: stopped (SIGINT)"
        );
        assert_eq!(
            format_attach_status("stopped", 130),
            "[protoagent] session: stopped (SIGINT)"
        );
        assert_eq!(
            format_attach_status("failed", -9),
            "[protoagent] session: failed (SIGKILL)"
        );
        assert_eq!(
            format_attach_status("failed", 137),
            "[protoagent] session: failed (SIGKILL)"
        );
        assert_eq!(
            format_attach_status("failed", -42),
            "[protoagent] session: failed (signal 42)"
        );
        assert_eq!(
            format_attach_status("failed", i32::MIN),
            "[protoagent] session: failed (signal 2147483648)"
        );
        assert_eq!(
            format_attach_status("stopped", -1),
            "[protoagent] session: stopped (exit code -1)"
        );
        assert_eq!(
            format_attach_status("failed", -1),
            "[protoagent] session: failed (exit code -1)"
        );
        assert_eq!(
            format_attach_status("failed", 129),
            "[protoagent] session: failed (SIGHUP)"
        );
        assert_eq!(
            format_attach_status("stopped", 0),
            "[protoagent] session: stopped (exit code 0)"
        );
        assert_eq!(
            format_attach_status("failed", 1),
            "[protoagent] session: failed (exit code 1)"
        );
    }
}
