//! Session start: profile command line, PTY spawn and session id discovery.

use super::*;

impl Manager {
    pub(super) fn spawn_session(
        &self,
        name: &str,
        profile: &Profile,
        workdir: &str,
        session_id: &str,
        env: BTreeMap<String, String>,
        fork_from: Option<&str>,
    ) -> anyhow::Result<SessionInfo> {
        // every caller holds `spawn_lock`, as `halt` does while it writes the file
        self.refuse_if_halted()?;
        if let Ok(s) = self.reg.get(name) {
            if s.status() == Status::Running {
                anyhow::bail!("session \"{name}\" already running");
            }
        }

        let assignment =
            protoagent_core::store::read_assignment(std::path::Path::new(workdir), name);
        // `workdir` keys the assignment file; the agent (and its conversation store) lives in cwd
        let cwd = assignment
            .as_ref()
            .map_or(workdir.to_string(), |a| a.cwd().to_string());
        let (session_id, cmdline, first_input) =
            build_command(profile, session_id, fork_from, assignment.as_ref(), |sid| {
                protoagent_core::detect::session_exists(profile, &cwd, sid)
            })?;
        let headless = assignment.as_ref().is_some_and(|a| a.headless);
        // the CLI takes no lock: two processes on one conversation silently fork its transcript
        if !session_id.is_empty() {
            let sessions = self.reg.sessions.lock().unwrap();
            if let Some(other) = sessions.values().find(|s| {
                s.name != name
                    && s.status() == Status::Running
                    && s.info.lock().unwrap().agent_session_id == session_id
            }) {
                anyhow::bail!(
                    "agent session {session_id} is already running in \"{}\"",
                    other.name
                );
            }
            drop(sessions);
            // the same conversation open outside the daemon (a terminal, an IDE)
            if let Some(host) = protoagent_core::detect::live_sessions()
                .get(&session_id)
                .filter(|h| h.as_str() != "protoagent")
            {
                anyhow::bail!("agent session {session_id} is already open in {host}");
            }
        }

        let mut merged_env: BTreeMap<String, String> = BTreeMap::new();
        for (k, v) in &profile.env {
            merged_env.insert(k.clone(), v.clone());
        }
        for (k, v) in env {
            merged_env.insert(k, v);
        }
        // agent hooks (`protoagent notify`) report for this session, to this daemon: its home
        // need not be the one the env names (a test's Manager)
        merged_env.insert("PROTOAGENT_SESSION".into(), name.to_string());
        merged_env.insert(
            "PROTOAGENT_HOME".into(),
            self.reg.home.to_string_lossy().into_owned(),
        );

        // id is unknown and the profile does not assign it (opencode) — snapshot before launch
        let discover_from = session_id
            .is_empty()
            .then(|| protoagent_core::detect::snapshot(profile, &cwd))
            .filter(|_| profile.detect.kind != protoagent_core::profiles::DetectKind::None);
        let echo =
            Arc::<crate::lock_order::Ranked<Vec<u8>, { crate::lock_order::ECHO }>>::default();
        let child = if headless {
            if matches!(
                protoagent_core::agent::AgentKind::for_profile(profile),
                protoagent_core::agent::AgentKind::Claude
            ) {
                merged_env.insert("CLAUDE_CODE_ENTRYPOINT".into(), "sdk-protoagent".into());
                // file checkpoints, which `rewind_files` restores (checked live)
                merged_env.insert(
                    "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING".into(),
                    "true".into(),
                );
            }
            std::fs::create_dir_all(&self.reg.logs_dir)?;
            let mut file = std::fs::File::create(self.reg.logs_dir.join(format!("{name}.stderr")))?;
            const MAX_STDERR_FILE_BYTES: u64 = 16 * 1024 * 1024;
            let mut stderr_written = 0u64;
            let lines = Arc::clone(&echo);
            PtyChild::spawn_pipes(&cmdline, &cwd, &merged_env, move |line| {
                use std::io::Write;
                // shortcut: a stderr line waits for the agent's next stdout line to show,
                // fine while every warning comes before a reply; flush on a timer if not
                if stderr_written < MAX_STDERR_FILE_BYTES {
                    let room = (MAX_STDERR_FILE_BYTES - stderr_written) as usize;
                    let slice = &line[..line.len().min(room)];
                    if file.write_all(slice).is_ok() {
                        stderr_written += slice.len() as u64;
                    }
                }
                let ndjson = protoagent_core::feed::stderr_line(line);
                crate::registry::push_bounded_echo(
                    &mut lines.lock().unwrap(),
                    ndjson.as_bytes(),
                    crate::registry::MAX_ECHO_BYTES,
                );
            })?
        } else {
            PtyChild::spawn(&cmdline, &cwd, &merged_env, 80, 24)?
        };
        if let Some(line) = &first_input {
            if let Err(e) = child.write(line.as_bytes()) {
                child.kill();
                return Err(e.into());
            }
        }

        // a new run replaces the session's info: the user's colour stays
        let color = (self.reg.get(name).ok()).and_then(|s| s.info.lock().unwrap().color);
        let info = SessionInfo {
            id: protoagent_core::store::new_id(),
            name: name.to_string(),
            cmd: cmdline.clone(),
            workdir: workdir.to_string(),
            cwd: if cwd == workdir {
                String::new()
            } else {
                cwd.clone()
            },
            status: Status::Running,
            exit_code: 0,
            pid: child.pid,
            started_at: protoagent_protocol::now_rfc3339(),
            finished_at: String::new(),
            profile: Some(profile.name.clone()),
            assignment_id: Some(name.to_string()),
            agent_session_id: session_id.clone(),
            mem_limit: session_budgets(profile, assignment.as_ref())
                .memory_max
                .filter(|m| protoagent_core::budgets::parse_size(m).is_some())
                .unwrap_or_default(),
            color,
            ..Default::default()
        };
        let session = Arc::new(Session {
            detect_dir: profile.detect.dir.clone(),
            detect_db: profile.detect.db.clone(),
            headless,
            kind: protoagent_core::agent::AgentKind::for_profile(profile),
            echo,
            ..Session::new(
                name,
                &profile.name,
                &cmdline,
                info,
                Some(child),
                &self.reg.logs_dir,
            )
        });

        // queued before the reader starts: the first message comes before any output
        if let Some(line) = &first_input {
            session.queue_echo(line.as_bytes());
        }
        // the child is cloned out: `spawn_reader` reads `info`, and the lock order is
        // info, then child (`Registry` doc comment)
        let child = session.child.lock().unwrap().clone();
        if let Some(child) = child.as_ref() {
            if let Err(e) = self.spawn_reader(&session, child, profile) {
                // nothing would drain its PTY and the session is not registered: stop the agent
                child.kill();
                return Err(e);
            }
        }

        self.reg
            .sessions
            .lock()
            .unwrap()
            .insert(name.to_string(), Arc::clone(&session));
        // synchronous: a crash right after a start must still find this session on disk
        // (persist() writes nothing during shutdown; neither does this)
        if !self.reg.shutdown.load(std::sync::atomic::Ordering::SeqCst) {
            self.reg.persist_now();
        }
        if let Some(marker) = discover_from {
            self.spawn_discovery(&session, profile.clone(), marker, cwd);
        }
        Ok(session.snapshot())
    }

