//! Session start: profile command line, PTY spawn and session id discovery.

use super::*;
use crate::holdout::Holdout;
use anyhow::Context;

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
        // (external live_sessions() check runs in the caller before taking `spawn_lock`)
        if !session_id.is_empty() {
            let sessions = self.reg.sessions.read().unwrap();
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
        let mut step_run_dir: Option<std::path::PathBuf> = None;
        let mut ctl_sock: Option<std::path::PathBuf> = None;
        let mut read_only_workdir = false;
        let mut step_max_usd: Option<f64> = None;
        let mut step_required_mcp_transports: Vec<String> = Vec::new();
        let user_home = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| self.reg.home.clone());
        // by the session's name alone: an agent may be able to write its assignment and `run.json`
        let holdout = Holdout::load(&self.reg.home, name)?;
        if let Some(h) = &holdout {
            let runs = Path::new(workdir).join(".protoagent/runs");
            h.check(&[
                Path::new(workdir),
                Path::new(&cwd),
                &runs,
                &self.reg.home,
                &user_home,
            ])?;
            if let Some(dir) = &h.read_only {
                merged_env.insert(
                    "PROTOAGENT_HOLDOUT_DIR".into(),
                    dir.to_string_lossy().into_owned(),
                );
            }
        }
        if let Some(a) = assignment.as_ref().filter(|a| !a.run.is_empty()) {
            let run_dir = std::path::Path::new(&a.workdir)
                .join(".protoagent/runs")
                .join(&a.run);
            // it also says whether the step may write the worktree
            let run_file = run_dir.join("run.json");
            let run: Option<protoagent_core::pipeline::Run> = std::fs::read(&run_file)
                .map_err(anyhow::Error::from)
                .and_then(|b| Ok(Some(serde_json::from_slice(&b)?)))
                .with_context(|| format!("read {}", run_file.display()))?;
            anyhow::ensure!(
                holdout.is_some()
                    || (run.as_ref()).is_none_or(|r| r.pipeline.holdout_dirs().next().is_none()),
                "the pipeline has a holdout_dir, but no record of what this step may do with it"
            );
            let step_id = if !a.step.is_empty() {
                a.step.clone()
            } else {
                run.as_ref()
                    .and_then(|r| {
                        r.steps
                            .iter()
                            .zip(&r.pipeline.steps)
                            .find(|(s, _)| s.state.assignment() == Some(a.id.as_str()))
                            .map(|(_, spec)| spec.id.clone())
                    })
                    .unwrap_or_default()
            };
            let attempt = run
                .as_ref()
                .and_then(|r| {
                    step_max_usd = r.pipeline.max_usd;
                    let idx = if !step_id.is_empty() {
                        r.pipeline.steps.iter().position(|p| p.id == step_id)
                    } else {
                        r.steps
                            .iter()
                            .position(|s| s.state.assignment() == Some(a.id.as_str()))
                    }?;
                    read_only_workdir = r.pipeline.steps[idx].parallel.is_some();
                    step_required_mcp_transports =
                        r.pipeline.steps[idx].required_mcp_transports.clone();
                    r.steps.get(idx).map(|s| s.attempt)
                })
                .unwrap_or(0);
            let branch = if !a.branch.is_empty() {
                a.branch.clone()
            } else {
                run.as_ref().map(|r| r.branch.clone()).unwrap_or_default()
            };
            let base = run.as_ref().map(|r| r.base.clone()).unwrap_or_default();
            let tree = run.as_ref().map(|r| r.tree.clone()).unwrap_or_default();
            // one `step: check` per line; what is left out of an overlong list still leaves it
            // non-empty
            let mut unverified = String::new();
            for (step, check) in run.iter().flat_map(|r| r.unverified()) {
                if unverified.len() > 32 * 1024 {
                    break;
                }
                unverified += &format!("{step}: {check}\n");
            }
            let ctl = self.ctl.open(&self.reg.home, name)?;
            merged_env.insert("PROTOAGENT_CTL".into(), ctl.to_string_lossy().into_owned());
            merged_env.insert(
                "PROTOAGENT_RUN_DIR".into(),
                run_dir.to_string_lossy().into_owned(),
            );
            merged_env.insert("PROTOAGENT_STEP".into(), step_id);
            merged_env.insert("PROTOAGENT_ATTEMPT".into(), attempt.to_string());
            merged_env.insert(
                "PROTOAGENT_TASK".into(),
                run_dir.join("task.md").to_string_lossy().into_owned(),
            );
            merged_env.insert("PROTOAGENT_BRANCH".into(), branch);
            merged_env.insert("PROTOAGENT_BASE".into(), base);
            merged_env.insert("PROTOAGENT_TREE".into(), tree);
            merged_env.insert("PROTOAGENT_UNVERIFIED".into(), unverified.trim_end().into());
            step_run_dir = Some(run_dir);
            ctl_sock = Some(ctl);
        }

        let sandboxed = holdout.as_ref().is_some_and(|h| h.needs_sandbox)
            || assignment
                .as_ref()
                .and_then(|a| a.sandbox)
                .or(profile.sandbox)
                .unwrap_or(false);
        let sandbox_policy = sandboxed.then(|| {
            let mut writable_paths = Vec::new();
            let mut readonly_paths = Vec::new();
            for cache in [".cargo", ".rustup", ".npm", ".cache"] {
                let p = user_home.join(cache);
                if p.exists() {
                    writable_paths.push(p);
                }
            }
            for entry in &profile.sandbox_writable {
                let ep = std::path::Path::new(entry);
                let p = if ep.is_absolute() {
                    ep.to_path_buf()
                } else {
                    user_home.join(ep)
                };
                if p.exists() {
                    writable_paths.push(p);
                }
            }
            if cwd != workdir {
                let cwd_p = std::path::Path::new(&cwd);
                if let Ok(git_dir) = crate::assignments::git(cwd_p, &["rev-parse", "--git-dir"]) {
                    let gd = std::path::PathBuf::from(&git_dir);
                    writable_paths.push(if gd.is_absolute() { gd } else { cwd_p.join(gd) });
                }
                if let Ok(common_dir) =
                    crate::assignments::git(cwd_p, &["rev-parse", "--git-common-dir"])
                {
                    let cd = std::path::PathBuf::from(&common_dir);
                    readonly_paths.push(if cd.is_absolute() { cd } else { cwd_p.join(cd) });
                }
            }
            protoagent_sys::sandbox::SandboxPolicy {
                workdir: std::path::PathBuf::from(&cwd),
                run_dir: step_run_dir,
                ctl_sock,
                protoagent_home: self.reg.home.clone(),
                user_home,
                writable_paths,
                readonly_paths,
                extra_env_allowlist: profile.sandbox_env.clone(),
                read_only_workdir,
                ro_mounts: holdout.iter().filter_map(|h| h.read_only.clone()).collect(),
                deny_paths: holdout.as_ref().map(Holdout::hidden).unwrap_or_default(),
                bwrap_bin: None,
            }
        });

        // id is unknown and the profile does not assign it (opencode) — snapshot before launch
        let kind = protoagent_core::agent::for_profile(profile);
        let use_driver = headless
            && match profile.acp.as_ref() {
                Some(c) => c.transport != protoagent_protocol::agent::HeadlessTransport::StreamJson,
                None => kind.config_client_name() == "acp",
            };
        let use_multiplex = use_driver
            && profile.acp.as_ref().is_some_and(|c| {
                c.multiplex && c.transport != protoagent_protocol::agent::HeadlessTransport::PiRpc
            });
        let discover_from = (!use_driver && session_id.is_empty())
            .then(|| protoagent_core::detect::snapshot(profile, &cwd))
            .filter(|_| profile.detect.kind != protoagent_core::profiles::DetectKind::None);
        let echo =
            Arc::<crate::lock_order::Ranked<Vec<u8>, { crate::lock_order::ECHO }>>::default();
        let (child_opt, mux_acquired) = if use_multiplex {
            let mut shared_env = merged_env.clone();
            // Never include per-session name in the shared server environment or key hash.
            shared_env.remove("PROTOAGENT_SESSION");
            for (k, v) in protoagent_core::backend::backend(kind).cli().headless_env() {
                shared_env.insert((*k).into(), (*v).into());
            }
            let fallback_ro: Vec<PathBuf> =
                holdout.iter().filter_map(|h| h.read_only.clone()).collect();
            let fallback_deny: Vec<PathBuf> =
                holdout.as_ref().map(Holdout::hidden).unwrap_or_default();
            let transport = profile
                .acp
                .as_ref()
                .map_or(protoagent_protocol::agent::HeadlessTransport::Acp, |c| {
                    c.transport
                });
            let mux_key = crate::channel::MultiplexKey {
                profile: profile.name.clone(),
                transport,
                command: cmdline.clone(),
                cwd: PathBuf::from(&cwd),
                read_only_workdir,
                sandbox_policy_hash: crate::channel::hash_sandbox_policy(
                    sandbox_policy.as_ref(),
                    &profile.sandbox_writable,
                    &profile.sandbox_env,
                    &fallback_ro,
                    &fallback_deny,
                ),
                env_hash: crate::channel::hash_env(&shared_env),
            };
            let init_timeout = profile
                .acp
                .as_ref()
                .map(|c| c.handshake_timeout_ms)
                .filter(|&ms| ms > 0)
                .map(Duration::from_millis)
                .unwrap_or(crate::channel::DEFAULT_INIT_HANDSHAKE_TIMEOUT);
            let acquire_opts = crate::channel::AcquireOpts {
                stderr_path: Some(self.reg.logs_dir.join(format!("{name}.stderr"))),
                init_timeout,
            };
            let acquired = match self.shared_servers.acquire_with_opts(
                mux_key,
                &cmdline,
                &cwd,
                &shared_env,
                sandbox_policy.as_ref(),
                acquire_opts,
            ) {
                Ok(pair) => pair,
                Err(e) => {
                    self.ctl.close(name);
                    return Err(e);
                }
            };
            (None, Some(acquired))
        } else {
            let spawned = if headless {
                for (k, v) in protoagent_core::backend::backend(kind).cli().headless_env() {
                    merged_env.insert((*k).into(), (*v).into());
                }
                std::fs::create_dir_all(&self.reg.logs_dir)?;
                let mut file =
                    std::fs::File::create(self.reg.logs_dir.join(format!("{name}.stderr")))?;
                const MAX_STDERR_FILE_BYTES: u64 = 16 * 1024 * 1024;
                let mut stderr_written = 0u64;
                let lines = Arc::clone(&echo);
                PtyChild::spawn_pipes_with_sandbox(
                    &cmdline,
                    &cwd,
                    &merged_env,
                    sandbox_policy.as_ref(),
                    move |line| {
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
                    },
                )
            } else {
                PtyChild::spawn_with_sandbox(
                    &cmdline,
                    &cwd,
                    &merged_env,
                    80,
                    24,
                    sandbox_policy.as_ref(),
                )
            };
            let child = match spawned {
                Ok(c) => c,
                Err(e) => {
                    self.ctl.close(name);
                    return Err(e);
                }
            };
            if !use_driver {
                if let Some(line) = &first_input {
                    if let Err(e) = child.write(line.as_bytes()) {
                        child.kill();
                        self.ctl.close(name);
                        return Err(e.into());
                    }
                }
            }
            (Some(child), None)
        };

        let spawned_pid = child_opt
            .as_ref()
            .map(|c| c.pid)
            .or_else(|| mux_acquired.as_ref().map(|(h, _)| h.pid()))
            .unwrap_or(0);

        // a new run replaces the session's info: the user's colour and recovery anchor stay
        let prev_session = self.reg.get(name).ok();
        let color = prev_session
            .as_ref()
            .and_then(|s| s.info.lock().unwrap().color);
        let prev_recovery = prev_session
            .as_ref()
            .map(|s| s.turn_recovery.lock().unwrap().clone())
            .unwrap_or_default();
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
            pid: spawned_pid,
            started_at: protoagent_protocol::now_rfc3339(),
            finished_at: String::new(),
            profile: Some(profile.name.clone()),
            agent_kind: Some(kind),
            assignment_id: Some(name.to_string()),
            agent_session_id: session_id.clone(),
            mem_limit: session_budgets(profile, assignment.as_ref())
                .memory_max
                .filter(|m| protoagent_core::budgets::parse_size(m).is_some())
                .unwrap_or_default(),
            color,
            ..Default::default()
        };
        let driver_mailbox =
            use_driver.then(|| Arc::new(crate::driver_runtime::DriverMailbox::new()));
        let (mux_handle, peer_control) = match mux_acquired {
            Some((h, pc)) => (Some(h), Some(pc)),
            None => (None, None),
        };
        let session = Arc::new(Session {
            detect_dir: profile.detect.dir.clone(),
            detect_db: profile.detect.db.clone(),
            headless,
            kind,
            echo,
            peer_control: crate::lock_order::Ranked::new(peer_control),
            driver_mailbox: driver_mailbox.clone(),
            turn_recovery: crate::lock_order::Ranked::new(prev_recovery.clone()),
            ..Session::new(
                name,
                &profile.name,
                &cmdline,
                info,
                child_opt,
                &self.reg.logs_dir,
            )
        });

        // queued before the reader starts: the first message comes before any output
        if use_driver {
            if let (Some(mb), Some(a)) = (&driver_mailbox, assignment.as_ref()) {
                if let Some(model) = extract_flag(&a.args, "--model") {
                    let _ = mb.push_command(protoagent_core::driver::DriverCommand::Control {
                        control: protoagent_protocol::SessionControl::SetModel { model },
                    });
                }
                let initial_effort = extract_flag(&a.args, "--effort").or_else(|| {
                    match profile.kind().caps().effort_arg {
                        Some(protoagent_core::agent::EffortArg::ConfigPrefix(flag, prefix)) => {
                            extract_config_prefix(&a.args, flag, prefix)
                        }
                        _ => None,
                    }
                });
                if let Some(effort) = initial_effort {
                    let _ = mb.push_command(protoagent_core::driver::DriverCommand::Control {
                        control: protoagent_protocol::SessionControl::SetEffort { effort },
                    });
                }
                if first_input.is_some() && !a.prompt.is_empty() {
                    let _ = mb.push_command(protoagent_core::driver::DriverCommand::Prompt {
                        text: a.prompt.clone(),
                        images: Vec::new(),
                    });
                }
            }
        } else if let Some(line) = &first_input {
            session.queue_echo(line.as_bytes());
            session.user_input(line.as_bytes());
        }
        let bypass = assignment
            .as_ref()
            .is_some_and(|a| assignment_has_bypass(&a.args, profile));
        let policy_ctx = protoagent_core::policy::PolicyContext {
            cwd: PathBuf::from(&cwd),
            allowed_paths: vec![PathBuf::from(&cwd)],
            unattended: assignment.as_ref().is_some_and(|a| !a.run.is_empty()),
            max_auto_scope: protoagent_protocol::PermissionScope::Once,
            bypass,
        };
        let headless_policy_ctx = (headless && !use_driver).then(|| policy_ctx.clone());

        let build_driver_rt =
            |mailbox: Arc<crate::driver_runtime::DriverMailbox>,
             channel: crate::channel::SessionChannel| {
                let cfg = profile.acp.clone().unwrap_or_default();
                let driver = protoagent_core::driver::create_driver(cfg.transport, &cfg);
                let start_ctx = protoagent_core::driver::StartContext {
                    cwd: PathBuf::from(&cwd),
                    resume_id: (!session_id.is_empty()).then(|| session_id.clone()),
                    fork_from: fork_from.filter(|s| !s.is_empty()).map(str::to_string),
                    fork_at: assignment
                        .as_ref()
                        .map(|a| a.fork_at.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    blobs_dir: self.blobs.session_dir(name).ok(),
                    recovery: prev_recovery.clone(),
                    local_epoch: 0,
                    bypass,
                    read_only_workdir,
                    required_mcp_transports: step_required_mcp_transports.clone(),
                    now_ms: crate::driver_runtime::now_unix_ms(),
                };
                let (pricing, _) = protoagent_core::pricing::PricingCatalog::load(&self.reg.home);
                let mut fs_policy = crate::fs_workers::FsPathPolicy::new(
                    PathBuf::from(&cwd),
                    Vec::new(),
                    read_only_workdir,
                );
                if let Some(h) = holdout.as_ref() {
                    fs_policy.denylist.extend(h.hidden());
                }
                let model_name = assignment
                    .as_ref()
                    .and_then(|a| extract_flag(&a.args, "--model"))
                    .unwrap_or_default();
                crate::driver_runtime::DriverRuntime::new(
                    crate::driver_runtime::DriverRuntimeInit {
                        driver,
                        channel,
                        mailbox,
                        start_ctx,
                        policy_ctx: policy_ctx.clone(),
                        pricing,
                        max_usd: step_max_usd,
                        model_name,
                        fs_workers: Some(Arc::clone(&self.fs_workers)),
                        fs_policy: Some(fs_policy),
                        enable_terminal_callbacks: cfg.enable_terminal_callbacks,
                        sandbox_policy: sandbox_policy.clone(),
                        wire_log_path: Some(self.reg.logs_dir.join(format!("{name}.wire.jsonl"))),
                    },
                )
            };

        let mut registered_pid = None;
        if let Some(handle) = mux_handle {
            let shared_pid = handle.pid();
            let mailbox = driver_mailbox.expect("multiplexed session requires driver_mailbox");
            let driver_rt = build_driver_rt(
                mailbox,
                crate::channel::SessionChannel::MultiplexedPeer(handle),
            );
            if let Err(e) = self.spawn_reader_for_multiplex(&session, shared_pid, driver_rt) {
                // Dropping `driver_rt` detaches only this peer; sibling sessions stay alive.
                self.ctl.close(name);
                return Err(e);
            }
        } else {
            // the child is cloned out: `spawn_reader` reads `info`, and the lock order is
            // info, then child (`Registry` doc comment)
            let child = session.child.lock().unwrap().clone();
            if let Some(child) = child.as_ref() {
                let driver_rt = driver_mailbox.map(|mailbox| {
                    build_driver_rt(
                        mailbox,
                        crate::channel::SessionChannel::DedicatedPipe(Arc::clone(child)),
                    )
                });
                if let Err(e) = self.spawn_reader_with_driver(
                    &session,
                    child,
                    profile,
                    driver_rt,
                    headless_policy_ctx,
                ) {
                    // nothing would drain its PTY and the session is not registered: stop the agent
                    child.kill();
                    self.ctl.close(name);
                    return Err(e);
                }
                registered_pid = Some(child.pid);
            }
        }

        self.reg
            .sessions
            .write()
            .unwrap()
            .insert(name.to_string(), Arc::clone(&session));
        if let Some(pid) = registered_pid {
            self.reg.register_pid(pid, Arc::clone(&session));
        }
        self.reg.notify();
        if let Some(marker) = discover_from {
            self.spawn_discovery(&session, profile.clone(), marker, cwd);
        }
        Ok(session.snapshot())
    }

    /// Background session id discovery (for all clients and for resume-on-start).
    /// An agent may create its conversation only after the first prompt — keep polling with
    /// backoff for as long as the session runs (for `agy`, prefer exact open-FD ownership so
    /// idle unlinked tabs cannot claim another tab's conversation).
    /// Found id → written to the session (sessions.json) and to the assignment file.
    pub(super) fn spawn_discovery(
        &self,
        session: &Arc<Session>,
        profile: Profile,
        marker: protoagent_core::detect::Marker,
        cwd: String,
    ) {
        let name = session.name.clone();
        let session_pid = session.child.lock().unwrap().as_ref().map(|c| c.pid);
        let session_kind = session.kind;
        let pid_store = protoagent_core::backend::backend(session_kind)
            .store()
            .filter(|s| s.supports_pid_session_id());
        let session = Arc::clone(session);
        let reg = self.reg.clone();
        let mgr_assign_lock = self.assign_lock.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("discover-{}", session.name))
            .spawn(move || {
                let workdir = session.workdir.to_string_lossy().to_string();
                let started = std::time::Instant::now();
                let store = protoagent_core::store::Store::open_in(&reg.home, &workdir).ok();
                let mut marker = marker;
                let mut stopped = || {
                    reg.shutdown.load(Ordering::Relaxed)
                        || session.status() != Status::Running
                        || !session.info.lock().unwrap().agent_session_id.is_empty()
                        || !reg
                            .get(&session.name)
                            .is_ok_and(|cur| Arc::ptr_eq(&cur, &session))
                };
                let taken_in_registry_or_store = |sid: &str| {
                    reg.sid_taken(sid, &session.name)
                        || store.as_ref().is_some_and(|st| {
                            st.list().unwrap_or_default().iter().any(|o| {
                                o.agent_session_id == sid
                                    && o.id != session.name
                                    && o.name != session.name
                            })
                        })
                };
                // a new file might belong to a concurrent launch's conversation —
                // skip that id and keep looking
                let sid = loop {
                    if stopped() {
                        return;
                    }
                    if let (Some(pid), Some(st)) = (session_pid, pid_store) {
                        if let Some(sid) = st.session_id_for_pid(pid, &profile.detect.db) {
                            if !taken_in_registry_or_store(&sid) {
                                break sid;
                            }
                        }
                    }
                    match protoagent_core::detect::probe(&profile, &cwd, &marker) {
                        Ok(Some(sid)) => {
                            let taken = taken_in_registry_or_store(&sid)
                                || pid_store.is_some_and(|st| {
                                    other_session_owns_sid(
                                        &reg,
                                        &session.name,
                                        session_kind,
                                        st,
                                        &profile.detect.db,
                                        &sid,
                                    )
                                });
                            if !taken {
                                break sid;
                            }
                            marker.push_known(sid);
                            continue;
                        }
                        Ok(None) => {}
                        Err(_) => {
                            if pid_store.is_none() {
                                return;
                            }
                        }
                    }
                    let wait = discovery_poll_interval(started.elapsed());
                    if sleep_unless_stopped(wait, &mut stopped) {
                        return;
                    }
                };
                // the session might have been recreated in the meantime (ensure) — write to the current one
                let mut set_live = false;
                if let Ok(cur) = reg.get(&session.name) {
                    let mut info = cur.info.lock().unwrap();
                    if info.agent_session_id.is_empty() {
                        info.agent_session_id = sid.clone();
                        set_live = true;
                    }
                }
                reg.persist();
                let mut changed = false;
                if let Some(store) = store {
                    let proj_lock = mgr_assign_lock.for_project(&store.workdir);
                    {
                        let _guard = proj_lock.lock().unwrap();
                        if let Ok(mut a) = store.get(&session.name) {
                            if a.agent_session_id.is_empty() {
                                a.agent_session_id = sid;
                                let _ = store.save(&a);
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    reg.projects_changed();
                } else if set_live {
                    reg.notify();
                }
            });
        if let Err(e) = spawned {
            dwarn!("daemon", "{name}: discovery thread did not start: {e}");
        }
    }
}

/// Polling interval for background session id discovery, backing off as the session stays idle.
fn discovery_poll_interval(elapsed: Duration) -> Duration {
    if elapsed < Duration::from_secs(60) {
        Duration::from_millis(500)
    } else if elapsed < Duration::from_secs(600) {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(5)
    }
}

/// Sleeps for `wait` in 100 ms steps; returns `true` immediately if `stop` triggers.
pub(crate) fn sleep_unless_stopped(wait: Duration, stop: &mut impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + wait;
    loop {
        if stop() {
            return true;
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

/// True if another running session of `kind` owns `sid` via open conversation/presence files.
/// Lock order: `SESSIONS` -> `CHILD`, released before `/proc` reads.
fn other_session_owns_sid(
    reg: &Registry,
    self_name: &str,
    kind: protoagent_core::agent::AgentKind,
    store: &'static dyn protoagent_core::backend::ConversationStore,
    detect_db: &str,
    sid: &str,
) -> bool {
    let pids: Vec<i32> = {
        let sessions = reg.sessions.read().unwrap();
        sessions
            .values()
            .filter(|s| s.name != self_name && s.status() == Status::Running && s.kind == kind)
            .filter_map(|s| s.child.lock().unwrap().as_ref().map(|c| c.pid))
            .collect()
    };
    pids.into_iter()
        .any(|pid| store.session_id_for_pid(pid, detect_db).as_deref() == Some(sid))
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
    let kind = protoagent_core::agent::for_profile(profile);
    protoagent_core::backend::backend(kind)
        .cli()
        .validate_session_id(session_id)?;
    let headless = assignment.filter(|a| a.headless);
    let acp_cfg = headless.and_then(|_| {
        profile
            .acp
            .as_ref()
            .filter(|c| c.transport != protoagent_protocol::agent::HeadlessTransport::StreamJson)
    });
    if let (Some(acp), Some(from)) = (
        acp_cfg.filter(|c| protoagent_core::driver::driver_supports_fork(c.transport)),
        fork_from,
    ) {
        anyhow::ensure!(!from.is_empty(), "fork source session id is empty");
        protoagent_core::backend::backend(kind)
            .cli()
            .validate_session_id(from)?;
        let at = assignment.map_or("", |a| a.fork_at.as_str());
        if !at.is_empty() {
            anyhow::ensure!(
                kind.caps().supports_fork_at,
                "profile \"{}\" cannot fork at a message",
                profile.name
            );
        }
        let cmdline = protoagent_core::budgets::wrap_command(
            &build_acp_command(profile, acp, assignment, None),
            &session_budgets(profile, assignment),
        );
        return Ok((String::new(), cmdline, None));
    }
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
                    kind.caps().supports_fork_at,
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
    let (cmdline, first_input) = if let Some(acp) = acp_cfg {
        // Return `Some(prompt)` so `spawn.rs` queues `DriverCommand::Prompt` on the ACP mailbox
        // (stdin raw-write is skipped whenever `use_driver` is true).
        let first = headless
            .filter(|a| fresh && !a.prompt.trim().is_empty())
            .map(|a| a.prompt.clone());
        let resume_sid = (!fresh && !session_id.is_empty()).then_some(session_id.as_str());
        (
            build_acp_command(profile, acp, assignment, resume_sid),
            first,
        )
    } else {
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
            cmdline += &a.cmd_suffix_for(kind, fresh && headless.is_none());
        }
        let first = headless
            .filter(|a| fresh && !a.prompt.trim().is_empty())
            .map(|a| kind.headless_user_message(&a.prompt));
        (cmdline, first)
    };
    // profile budgets (4.5.2): systemd-run/prlimit wrapper
    let cmdline =
        protoagent_core::budgets::wrap_command(&cmdline, &session_budgets(profile, assignment));
    Ok((session_id, cmdline, first_input))
}

/// Extracts the value of `--flag val` or `--flag=val` from `args`.
fn extract_flag(args: &[String], flag: &str) -> Option<String> {
    let prefix = format!("{flag}=");
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag {
            return iter.next().filter(|v| !v.is_empty()).cloned();
        }
        if let Some(val) = arg.strip_prefix(&prefix) {
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Extracts the value of `<flag> <prefix><val>` (e.g. `-c model_reasoning_effort=high`) from `args`.
fn extract_config_prefix(args: &[String], flag: &str, prefix: &str) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag {
            if let Some(val) = iter.next().and_then(|v| v.strip_prefix(prefix)) {
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Returns true if `args` launch `profile` in permission-bypass mode.
///
/// Checks `profile.acp.bypass_args`, the profile family's declared `permissions.bypass` flag,
/// the generic `"--bypass"` flag, and the last `--permission-mode` value (`bypassPermissions`,
/// accepting both `--permission-mode <val>` and `--permission-mode=<val>`).
pub(super) fn assignment_has_bypass(args: &[String], profile: &Profile) -> bool {
    let matches_cfg = profile.acp.as_ref().is_some_and(|cfg| {
        !cfg.bypass_args.is_empty() && cfg.bypass_args.iter().all(|b| args.contains(b))
    });
    let matches_profile = profile
        .kind()
        .caps()
        .permissions
        .map(|p| p.bypass)
        .is_some_and(|b| !b.is_empty() && args.iter().any(|arg| arg == b));
    let matches_generic_bypass = args.iter().any(|arg| arg == "--bypass");
    let mut last_permission_mode: Option<&str> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--permission-mode" {
            last_permission_mode = iter.next().map(String::as_str);
        } else if let Some(val) = arg.strip_prefix("--permission-mode=") {
            last_permission_mode = Some(val);
        }
    }
    let matches_permission_mode = last_permission_mode == Some("bypassPermissions");
    matches_cfg || matches_profile || matches_generic_bypass || matches_permission_mode
}

/// Builds the headless command line for an ACP / canonical-RPC profile from `[acp]`.
///
/// Never forwards `--model`, `--effort`, or foreign `--dangerously-skip-permissions` flags to
/// ACP CLIs (model/effort are applied via `DriverCommand::Control` after `initialize`, and
/// bypass flags are mapped strictly through `acp.bypass_args`).
fn build_acp_command(
    profile: &Profile,
    acp: &protoagent_core::acp::AcpProfileCfg,
    assignment: Option<&Assignment>,
    resume_session_id: Option<&str>,
) -> String {
    let quote_if_needed = |s: &str| {
        if s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '='))
        {
            s.to_string()
        } else {
            protoagent_core::budgets::shell_quote(s)
        }
    };
    let mut parts: Vec<String> = Vec::with_capacity(1 + acp.args.len() + acp.bypass_args.len());
    if let Some(bin) = acp.binary.as_deref().filter(|s| !s.is_empty()) {
        parts.push(quote_if_needed(bin));
    } else if !profile.launch.trim().is_empty() {
        parts.push(profile.launch.trim().to_string());
    } else {
        parts.push(quote_if_needed(&profile.name));
    }
    for arg in &acp.args {
        parts.push(quote_if_needed(arg));
    }
    if acp.transport == protoagent_protocol::agent::HeadlessTransport::PiRpc {
        if let Some(sid) = resume_session_id.filter(|s| !s.is_empty()) {
            parts.push("--session".into());
            parts.push(quote_if_needed(sid));
        }
    }
    let is_bypass = assignment.is_some_and(|a| {
        a.args.iter().any(|x| {
            matches!(x.as_str(), "--dangerously-skip-permissions" | "--bypass")
                || acp.bypass_args.contains(x)
        })
    });
    let mode_args = if is_bypass {
        &acp.bypass_args
    } else {
        &acp.non_bypass_args
    };
    for arg in mode_args {
        parts.push(quote_if_needed(arg));
    }
    // Preserve non-conflicting profile-specific CLI flags like Kimi `--yolo` without widening to
    // `--auto` and without passing `--model` / `--effort` / foreign bypass flags to ACP CLIs.
    if let Some(a) = assignment {
        let mut iter = a.args.iter();
        while let Some(arg) = iter.next() {
            if matches!(arg.as_str(), "--model" | "--effort") {
                let _ = iter.next();
                continue;
            }
            if arg.starts_with("--model=")
                || arg.starts_with("--effort=")
                || matches!(arg.as_str(), "--dangerously-skip-permissions" | "--bypass")
                || mode_args.contains(arg)
            {
                continue;
            }
            if arg == "--yolo" && acp.bypass_args.iter().any(|b| b == "--auto") {
                parts.push(quote_if_needed(arg));
            }
        }
    }
    parts.join(" ")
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
        let mut p = Profile::builtin("agy").expect("builtin agy profile");
        p.acp = None;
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
    fn first_class_acp_profiles_build_acp_argv_without_stream_json() {
        let cases = [
            ("agy", "agy acp", vec![]),
            (
                "agy",
                "agy acp",
                vec![
                    "--model".to_string(),
                    "gemini-2.5-pro".to_string(),
                    "--effort".to_string(),
                    "high".to_string(),
                    "--dangerously-skip-permissions".to_string(),
                ],
            ),
            (
                "opencode",
                "opencode acp",
                vec!["--dangerously-skip-permissions".to_string()],
            ),
            (
                "gemini",
                "gemini --acp",
                vec!["--dangerously-skip-permissions".to_string()],
            ),
            ("kimi", "kimi acp", vec![]),
            ("kimi", "kimi acp --yolo", vec!["--yolo".to_string()]),
            ("kimi", "kimi acp --auto", vec!["--bypass".to_string()]),
            (
                "kimi",
                "kimi acp --auto",
                vec!["--dangerously-skip-permissions".to_string()],
            ),
            (
                "cursor",
                "cursor-agent acp",
                vec!["--dangerously-skip-permissions".to_string()],
            ),
        ];
        for (name, expected, args) in cases {
            let p = Profile::builtin(name).expect("builtin ACP profile");
            let a = Assignment {
                agent: name.into(),
                headless: true,
                args,
                prompt: "hello".into(),
                ..Default::default()
            };
            let (_, cmd, first) = build_command(&p, "", None, Some(&a), |_| false).unwrap();
            assert_eq!(cmd, wrapped(&p, expected), "profile {name}");
            assert_eq!(
                first.as_deref(),
                Some("hello"),
                "ACP spawn uses first_input to queue DriverCommand::Prompt"
            );
            let (_, _, resumed) = build_command(&p, "sid-1", None, Some(&a), |_| true).unwrap();
            assert_eq!(resumed, None, "resumed ACP session skips initial prompt");
        }

        // acp.binary overrides profile.launch when set.
        let mut custom = Profile::builtin("cursor").expect("cursor");
        custom.acp.as_mut().expect("acp").binary = Some("/opt/custom/cursor-agent".into());
        let a = Assignment {
            agent: "cursor".into(),
            headless: true,
            ..Default::default()
        };
        let (_, cmd, _) = build_command(&custom, "", None, Some(&a), |_| false).unwrap();
        assert_eq!(cmd, wrapped(&custom, "/opt/custom/cursor-agent acp"));
    }

    #[test]
    fn generic_acp_profiles_build_acp_argv_without_foreign_flags() {
        let foreign = vec![
            "--model".to_string(),
            "some-model".to_string(),
            "--effort".to_string(),
            "high".to_string(),
            "--yolo".to_string(),
        ];
        let cases = [
            ("cline", "cline --acp --auto-approve false", foreign.clone()),
            (
                "cline",
                "cline --acp",
                vec!["--dangerously-skip-permissions".to_string()],
            ),
            ("vibe", "vibe-acp", foreign.clone()),
            ("goose", "goose-acp", foreign.clone()),
            ("copilot", "copilot --acp", foreign.clone()),
            ("auggie", "auggie --acp", foreign.clone()),
            ("qwen", "qwen --acp", foreign.clone()),
            ("pi", "pi --mode rpc", foreign),
            // Kimi keeps its documented `--yolo` distinction alongside `--auto`.
            ("kimi", "kimi acp --yolo", vec!["--yolo".to_string()]),
        ];
        for (name, expected, args) in cases {
            let p = Profile::builtin(name).expect("builtin ACP profile");
            let a = Assignment {
                agent: name.into(),
                headless: true,
                args,
                prompt: "hello".into(),
                ..Default::default()
            };
            let (_, cmd, first) = build_command(&p, "", None, Some(&a), |_| false).unwrap();
            assert_eq!(cmd, wrapped(&p, expected), "profile {name}");
            assert_eq!(first.as_deref(), Some("hello"));
        }
    }

    #[test]
    fn pi_headless_and_pty_resume_pass_session_flag_and_reject_flag_ids() {
        let p = Profile::builtin("pi").expect("builtin pi profile");
        let a = Assignment {
            agent: "pi".into(),
            headless: true,
            prompt: "hello".into(),
            ..Default::default()
        };
        let (_, fresh_cmd, fresh_first) = build_command(&p, "", None, Some(&a), |_| false).unwrap();
        assert_eq!(fresh_cmd, wrapped(&p, "pi --mode rpc"));
        assert_eq!(fresh_first.as_deref(), Some("hello"));

        let (resumed_sid, resumed_cmd, resumed_first) =
            build_command(&p, "pi-sess-42", None, Some(&a), |s| s == "pi-sess-42").unwrap();
        assert_eq!(resumed_sid, "pi-sess-42");
        assert_eq!(
            resumed_cmd,
            wrapped(&p, "pi --mode rpc --session pi-sess-42")
        );
        assert_eq!(resumed_first, None);

        let (_, quoted_cmd, _) =
            build_command(&p, "sess$1", None, Some(&a), |s| s == "sess$1").unwrap();
        assert_eq!(quoted_cmd, wrapped(&p, "pi --mode rpc --session 'sess$1'"));

        let pty_a = Assignment {
            agent: "pi".into(),
            headless: false,
            ..Default::default()
        };
        let (_, pty_cmd, _) =
            build_command(&p, "pi-sess-42", None, Some(&pty_a), |s| s == "pi-sess-42").unwrap();
        assert_eq!(pty_cmd, wrapped(&p, "pi --session 'pi-sess-42'"));

        assert!(build_command(&p, "--no-session", None, Some(&a), |_| true).is_err());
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
    fn codex_headless_builds_app_server_command_and_supports_fork_at() {
        let p = Profile::builtin("codex").expect("builtin codex profile");
        let a = Assignment {
            agent: "codex".into(),
            headless: true,
            args: vec![
                "--model".into(),
                "gpt-5-codex".into(),
                "-c".into(),
                "model_reasoning_effort=high".into(),
                "--dangerously-skip-permissions".into(),
            ],
            prompt: "review patch".into(),
            ..Default::default()
        };
        let (_, cmd, first) = build_command(&p, "", None, Some(&a), |_| false).unwrap();
        assert_eq!(cmd, wrapped(&p, "codex app-server --listen stdio://"));
        assert_eq!(first.as_deref(), Some("review patch"));
        assert_eq!(
            extract_config_prefix(&a.args, "-c", "model_reasoning_effort=").as_deref(),
            Some("high")
        );

        let (_, resumed_cmd, resumed_first) =
            build_command(&p, "thr-1", None, Some(&a), |_| true).unwrap();
        assert_eq!(
            resumed_cmd,
            wrapped(&p, "codex app-server --listen stdio://")
        );
        assert_eq!(resumed_first, None);

        let fork_a = Assignment {
            fork_at: "turn-5".into(),
            ..a.clone()
        };
        let (fork_sid, fork_cmd, fork_first) =
            build_command(&p, "", Some("thr-src"), Some(&fork_a), |_| true).unwrap();
        assert_eq!(fork_sid, "");
        assert_eq!(fork_cmd, wrapped(&p, "codex app-server --listen stdio://"));
        assert_eq!(fork_first, None);

        assert!(build_command(&p, "", Some("--last"), Some(&fork_a), |_| true).is_err());
    }

    #[test]
    fn non_codex_acp_profiles_do_not_bypass_fork_validation() {
        for name in ["agy", "opencode", "gemini"] {
            let p = Profile::builtin(name).expect("builtin ACP profile");
            let a = Assignment {
                agent: name.into(),
                headless: true,
                ..Default::default()
            };
            let err = build_command(&p, "", Some("src-sess"), Some(&a), |_| true)
                .expect_err(&format!("{name}: must reject fork without profile.fork"));
            assert!(
                err.to_string().contains("cannot fork sessions"),
                "{name}: unexpected error: {err}"
            );
        }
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

    #[test]
    fn discovery_poll_interval_backs_off() {
        assert_eq!(
            discovery_poll_interval(Duration::from_secs(0)),
            Duration::from_millis(500)
        );
        assert_eq!(
            discovery_poll_interval(Duration::from_secs(59)),
            Duration::from_millis(500)
        );
        assert_eq!(
            discovery_poll_interval(Duration::from_secs(60)),
            Duration::from_secs(2)
        );
        assert_eq!(
            discovery_poll_interval(Duration::from_secs(599)),
            Duration::from_secs(2)
        );
        assert_eq!(
            discovery_poll_interval(Duration::from_secs(600)),
            Duration::from_secs(5)
        );
        assert_eq!(
            discovery_poll_interval(Duration::from_secs(3600)),
            Duration::from_secs(5)
        );
    }

    #[test]
    fn sleep_unless_stopped_exits_promptly() {
        let t0 = std::time::Instant::now();
        let mut checks = 0u32;
        let stopped = sleep_unless_stopped(Duration::from_secs(30), &mut || {
            checks += 1;
            checks >= 2
        });
        assert!(stopped);
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "should exit promptly, elapsed {:?}",
            t0.elapsed()
        );

        let mut never = || false;
        assert!(!sleep_unless_stopped(Duration::from_millis(10), &mut never));
    }

    #[test]
    fn assignment_has_bypass_handles_permission_mode_and_bypass_flags() {
        let claude = Profile::builtin("claude").expect("builtin claude profile");
        let s = |vals: &[&str]| vals.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();

        assert!(assignment_has_bypass(
            &s(&["--permission-mode", "bypassPermissions"]),
            &claude
        ));
        assert!(assignment_has_bypass(
            &s(&["--permission-mode=bypassPermissions"]),
            &claude
        ));
        assert!(assignment_has_bypass(
            &s(&["--dangerously-skip-permissions"]),
            &claude
        ));
        assert!(assignment_has_bypass(&s(&["--bypass"]), &claude));
        assert!(!assignment_has_bypass(
            &s(&["--permission-mode", "acceptEdits"]),
            &claude
        ));
        assert!(!assignment_has_bypass(
            &s(&[
                "--permission-mode",
                "bypassPermissions",
                "--permission-mode",
                "default",
            ]),
            &claude
        ));
        assert!(!assignment_has_bypass(
            &s(&[
                "--permission-mode=bypassPermissions",
                "--permission-mode=plan",
            ]),
            &claude
        ));
        assert!(assignment_has_bypass(
            &s(&[
                "--permission-mode",
                "default",
                "--permission-mode=bypassPermissions",
            ]),
            &claude
        ));
        assert!(!assignment_has_bypass(
            &s(&[
                "--permission-mode",
                "bypassPermissions",
                "--permission-mode"
            ]),
            &claude
        ));
    }
}