    /// Background session id discovery (for all clients and for resume-on-start).
    /// An agent may create the session only after the first request — wait up to 10 min.
    /// Found id → written to the session (sessions.json) and to the assignment file.
    pub(super) fn spawn_discovery(
        &self,
        session: &Arc<Session>,
        profile: Profile,
        marker: protoagent_core::detect::Marker,
        cwd: String,
    ) {
        let name = session.name.clone();
        let session = Arc::clone(session);
        let reg = self.reg.clone();
        let mgr_assign_lock = Arc::clone(&self.assign_lock);
        let spawned = std::thread::Builder::new()
            .name(format!("discover-{}", session.name))
            .spawn(move || {
                let workdir = session.workdir.to_string_lossy().to_string();
                let deadline = std::time::Instant::now() + Duration::from_secs(600);
                let store = protoagent_core::store::Store::open_in(&reg.home, &workdir).ok();
                let mut marker = marker;
                // a new file might belong to a concurrent launch's conversation —
                // skip that id and keep looking
                let sid = loop {
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    let Ok(sid) = protoagent_core::detect::discover_until(
                        &profile,
                        &cwd,
                        &marker,
                        left,
                        || {
                            reg.shutdown.load(Ordering::Relaxed)
                                || session.status() != Status::Running
                                || !session.info.lock().unwrap().agent_session_id.is_empty()
                                || !reg
                                    .get(&session.name)
                                    .is_ok_and(|cur| Arc::ptr_eq(&cur, &session))
                        },
                    ) else {
                        return;
                    };
                    let taken = reg.sid_taken(&sid, &session.name)
                        || store.as_ref().is_some_and(|st| {
                            st.list().unwrap_or_default().iter().any(|o| {
                                o.agent_session_id == sid
                                    && o.id != session.name
                                    && o.name != session.name
                            })
                        });
                    if !taken {
                        break sid;
                    }
                    marker.known.push(sid);
                };
                // the session might have been recreated in the meantime (ensure) — write to the current one
                if let Ok(cur) = reg.get(&session.name) {
                    let mut info = cur.info.lock().unwrap();
                    if info.agent_session_id.is_empty() {
                        info.agent_session_id = sid.clone();
                    }
                }
                reg.persist();
                if let Some(store) = store {
                    let _guard = mgr_assign_lock.lock().unwrap();
                    if let Ok(mut a) = store.get(&session.name) {
                        if a.agent_session_id.is_empty() {
                            a.agent_session_id = sid;
                            let _ = store.save(&a);
                            reg.projects_changed();
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            dwarn!("daemon", "{name}: discovery thread did not start: {e}");
        }
    }
}

/// The command line of a session start, the agent session id it runs under (empty: not
/// known yet, discovery finds it) and what to write to its stdin first (a headless agent
/// takes its first message there, not as an argument). Pure: `session_exists` answers whether
/// the agent has saved that session, so no PTY or agent files are needed to test it.
fn build_command(
    profile: &Profile,
    session_id: &str,
    fork_from: Option<&str>,
    assignment: Option<&Assignment>,
    session_exists: impl Fn(&str) -> bool,
) -> anyhow::Result<(String, String, Option<String>)> {
    let kind = protoagent_core::agent::AgentKind::for_profile(profile);
    // `codex resume <id>`: an id like `--last` would be read as a flag
    anyhow::ensure!(
        kind != protoagent_core::agent::AgentKind::Codex || !session_id.starts_with('-'),
        "invalid Codex session id: {session_id:?}"
    );
    let (session_id, mut cmdline, fresh) = match fork_from {
        // fork: the agent assigns a new id, and discovery finds it
        Some(from) => {
            let mut cmd = profile.fork_cmd(from).ok_or_else(|| {
                anyhow::anyhow!("profile \"{}\" cannot fork sessions", profile.name)
            })?;
            // the conversation up to that message, it included (checked live)
            let at = assignment.map_or("", |a| a.fork_at.as_str());
            if !at.is_empty() {
                anyhow::ensure!(
                    protoagent_core::agent::AgentKind::for_profile(profile)
                        == protoagent_core::agent::AgentKind::Claude,
                    "profile \"{}\" cannot fork at a message",
                    profile.name
                );
                cmd += " --resume-session-at ";
                cmd += &protoagent_core::budgets::shell_quote(at);
            }
            (String::new(), cmd, false)
        }
        None => {
            let sid = match session_id {
                "" => profile.preassigned_id().unwrap_or_default(),
                sid => sid.to_string(),
            };
            // resume only if the agent already saved the session: a pre-assigned id
            // with no messages yet does not exist yet → plain launch with the same id
            let resume = !sid.is_empty() && session_exists(&sid);
            let cmd = if resume {
                profile.resume_cmd(&sid)
            } else {
                profile.launch_cmd(&sid)
            };
            (sid, cmd, !resume)
        }
    };
    let headless = assignment.filter(|a| a.headless);
    for arg in headless
        .map(|_| kind.headless_interactive_args())
        .into_iter()
        .flatten()
    {
        cmdline += " ";
        cmdline += arg;
    }
    // launch settings from the assignment (model, effort, prompt) — before budget wrapping
    if let Some(a) = assignment {
        cmdline += &a.cmd_suffix(fresh && headless.is_none());
    }
    let first_input = headless
        .filter(|a| fresh && !a.prompt.trim().is_empty())
        .map(|a| kind.headless_user_message(&a.prompt));
    // profile budgets (4.5.2): systemd-run/prlimit wrapper
    cmdline =
        protoagent_core::budgets::wrap_command(&cmdline, &session_budgets(profile, assignment));
    Ok((session_id, cmdline, first_input))
}

/// The profile's budgets with the session's own memory limit, if it has one. The profile's
/// `memory_high` goes with it: it could exceed the new limit.
fn session_budgets(
    profile: &Profile,
    assignment: Option<&Assignment>,
) -> protoagent_core::profiles::Budgets {
    let mut budgets = profile.budgets.clone();
    if let Some(a) = assignment.filter(|a| !a.mem_max.is_empty()) {
        budgets.memory_max = Some(a.mem_max.clone());
        budgets.memory_high = None;
    }
    budgets
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::budgets::wrap_command;
    use protoagent_core::profiles::claude_hooks;

    fn claude() -> Profile {
        Profile::builtin("claude").expect("builtin claude profile")
    }

    fn assignment() -> Assignment {
        Assignment {
            args: vec!["--model".into(), "opus".into()],
            prompt: "do it".into(),
            ..Default::default()
        }
    }

    /// The expected command line, wrapped the way this machine's budget mode wraps it.
    fn wrapped(p: &Profile, cmd: &str) -> String {
        wrap_command(cmd, &p.budgets)
    }

    /// A headless start adds the stream-json flags and takes its prompt on stdin, not as an
    /// argument; a resume sends nothing.
    #[test]
    fn a_headless_start_sends_its_prompt_on_stdin() {
        let p = claude();
        let a = Assignment {
            headless: true,
            ..assignment()
        };
        let (_, cmd, first) = build_command(&p, "abc", None, Some(&a), |_| false).unwrap();
        let flags = protoagent_core::agent::AgentKind::Claude
            .headless_interactive_args()
            .join(" ");
        assert_eq!(
            cmd,
            wrapped(
                &p,
                &format!(
                    "claude --session-id 'abc' {} {flags} '--model' 'opus'",
                    claude_hooks()
                )
            )
        );
        let line = first.expect("the prompt goes to stdin");
        let v: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(v["type"], "user");
        assert_eq!(v["message"]["content"], "do it");
        assert!(line.ends_with('\n'));
        let (_, _, resumed) = build_command(&p, "abc", None, Some(&a), |_| true).unwrap();
        assert_eq!(resumed, None);
    }

    #[test]
    fn agy_headless_start_uses_stream_json_event_format() {
        let p = Profile::builtin("agy").expect("builtin agy profile");
        let a = Assignment {
            agent: "agy".into(),
            headless: true,
            prompt: "check".into(),
            ..Default::default()
        };
        let (_, cmd, first) = build_command(&p, "", None, Some(&a), |_| false).unwrap();
        assert_eq!(
            cmd,
            wrapped(
                &p,
                "agy --input-format stream-json --output-format stream-json"
            )
        );
        let line = first.expect("the prompt goes to stdin");
        let v: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(v["event"], "user");
        assert_eq!(v["message"]["content"], "check");
    }

    #[test]
    fn the_session_memory_limit_replaces_the_profile_one() {
        let mut p = claude();
        p.budgets.memory_max = Some("8G".into());
        p.budgets.memory_high = Some("6G".into());
        let mut a = assignment();
        let kept = session_budgets(&p, Some(&a));
        assert_eq!(kept.memory_max.as_deref(), Some("8G"));
        assert_eq!(kept.memory_high.as_deref(), Some("6G"));
        a.mem_max = "2G".into();
        let own = session_budgets(&p, Some(&a));
        assert_eq!(own.memory_max.as_deref(), Some("2G"));
        assert_eq!(own.memory_high, None);
    }

    #[test]
    fn resumes_an_existing_session() {
        let p = claude();
        let (sid, cmd, _) = build_command(&p, "abc", None, None, |s| s == "abc").unwrap();
        assert_eq!(sid, "abc");
        assert_eq!(
            cmd,
            wrapped(&p, &format!("claude --resume 'abc' {}", claude_hooks()))
        );
    }

    /// From #576 (wadguk): a literal prompt after `--`, resume by a linked id, no flag-like id.
    #[test]
    fn codex_starts_with_a_literal_prompt_and_resumes_by_id() {
        let p = Profile::builtin("codex").expect("builtin codex profile");
        let hooks = protoagent_core::profiles::codex_hooks();
        let a = Assignment {
            agent: "codex".into(),
            args: vec!["--model".into(), "gpt-5-codex".into()],
            prompt: "-v review".into(),
            ..Default::default()
        };
        let (_, cmd, first) = build_command(&p, "", None, Some(&a), |_| false).unwrap();
        assert_eq!(
            cmd,
            wrapped(
                &p,
                &format!("codex --no-alt-screen {hooks} '--model' 'gpt-5-codex' -- '-v review'")
            )
        );
        assert!(first.is_none());

        let (_, cmd, _) = build_command(&p, "saved-id", None, Some(&a), |_| true).unwrap();
        assert_eq!(
            cmd,
            wrapped(
                &p,
                &format!("codex resume 'saved-id' --no-alt-screen {hooks} '--model' 'gpt-5-codex'")
            )
        );
        assert!(build_command(&p, "--last", None, Some(&a), |_| true).is_err());
    }

    #[test]
    fn launches_with_the_given_id_when_not_saved_yet() {
        let p = claude();
        let (sid, cmd, _) = build_command(&p, "abc", None, None, |_| false).unwrap();
        assert_eq!(sid, "abc");
        assert_eq!(
            cmd,
            wrapped(&p, &format!("claude --session-id 'abc' {}", claude_hooks()))
        );
    }

    #[test]
    fn launches_with_an_assigned_id() {
        let p = claude();
        let (sid, cmd, _) = build_command(&p, "", None, None, |_| false).unwrap();
        assert!(!sid.is_empty(), "the profile assigns the id");
        assert_eq!(
            cmd,
            wrapped(
                &p,
                &format!("claude --session-id '{sid}' {}", claude_hooks())
            )
        );
    }

    #[test]
    fn prompt_only_on_a_fresh_start() {
        let p = claude();
        let a = assignment();
        let (_, fresh, _) = build_command(&p, "abc", None, Some(&a), |_| false).unwrap();
        assert_eq!(
            fresh,
            wrapped(
                &p,
                &format!(
                    "claude --session-id 'abc' {} 'do it' '--model' 'opus'",
                    claude_hooks()
                )
            )
        );
        let (_, resumed, _) = build_command(&p, "abc", None, Some(&a), |_| true).unwrap();
        assert_eq!(
            resumed,
            wrapped(
                &p,
                &format!("claude --resume 'abc' {} '--model' 'opus'", claude_hooks())
            )
        );
        let (sid, forked, _) = build_command(&p, "", Some("src"), Some(&a), |_| true).unwrap();
        assert_eq!(sid, "");
        assert_eq!(
            forked,
            wrapped(
                &p,
                &format!(
                    "claude --resume 'src' --fork-session {} '--model' 'opus'",
                    claude_hooks()
                )
            )
        );
        // a fork at a message keeps the conversation up to it
        let at = Assignment {
            fork_at: "u-1".into(),
            ..a.clone()
        };
        let (_, forked, _) = build_command(&p, "", Some("src"), Some(&at), |_| true).unwrap();
        assert_eq!(
            forked,
            wrapped(
                &p,
                &format!(
                    "claude --resume 'src' --fork-session {} --resume-session-at 'u-1' '--model' 'opus'",
                    claude_hooks()
                )
            )
        );
    }
}
