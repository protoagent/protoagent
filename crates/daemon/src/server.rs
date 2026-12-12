use crate::hub::HubEvent;
use crate::manager::Manager;
use crate::registry::Status;
use protoagent_core::github;
use protoagent_protocol::{
    read_frame, read_json, write_frame, write_json, AttachEvent, Hello, HelloAck, Request,
    Response, WireRequest, PROTO_VERSION,
};
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Эксклюзивная блокировка «я — демон этого дома» на всё время жизни процесса.
/// Проверки сокета мало: при рестарте окно и CLI могут поднять демон
/// одновременно — оба не видят сокета, второй отбирает его у первого, и первый
/// остаётся сиротой со своими копиями агентов. flock снимается ядром и при падении.
pub fn acquire_lock(path: &std::path::Path) -> anyhow::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    if f.try_lock().is_err() {
        anyhow::bail!("another daemon holds {}", path.display());
    }
    Ok(f)
}

pub fn run() -> anyhow::Result<()> {
    // private home (logs, socket) before anything is created in it
    // the env is read once here; everything below gets this home explicitly
    let home = protoagent_core::paths::home();
    protoagent_core::paths::ensure_home(&home)?;
    // до любых действий с сокетом и sessions.json
    let _lock = acquire_lock(&home.join("daemon.lock"))?;
    let sock = protoagent_core::paths::daemon_sock(&home);
    // живой демон уже слушает — не отбираем у него сокет (его сессии стали бы
    // недоступны); мёртвый сокет-файл — убираем
    if UnixStream::connect(&sock).is_ok() {
        anyhow::bail!("daemon already running on {}", sock.display());
    }
    let _ = std::fs::remove_file(&sock);
    let daemon_pid = std::process::id() as i32;
    // orphaned agent processes are re-parented to the daemon, so the reaper collects them
    protoagent_sys::become_subreaper()?;
    let manager = Arc::new(Manager::new(home.clone(), daemon_pid));
    // миграция логов старого именования (.log.0 → .log)
    if let Ok(entries) = std::fs::read_dir(&manager.reg.logs_dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(base) = name.strip_suffix(".log.0") {
                let target = manager.reg.logs_dir.join(format!("{base}.log"));
                if !target.exists() {
                    let _ = std::fs::rename(e.path(), target);
                }
            }
        }
    }
    let was_running = manager.load_persisted();
    manager.start_background_tasks();
    prime_cpu();
    let listener = UnixListener::bind(&sock)?;
    {
        // после bind: клиенты уже могут подключаться, ensure сериализован
        let manager = Arc::clone(&manager);
        // the engine starts after resume: it reopens only what resume leaves to it (§4)
        std::thread::spawn(move || {
            manager.resume_on_start(&was_running);
            manager.start_engine();
        });
    }
    dinfo!(
        "daemon",
        "protoagentd {} listening on {}",
        protoagent_protocol::VERSION,
        sock.display()
    );
    let _ = protoagent_protocol::client::write_daemon_pid(daemon_pid);
    {
        let manager = Arc::clone(&manager);
        let sock = sock.clone();
        std::thread::spawn(move || {
            let mut signals = signal_hook::iterator::Signals::new([
                signal_hook::consts::SIGTERM,
                signal_hook::consts::SIGINT,
            ])
            .expect("signals");
            if let Some(sig) = signals.forever().next() {
                dinfo!("daemon", "signal {sig}, stopping sessions");
                // снимок с running → следующий старт поднимет их (resume-on-start)
                manager.reg.persist_now();
                manager.shutdown.store(true, Ordering::SeqCst);
                std::thread::scope(|scope| {
                    for info in manager.list() {
                        if info.status == Status::Running {
                            let m = &manager;
                            scope.spawn(move || m.stop(&info.name));
                        }
                    }
                });
                let _ = std::fs::remove_file(&sock);
                std::process::exit(0);
            }
        });
    }
    let active_conns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let Some(slot) = ConnSlot::try_acquire(&active_conns, MAX_CONNS) else {
                    dwarn!(
                        "daemon",
                        "connection limit ({MAX_CONNS}) reached, dropping client"
                    );
                    continue;
                };
                let manager = Arc::clone(&manager);
                if let Err(e) = std::thread::Builder::new()
                    .name("conn".into())
                    .spawn(move || {
                        let _slot = slot;
                        serve(manager, s);
                    })
                {
                    dwarn!("daemon", "spawn conn thread: {e}");
                }
            }
            Err(e) => dwarn!("daemon", "accept: {e}"),
        }
    }
    Ok(())
}

/// Upper bound on concurrent daemon client connections to prevent thread exhaustion.
const MAX_CONNS: usize = 512;
/// Maximum time a freshly accepted client may take to finish the `Hello` handshake.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

struct ConnSlot {
    counter: Arc<std::sync::atomic::AtomicUsize>,
}

impl ConnSlot {
    fn try_acquire(counter: &Arc<std::sync::atomic::AtomicUsize>, max: usize) -> Option<Self> {
        let mut cur = counter.load(Ordering::Relaxed);
        loop {
            if cur >= max {
                return None;
            }
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => {
                    return Some(Self {
                        counter: Arc::clone(counter),
                    })
                }
                Err(next) => cur = next,
            }
        }
    }
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

pub fn serve(manager: Arc<Manager>, stream: UnixStream) {
    serve_with_timeout(manager, stream, HANDSHAKE_TIMEOUT);
}

fn serve_with_timeout(
    manager: Arc<Manager>,
    stream: UnixStream,
    handshake_timeout: std::time::Duration,
) {
    let mut w = stream.try_clone().expect("try_clone");
    let mut r = stream;

    // Bound the pre-handshake read/write so a silent client cannot pin a conn thread forever.
    let _ = r.set_read_timeout(Some(handshake_timeout));
    let _ = w.set_write_timeout(Some(handshake_timeout));

    // handshake
    let hello: Hello = match read_json(&mut r) {
        Ok(h) => h,
        Err(_) => return,
    };
    if hello.proto != PROTO_VERSION {
        let _ = write_json(
            &mut w,
            &HelloAck {
                proto: PROTO_VERSION,
                server: format!("incompatible (want {PROTO_VERSION})"),
                caps: None,
            },
        );
        return;
    }
    if write_json(
        &mut w,
        &HelloAck {
            proto: PROTO_VERSION,
            server: format!("protoagentd/{}", protoagent_protocol::VERSION),
            caps: Some(
                protoagent_protocol::cap::ALL
                    .iter()
                    .map(|c| c.to_string())
                    .collect(),
            ),
        },
    )
    .is_err()
    {
        return;
    }

    // Clear handshake timeouts: Watch/Attach connections may legitimately stay idle.
    let _ = r.set_read_timeout(None);
    let _ = w.set_write_timeout(None);

    // запросы
    loop {
        let (binary, payload) = match read_frame(&mut r) {
            Ok(x) => x,
            Err(_) => return, // клиент отключился
        };
        if binary {
            return; // бинарные фреймы только от attach-клиентов на attach-коннекте
        }
        let wire: WireRequest = match serde_json::from_slice(&payload) {
            Ok(x) => x,
            Err(e) => {
                let _ = write_json(&mut w, &err(0, &e.to_string()));
                continue;
            }
        };
        let req_id = wire.id;
        let req = wire.action;

        if let Request::Attach {
            name,
            after_off,
            feed,
        } = &req
        {
            let resp = match manager.reg.get(name) {
                Ok(_) => Response {
                    ok: true,
                    ..Default::default()
                },
                Err(e) => error_response(&e),
            };
            let ok = resp.ok;
            if write_json(&mut w, &resp).is_err() {
                return;
            }
            if !ok {
                continue;
            }
            // attach-коннект становится выделенным
            attach_stream(&manager, &mut r, &mut w, name, *after_off, *feed);
            return;
        }

        if let Request::Watch = req {
            let resp = Response {
                ok: true,
                id: req_id,
                ..Default::default()
            };
            if write_json(&mut w, &resp).is_ok() {
                watch_stream(&manager, &mut w);
            }
            return;
        }

        let mut resp = dispatch(&manager, req);
        resp.id = req_id;
        if write_json(&mut w, &resp).is_err() {
            return;
        }
    }
}

fn dispatch(manager: &Arc<Manager>, req: Request) -> Response {
    match req {
        Request::List => json_ok(manager.list()),
        Request::Health => json_ok(manager.reg.health(manager.daemon_pid)),
        Request::Create {
            name,
            profile,
            workdir,
            env,
        } => answer(manager.create(&name, &profile, &workdir, None, env)),
        Request::Ensure {
            name,
            profile,
            workdir,
            session_id,
            env,
            fork_from,
        } => answer(match fork_from {
            Some(from) => manager.fork(&name, &profile, &workdir, &from, env),
            None => manager.ensure(&name, &profile, &workdir, session_id, env),
        }),
        Request::Stop { name } => wrap_ok(manager.user_stop(&name)),
        Request::SetColor { name, color } => wrap_ok(manager.set_color(&name, color)),
        Request::Halt { on } => {
            let r = manager.halt(on);
            dinfo!("daemon", "halt {on}: {}", outcome(&r));
            wrap_ok(r)
        }
        Request::Input { name, data } => wrap_ok(manager.session_write(&name, &data)),
        Request::AnswerPermission {
            name,
            request_id,
            response,
        } => wrap_ok(manager.answer_permission(&name, &request_id, response)),
        Request::Control { name, request } => match manager.control(&name, request) {
            Ok(data) => json_ok(data),
            Err(e) => error_response(&e),
        },
        Request::Notify {
            name,
            kind,
            message,
            worker,
        } => wrap_ok(manager.notify(&name, kind, &message, worker)),
        Request::Hook { name, raw } => wrap_ok(manager.hook(&name, &raw)),
        Request::Resize { name, cols, rows } => wrap_ok(manager.session_resize(&name, cols, rows)),
        Request::Artifacts { name } => answer(manager.artifacts(&name)),
        Request::ReadFile { path, offset, len } => answer(read_chunk(&path, offset, len)),
        Request::WriteFile {
            path,
            data,
            expected_mtime_ms,
        } => answer(write_fs_file(&path, &data, expected_mtime_ms)),
        Request::ListFiles {
            path,
            offset,
            limit,
        } => answer(list_files(&path, offset, limit)),
        Request::StatFile { path } => answer(stat_file(&path)),
        Request::CreateDir { path } => wrap_ok(create_dir_path(&path)),
        Request::RenamePath { from, to } => wrap_ok(rename_fs_path(&from, &to)),
        Request::DeletePath { path, recursive } => {
            wrap_ok(delete_fs_path(&manager.reg.home, &path, recursive))
        }
        Request::Screen { name, lines } => answer(manager.reg.get(&name).map(|s| {
            let log = s.log.lock().unwrap();
            if s.headless {
                plain_tail(&log.tail(crate::registry::SCREEN_TAIL), lines as usize)
            } else {
                s.screen_locked(&log).styled_tail(lines as usize)
            }
        })),
        Request::Signal { name, sig } => wrap_ok(manager.signal(&name, sig)),
        Request::Restart { name, profile } => {
            let r = manager.restart(&name, profile);
            dinfo!("daemon", "restart {name}: {}", outcome(&r));
            wrap_ok(r)
        }
        Request::Delete { name } => wrap_ok(manager.delete(&name)),
        Request::AssignmentNew {
            workdir,
            spec,
            start,
            fork_from,
        } => wrap_assignment(
            manager,
            manager.assignment_new(&workdir, spec, start, fork_from),
        ),
        Request::AssignmentOpen { workdir, key } => {
            let r = manager.assignment_open(&workdir, &key);
            // a UI Restart arrives here; without this line a lost click is invisible
            dinfo!("daemon", "open {key} in {workdir}: {}", outcome(&r));
            wrap_assignment(manager, r)
        }
        Request::AssignmentUpdate {
            workdir,
            key,
            patch,
        } => wrap_assignment(manager, manager.assignment_update(&workdir, &key, patch)),
        Request::AssignmentDelete { workdir, key } => {
            wrap_assignment(manager, manager.assignment_delete(&workdir, &key))
        }
        Request::AssignmentOrder { workdir, ids } => {
            let r = protoagent_core::store::Store::open_in(&manager.reg.home, &workdir)
                .and_then(|s| s.set_order(&ids));
            manager.reg.projects_changed();
            wrap_ok(r)
        }
        Request::Machine => json_ok(machine(manager)),
        Request::Projects => json_ok(protoagent_core::project::summaries(&manager.reg.home)),
        Request::ProjectForget { workdir } => {
            let r = protoagent_core::store::recent_remove(&manager.reg.home, &workdir);
            manager.reg.projects_changed();
            wrap_ok(r.map(drop))
        }
        Request::ProjectCreate {
            parent,
            name,
            desc,
            init_git,
        } => {
            let r = create_project(&manager.reg.home, &parent, &name, &desc, init_git);
            if r.is_ok() {
                manager.reg.projects_changed();
            }
            answer(r)
        }
        Request::ListDirs { path } => answer(list_dirs(&manager.reg.home, &path)),
        Request::Project {
            workdir,
            open,
            summarize,
        } => {
            let home = &manager.reg.home;
            if summarize {
                // a project that cannot be read answers its error below
                if let Ok(jobs) = protoagent_core::project::summary_jobs(home, &workdir) {
                    manager.summarizer.offer(jobs);
                }
            }
            answer(protoagent_core::project::snapshot(home, &workdir, open))
        }
        Request::Activity { workdir, key } => answer(protoagent_core::project::activity(
            &manager.reg.home,
            &workdir,
            &key,
        )),
        Request::Assignments { workdir } => answer(protoagent_core::project::assignments(
            &manager.reg.home,
            &workdir,
        )),
        Request::Github {
            urls,
            heads,
            focused,
        } => json_ok(github::poll(
            &manager.github,
            &manager.reg.home,
            &urls,
            &heads,
            focused,
        )),
        Request::Linear { items } => {
            json_ok(protoagent_core::linear::poll(&manager.linear, &items))
        }
        Request::GithubPr { url } => {
            gh_answer(with_github(manager, |c| github::pr_detail(c, &url)))
        }
        Request::GithubMerge { url, head_oid } => {
            let r = with_github(manager, |c| {
                let mut d = github::pr_detail(c, &url)?;
                // pin the head the user confirmed: GitHub refuses if commits landed since
                d.head_oid = head_oid;
                github::merge(c, &d)
            });
            if r.is_ok() {
                github::invalidate(&manager.github, &url);
            }
            gh_answer(r.map(|()| serde_json::Value::Null))
        }
        Request::GithubCiLog { url, lines } => gh_answer(with_github(manager, |c| {
            github::ci_log(c, &url, lines as usize)
        })),
        Request::Pipelines { workdir } => answer(manager.pipelines(&workdir)),
        Request::RunStart {
            workdir,
            pipeline,
            task,
            trust,
            headless,
        } => answer(manager.run_start(&workdir, &pipeline, &task, trust, headless)),
        Request::Runs { workdir } => answer(manager.runs(&workdir)),
        Request::RunAction {
            workdir,
            run,
            verb,
            reason,
        } => wrap_ok(manager.run_action(&workdir, &run, verb, &reason)),
        Request::RunDelete { workdir, run } => wrap_ok(manager.run_delete(&workdir, &run)),
        Request::Handoff { name, blocked } => wrap_ok(manager.handoff(&name, blocked)),
        Request::MovePlan { workdir, key } => answer(manager.move_plan(&workdir, &key)),
        Request::MoveExport { workdir, key, to } => {
            let r = manager.move_export(&workdir, &key, &to);
            dinfo!("daemon", "move {key} in {workdir} to {to}: {}", outcome(&r));
            manager.reg.projects_changed();
            answer(r)
        }
        Request::MoveRead { token, name, off } => {
            answer(manager.move_read(&token, &name, off, protoagent_protocol::MOVE_CHUNK))
        }
        Request::MoveReadPacked { token, name, off } => {
            let r = manager.move_read(&token, &name, off, protoagent_protocol::MOVE_CHUNK_PACKED);
            answer(r.map(|b| protoagent_protocol::pack_chunk(&b)))
        }
        Request::MoveWritePacked {
            token,
            name,
            off,
            data,
        } => {
            let r = protoagent_protocol::unpack_chunk(&data)
                .and_then(|d| manager.move_write(&token, &name, off, &d));
            wrap_ok(r)
        }
        Request::MoveWrite {
            token,
            name,
            off,
            data,
        } => wrap_ok(manager.move_write(&token, &name, off, &data)),
        Request::MoveImport { workdir, package } => {
            let r = manager.move_import(&workdir, package);
            dinfo!("daemon", "move into {workdir}: {}", outcome(&r));
            wrap_assignment(manager, r)
        }
        Request::RoleSave { workdir, role } => {
            let r = (|| -> anyhow::Result<String> {
                let wd = protoagent_core::store::Store::open_in(&manager.reg.home, &workdir)?
                    .workdir
                    .to_string_lossy()
                    .into_owned();
                let role: protoagent_core::roles::Role = serde_json::from_value(role)?;
                let id = protoagent_core::roles::save(&wd, role)?;
                manager.reg.projects_changed();
                Ok(id)
            })();
            answer(r)
        }
        Request::RoleDelete { workdir, role_id } => {
            let r = (|| -> anyhow::Result<()> {
                let wd = protoagent_core::store::Store::open_in(&manager.reg.home, &workdir)?
                    .workdir
                    .to_string_lossy()
                    .into_owned();
                protoagent_core::roles::delete(&wd, &role_id)?;
                manager.reg.projects_changed();
                Ok(())
            })();
            wrap_ok(r)
        }
        Request::RoleStar { workdir, role_id } => {
            let r = (|| -> anyhow::Result<()> {
                let wd = protoagent_core::store::Store::open_in(&manager.reg.home, &workdir)?
                    .workdir
                    .to_string_lossy()
                    .into_owned();
                protoagent_core::roles::toggle_star(&wd, &role_id)?;
                manager.reg.projects_changed();
                Ok(())
            })();
            wrap_ok(r)
        }
        Request::RoleMarkRun { workdir, role_id } => {
            let r = (|| -> anyhow::Result<()> {
                let wd = protoagent_core::store::Store::open_in(&manager.reg.home, &workdir)?
                    .workdir
                    .to_string_lossy()
                    .into_owned();
                protoagent_core::roles::mark_run(&wd, &role_id)?;
                manager.reg.projects_changed();
                Ok(())
            })();
            wrap_ok(r)
        }
        Request::BudgetSet {
            workdir,
            agent,
            high,
            max,
        } => {
            let r = (|| -> anyhow::Result<()> {
                let wd = protoagent_core::store::Store::open_in(&manager.reg.home, &workdir)?
                    .workdir
                    .to_string_lossy()
                    .into_owned();
                protoagent_core::profiles::write_project_budget(&wd, &agent, &high, &max)?;
                manager.reg.projects_changed();
                Ok(())
            })();
            wrap_ok(r)
        }
        _ => err(0, "misplaced action on control connection"),
    }
}

/// Runs `f` with this daemon's GitHub client; a token problem becomes the error text.
fn with_github<T>(
    manager: &Manager,
    f: impl FnOnce(&github::Client) -> Result<T, String>,
) -> Result<T, String> {
    github::client(&manager.github)
        .map_err(|p| p.to_string())
        .and_then(|c| f(&c))
}

/// A GitHub action's result; the error is GitHub's (or the node's token problem) as text.
fn gh_answer<T: serde::Serialize>(r: Result<T, String>) -> Response {
    match r {
        Ok(v) => json_ok(v),
        Err(e) => err(0, &e),
    }
}

/// A request's value as the answer's data, or its error with the error's code.
/// `ReadFile`: a chunk of the file at the absolute `path`. The socket is the user's own, and a
/// client can already run anything in a session, so any file the user can read is served.
fn read_chunk(path: &str, offset: u64, len: u32) -> anyhow::Result<protoagent_protocol::FileChunk> {
    use anyhow::Context;
    use std::io::{Read, Seek, SeekFrom};
    anyhow::ensure!(
        std::path::Path::new(path).is_absolute(),
        "not an absolute path: {path}"
    );
    let mut f = std::fs::File::open(path).with_context(|| format!("open {path}"))?;
    let size = f.metadata()?.len();
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::new();
    f.take(u64::from(len.min(protoagent_protocol::READ_CHUNK)))
        .read_to_end(&mut buf)
        .with_context(|| format!("read {path}"))?;
    Ok(protoagent_protocol::FileChunk::new(size, &buf))
}

/// Builds a [`protoagent_protocol::FileEntry`] from `lstat` (`symlink_metadata`) without
/// following symlinks; for symlinks, reads the link target and probes whether it resolves to
/// a directory or is broken.
fn stat_entry(path: &std::path::Path) -> anyhow::Result<protoagent_protocol::FileEntry> {
    use anyhow::Context;
    use protoagent_protocol::{FileEntry, FileKind};
    use std::os::unix::fs::MetadataExt;
    let meta =
        std::fs::symlink_metadata(path).with_context(|| format!("stat {}", path.display()))?;
    let ft = meta.file_type();
    let kind = if ft.is_symlink() {
        FileKind::Symlink
    } else if ft.is_dir() {
        FileKind::Dir
    } else if ft.is_file() {
        FileKind::File
    } else {
        FileKind::Other
    };
    let (symlink_target, symlink_broken, symlink_is_dir) = if kind == FileKind::Symlink {
        let target = std::fs::read_link(path)
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        match std::fs::metadata(path) {
            Ok(tm) => (target, Some(false), Some(tm.is_dir())),
            Err(_) => (target, Some(true), Some(false)),
        }
    } else {
        (None, None, None)
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let hidden = name.starts_with('.');
    let is_dir_like = kind == FileKind::Dir || symlink_is_dir == Some(true);
    let ext = if is_dir_like {
        String::new()
    } else {
        path.extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Ok(FileEntry {
        name,
        path: path.to_string_lossy().into_owned(),
        kind,
        size: meta.len(),
        mode: meta.mode(),
        mtime_ms,
        ext,
        hidden,
        symlink_target,
        symlink_broken,
        symlink_is_dir,
    })
}

/// `StatFile`: metadata for a single absolute path on the daemon machine.
fn stat_file(path: &str) -> anyhow::Result<protoagent_protocol::FileEntry> {
    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    stat_entry(p)
}

/// `ListFiles`: paginated directory listing for an absolute path on the daemon machine.
/// Sorted deterministically (directories first, then case-insensitive name) before slicing so
/// pagination pages stay consistent.
fn list_files(
    path: &str,
    offset: u32,
    limit: u32,
) -> anyhow::Result<protoagent_protocol::FileListing> {
    use anyhow::Context;
    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    let rd = std::fs::read_dir(p).with_context(|| format!("read dir {path}"))?;
    let mut entries = Vec::new();
    for item in rd {
        let Ok(de) = item else { continue };
        if let Ok(entry) = stat_entry(&de.path()) {
            entries.push(entry);
        }
    }
    entries.sort_by(|a, b| {
        (!a.is_dir_like())
            .cmp(&(!b.is_dir_like()))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    let total = entries.len().min(u32::MAX as usize) as u32;
    let cap = if limit == 0 {
        protoagent_protocol::LIST_FILES_LIMIT
    } else {
        limit.min(protoagent_protocol::LIST_FILES_LIMIT)
    } as usize;
    let start = (offset as usize).min(entries.len());
    let end = start.saturating_add(cap).min(entries.len());
    let truncated = end < entries.len();
    let page = entries.drain(start..end).collect();
    let parent = p.parent().map(|pp| pp.to_string_lossy().into_owned());
    Ok(protoagent_protocol::FileListing {
        path: p.to_string_lossy().into_owned(),
        parent,
        entries: page,
        total,
        truncated,
    })
}

/// Optimistic concurrency error for `Request::WriteFile`; mapped to [`ERR_CONFLICT`].
#[derive(Debug, thiserror::Error)]
#[error("file modified on disk since it was opened (expected {expected} ms, actual {actual} ms)")]
struct FileConflict {
    expected: i64,
    actual: i64,
}

/// `WriteFile`: atomically writes base64-encoded bytes to an absolute path on the daemon machine.
/// Preserves existing permissions, follows an existing non-broken symlink to its target, and
/// checks `expected_mtime_ms` before replacing.
fn write_fs_file(
    path: &str,
    data_b64: &str,
    expected_mtime_ms: Option<i64>,
) -> anyhow::Result<protoagent_protocol::FileEntry> {
    use anyhow::Context;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    anyhow::ensure!(p.parent().is_some(), "cannot write to filesystem root");

    let bytes =
        protoagent_protocol::FileChunk::decode_b64(data_b64).context("decode file payload")?;
    anyhow::ensure!(
        bytes.len() <= protoagent_protocol::MAX_WRITE_FILE,
        "file exceeds {} byte write limit",
        protoagent_protocol::MAX_WRITE_FILE
    );

    // Resolve symlinks to their target so editing a symlink updates the target file instead of
    // replacing the symlink itself.
    let target = match std::fs::symlink_metadata(p) {
        Ok(lm) if lm.file_type().is_symlink() => {
            std::fs::canonicalize(p).with_context(|| format!("resolve symlink {path}"))?
        }
        Ok(lm) if lm.file_type().is_dir() => {
            anyhow::bail!("cannot write to a directory: {path}");
        }
        Ok(_) | Err(_) => p.to_path_buf(),
    };

    let existing_meta = match std::fs::metadata(&target) {
        Ok(m) => {
            anyhow::ensure!(!m.is_dir(), "cannot write to a directory: {path}");
            Some(m)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("stat {}", target.display())),
    };

    if let (Some(expected), Some(meta)) = (expected_mtime_ms, existing_meta.as_ref()) {
        let actual = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if actual != expected {
            return Err(FileConflict { expected, actual }.into());
        }
    }

    let parent = target
        .parent()
        .context("target path has no parent directory")?;
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".protoagent-write-{pid}-{seq}.tmp"));

    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("create temp file {}", tmp.display()))?;
    let write_res = (|| -> anyhow::Result<()> {
        if let Some(meta) = existing_meta.as_ref() {
            std::fs::set_permissions(&tmp, meta.permissions())
                .with_context(|| format!("set permissions on {}", tmp.display()))?;
        }
        f.write_all(&bytes)
            .with_context(|| format!("write temp file {}", tmp.display()))?;
        f.sync_all()
            .with_context(|| format!("sync temp file {}", tmp.display()))?;
        Ok(())
    })();
    drop(f);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("replace {}", target.display()));
    }
    stat_entry(p)
}

/// `CreateDir`: creates a single directory at an absolute path on the daemon machine.
fn create_dir_path(path: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    anyhow::ensure!(p.parent().is_some(), "cannot create filesystem root");
    std::fs::create_dir(p).with_context(|| format!("create dir {path}"))
}

/// `RenamePath`: renames `from` to `to`, refusing to overwrite an existing destination.
fn rename_fs_path(from: &str, to: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    let src = std::path::Path::new(from);
    let dst = std::path::Path::new(to);
    anyhow::ensure!(src.is_absolute(), "not an absolute path: {from}");
    anyhow::ensure!(dst.is_absolute(), "not an absolute path: {to}");
    anyhow::ensure!(src.parent().is_some(), "cannot rename filesystem root");
    anyhow::ensure!(dst.parent().is_some(), "cannot rename to filesystem root");
    match protoagent_sys::rename_noreplace(src, dst) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            anyhow::bail!("destination already exists: {to}")
        }
        r => r.with_context(|| format!("rename {from} -> {to}")),
    }
}

/// `DeletePath`: removes a file, symlink, or directory (`recursive` for non-empty dirs).
/// Refuses filesystem root and the daemon user's home directory.
fn delete_fs_path(home: &std::path::Path, path: &str, recursive: bool) -> anyhow::Result<()> {
    use anyhow::Context;
    let p = std::path::Path::new(path);
    anyhow::ensure!(p.is_absolute(), "not an absolute path: {path}");
    anyhow::ensure!(p.parent().is_some(), "cannot delete filesystem root");
    if let (Ok(cp), Ok(ch)) = (std::fs::canonicalize(p), std::fs::canonicalize(home)) {
        anyhow::ensure!(cp != ch, "cannot delete home directory");
    }
    let meta = std::fs::symlink_metadata(p).with_context(|| format!("stat {path}"))?;
    if meta.file_type().is_dir() {
        if recursive {
            std::fs::remove_dir_all(p).with_context(|| format!("remove dir {path}"))
        } else {
            std::fs::remove_dir(p).with_context(|| format!("remove dir {path}"))
        }
    } else {
        std::fs::remove_file(p).with_context(|| format!("remove file {path}"))
    }
}

fn expand_home(home: &std::path::Path, raw: &str) -> std::path::PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "~" {
        home.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        home.join(rest)
    } else {
        std::path::PathBuf::from(trimmed)
    }
}

fn create_project(
    home: &std::path::Path,
    parent: &str,
    name: &str,
    desc: &str,
    init_git: bool,
) -> anyhow::Result<String> {
    use anyhow::Context;
    let name = name.trim();
    if name.is_empty() || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        anyhow::bail!("invalid project folder name");
    }
    let parent_dir = expand_home(home, parent);
    let full = parent_dir.join(name);
    std::fs::create_dir_all(&full).with_context(|| format!("create folder {}", full.display()))?;
    if init_git && !full.join(".git").exists() {
        let out = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&full)
            .output()
            .context("run git init")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            anyhow::bail!("git init failed: {err}");
        }
    }
    let full_str = full.to_string_lossy().to_string();
    protoagent_core::store::project_init(&full_str, name, desc.trim())?;
    let _ = protoagent_core::project::snapshot(home, &full_str, true);
    Ok(full_str)
}

fn list_dirs(home: &std::path::Path, raw: &str) -> anyhow::Result<protoagent_protocol::DirListing> {
    use anyhow::Context;
    let target = expand_home(home, raw);
    let resolved = std::fs::canonicalize(&target).unwrap_or(target);
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(&resolved)
        .with_context(|| format!("read directory {}", resolved.display()))?
    {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        if entry.path().is_dir() {
            dirs.push(name);
        }
    }
    dirs.sort_by_key(|d| d.to_lowercase());
    let parent = resolved
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .filter(|p| !p.is_empty());
    Ok(protoagent_protocol::DirListing {
        path: resolved.to_string_lossy().to_string(),
        parent,
        dirs,
    })
}

fn answer<T: serde::Serialize>(r: anyhow::Result<T>) -> Response {
    match r {
        Ok(v) => json_ok(v),
        Err(e) => error_response(&e),
    }
}

fn wrap_assignment(
    manager: &Manager,
    r: anyhow::Result<protoagent_core::store::Assignment>,
) -> Response {
    // a failed request may have written too (worktree added, session started)
    manager.reg.projects_changed();
    answer(r)
}

/// `ok` or the error chain, for the daemon log.
fn outcome<T>(r: &anyhow::Result<T>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => format!("error: {e:#}"),
    }
}

fn wrap_ok(r: anyhow::Result<()>) -> Response {
    match r {
        Ok(()) => Response {
            ok: true,
            ..Default::default()
        },
        Err(e) => error_response(&e),
    }
}

/// An error answer with its machine-readable code, if the error has one.
fn error_response(e: &anyhow::Error) -> Response {
    let code = if e.is::<crate::registry::SessionNotFound>() {
        Some(protoagent_protocol::ERR_NOT_FOUND.to_string())
    } else if e.is::<crate::pipelines::Untrusted>() {
        Some(protoagent_protocol::ERR_UNTRUSTED.to_string())
    } else if e.is::<FileConflict>() {
        Some(protoagent_protocol::ERR_CONFLICT.to_string())
    } else {
        None
    };
    Response {
        code,
        ..err(0, &e.to_string())
    }
}

fn err(id: u64, msg: &str) -> Response {
    Response {
        id,
        error: Some(msg.into()),
        ..Default::default()
    }
}

fn json_ok(data: impl serde::Serialize) -> Response {
    Response {
        ok: true,
        data: Some(serde_json::to_value(data).unwrap_or_default()),
        ..Default::default()
    }
}

/// Watch connection: the session list now and after every change. Unchanged lists are not
/// resent (stats tick every second), except as a heartbeat 5 s after the last write — the
/// failed write is how a client that went away ends this thread.
fn watch_stream(manager: &Arc<Manager>, w: &mut UnixStream) {
    const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(5);
    let mut seen = manager.reg.generation();
    let mut last: Option<Arc<[u8]>> = None;
    let mut written = std::time::Instant::now();
    loop {
        let bytes = manager.watch_update(seen);
        // by time since the write: the watchdog notifies every second, so a wait never times out
        if last.as_ref() != Some(&bytes) || written.elapsed() >= HEARTBEAT {
            if write_frame(w, &bytes, false).is_err() {
                return;
            }
            last = Some(bytes);
            written = std::time::Instant::now();
        }
        seen = manager.reg.wait_change(seen, HEARTBEAT);
    }
}

/// Потоковая передача сессии: tail → tail_end → live. Ввод от клиента → PTY.
///
/// Phases, in wire order: the replay (`Gap`, tail frames, `tail_end`), the status of a
/// session that is already over, then live output with client input on its own thread,
/// and the end (final status, unsubscribe, socket shutdown).
fn attach_stream(
    manager: &Arc<Manager>,
    r: &mut UnixStream,
    w: &mut UnixStream,
    name: &str,
    after_off: u64,
    feed: bool,
) {
    let session = match manager.reg.get(name) {
        Ok(s) => s,
        Err(e) => {
            let _ = write_json(
                w,
                &AttachEvent::Status {
                    status: e.to_string(),
                    exit_code: -1,
                },
            );
            return;
        }
    };

    // Хвост, позиция и подписка — под локом лога: ридер сессии пишет лог и
    // делает broadcast под ним же, поэтому между хвостом и live нет дыр/дублей.
    // a stopped session shows the daemon's screen, not the raw log: the log was drawn for sizes
    // the pane no longer has, and replayed at another width its redraws overlap
    let stopped = session.status() == Status::Stopped;
    let (tail, replay, total, (sub_id, rx)) = {
        let log = session.log.lock().unwrap();
        let total = log.total_len();
        let replay = replay_from(after_off, total);
        let tail = match replay {
            Replay::Missed(n) => log.tail(n as usize),
            // headless output is raw NDJSON, never a VT100 screen snapshot
            // the feed the daemon keeps, not the raw log: no deltas, nothing cut by a tail
            Replay::Snapshot | Replay::Gap if session.headless && feed => {
                session.feed_snapshot(&log)
            }
            Replay::Snapshot | Replay::Gap if session.headless => {
                log.tail(crate::registry::HEADLESS_TAIL)
            }
            _ if stopped => session.screen_locked(&log).snapshot(),
            // a screen still pending would be built at 80×24, not the width the log was drawn
            // for; the client parses the raw tail at its own size instead.
            // shortcut: a peek that built the screen first brings the 80×24 snapshot back;
            // persist the PTY size if that shows up
            Replay::Snapshot | Replay::Gap
                if session
                    .screen_pending
                    .load(std::sync::atomic::Ordering::Acquire) =>
            {
                log.tail(crate::registry::SCREEN_TAIL)
            }
            Replay::Snapshot | Replay::Gap => session.screen_locked(&log).snapshot(),
        };
        (tail, replay, total, session.hub.subscribe())
    };
    if !send_tail(w, &tail, replay, after_off, total) || send_ended(w, &session) {
        // the client is gone, or a finished session has no live events: no thread to hold
        session.hub.unsubscribe(sub_id);
        return;
    }

    let input_thread = spawn_input(manager, &session, r, name);
    if let Some((status, exit_code)) = stream_live(w, &rx) {
        let _ = write_json(w, &AttachEvent::Status { status, exit_code });
    }

    session.hub.unsubscribe(sub_id);
    // input-поток висит в read_frame, а r/w закроются только после join — без shutdown
    // взаимная блокировка: хаб отцепил отставшего клиента, клиент ждёт данных вечно.
    // EOF → клиент переподключается с cursor и получает Gap + хвост.
    let _ = r.shutdown(std::net::Shutdown::Both);
    let _ = input_thread.join();
}

/// A cursor further behind than this is stale: `Gap` + snapshot instead of the missed bytes.
const TAIL_MAX: u64 = 512 * 1024;

/// What an attach replays before live output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Replay {
    /// `after_off == 0`: a client starting from a blank terminal gets the screen as it is
    /// now, not a replay that starts mid-screen without the modes set at startup.
    Snapshot,
    /// The cursor is stale (past the history, or lagging more than `TAIL_MAX`, so the
    /// bytes after it are rotated out or too many): `Gap`, then the snapshot; the client
    /// resets its screen.
    Gap,
    /// A plain reconnect keeps its terminal and gets the bytes it missed.
    Missed(u64),
}

/// The cursor is the length of the kept history (`total`, rotated segments included).
fn replay_from(after_off: u64, total: u64) -> Replay {
    if after_off == 0 {
        Replay::Snapshot
    } else if after_off > total || total - after_off > TAIL_MAX {
        Replay::Gap
    } else {
        Replay::Missed(total - after_off)
    }
}

/// Sends `Gap` (if stale), the tail in frames of at most 32 KB and `tail_end`. A snapshot
/// counts into the client's cursor like output; `tail_end` resets the cursor right after.
/// False when the client is gone.
fn send_tail(w: &mut UnixStream, tail: &[u8], replay: Replay, after_off: u64, total: u64) -> bool {
    if replay == Replay::Gap {
        let _ = write_json(w, &AttachEvent::Gap { dropped: after_off });
    }
    for chunk in tail.chunks(32 * 1024) {
        if write_frame(w, chunk, true).is_err() {
            return false;
        }
    }
    let _ = write_json(w, &AttachEvent::TailEnd { offset: total });
    true
}

/// Sends the status of a session that is already over; true then: no live events follow.
fn send_ended(w: &mut UnixStream, session: &crate::registry::Session) -> bool {
    let status = session.status();
    if status == Status::Running {
        return false;
    }
    let code = session.snapshot().exit_code;
    let _ = write_json(
        w,
        &AttachEvent::Status {
            status: status.as_str().into(),
            exit_code: code,
        },
    );
    true
}

/// Reads client input and resizes: binary frames go to the PTY, JSON frames are resizes.
/// Ends when the socket or the child is gone.
fn spawn_input(
    manager: &Arc<Manager>,
    session: &Arc<crate::registry::Session>,
    r: &UnixStream,
    name: &str,
) -> std::thread::JoinHandle<()> {
    let session_for_input = Arc::clone(session);
    let reg = manager.reg.clone();
    let mut r2 = r.try_clone().expect("try_clone");
    std::thread::Builder::new()
        .name(format!("in-{name}"))
        .spawn(move || loop {
            match read_frame(&mut r2) {
                Ok((binary, payload)) => {
                    let child = session_for_input.child.lock().unwrap().clone();
                    let Some(child) = child else { return };
                    if binary {
                        if child.write(&payload).is_err() {
                            return;
                        }
                        session_for_input.queue_echo(&payload);
                        if session_for_input.user_input(&payload) {
                            reg.notify();
                        }
                    } else if let Ok(ev) = serde_json::from_slice::<ResizeMsg>(&payload) {
                        let _ = session_for_input.resize(ev.cols, ev.rows);
                    }
                }
                Err(_) => return,
            }
        })
        .expect("spawn input thread")
}

/// Streams session output and size changes until its status (returned, to be sent as the last
/// frame), the hub dropping a lagging subscriber (the channel closes: `None`) or a failed write
/// (`None`).
fn stream_live(w: &mut UnixStream, rx: &crate::hub::HubRx) -> Option<(String, i32)> {
    use std::ops::ControlFlow::{Break, Continue};
    // one batch buffer per stream: built from a fresh small Vec, a frame regrew to BATCH
    let mut buf = Vec::new();
    while let Ok(ev) = rx.recv() {
        let first = match ev {
            HubEvent::Output(data) => data,
            ev => match control(w, ev) {
                Break(end) => return end,
                Continue(()) => continue,
            },
        };
        // nothing else queued: the shared buffer goes out as is, no copy per subscriber
        let (out, ctl): (&[u8], _) = match rx.try_recv().ok() {
            None => (&first, None),
            Some(next) => {
                let mut next = Some(next);
                let queued = || next.take().or_else(|| rx.try_recv().ok());
                buf.clear();
                buf.extend_from_slice(&first);
                let ctl = batch(&mut buf, queued);
                (&buf, ctl)
            }
        };
        if write_frame(w, out, true).is_err() {
            return None;
        }
        if let Some(Break(end)) = ctl.map(|ev| control(w, ev)) {
            return end;
        }
    }
    None
}

/// A non-output hub event on an attach stream: a size goes out as an event and the stream
/// goes on; a status ends it (returned for the caller to send) and so does a failed write.
fn control(w: &mut UnixStream, ev: HubEvent) -> std::ops::ControlFlow<Option<(String, i32)>> {
    use std::ops::ControlFlow::{Break, Continue};
    match ev {
        HubEvent::Status(s, code) => Break(Some((s, code))),
        HubEvent::Size(cols, rows) => match write_json(w, &AttachEvent::Size { cols, rows }) {
            Ok(_) => Continue(()),
            Err(_) => Break(None),
        },
        HubEvent::Output(_) => Continue(()),
    }
}

/// The hub hands out PTY reads as they come — ~116 B each under a flood (`seq`), ~300k
/// frames/s, three syscalls each: the 1024-event queue overflowed and the client was
/// dropped about once a second. Whatever is already queued goes out as one frame.
const BATCH: usize = 256 << 10;

/// Glues already queued output onto `first` while under `BATCH`; any other event (a status,
/// a size) ends the batch and is returned so it goes out right after it, in order.
fn batch(out: &mut Vec<u8>, mut queued: impl FnMut() -> Option<HubEvent>) -> Option<HubEvent> {
    while out.len() < BATCH {
        match queued() {
            Some(HubEvent::Output(data)) => out.extend_from_slice(&data),
            Some(ev) => return Some(ev),
            None => break,
        }
    }
    None
}

#[derive(serde::Deserialize)]
struct ResizeMsg {
    #[serde(default)]
    cols: u16,
    #[serde(default)]
    rows: u16,
}

/// Last `n` lines of a headless session's log as plain unstyled `ScreenLine`s.
fn plain_tail(bytes: &[u8], n: usize) -> Vec<protoagent_protocol::ScreenLine> {
    if n == 0 {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .map(|l| {
            vec![protoagent_protocol::Segment {
                text: (*l).to_string(),
                ..Default::default()
            }]
        })
        .collect()
}

/// CPU ticks `(busy, total)` of the previous `machine` call (or of the daemon start, see
/// `prime_cpu`): cpu_pct averages since then.
/// and the cpu_pct it gave, answered again while a new interval is too short
static LAST_CPU: std::sync::Mutex<(Option<(u64, u64)>, f32)> = std::sync::Mutex::new((None, 0.0));

/// Gives the first `machine` call something to average over without sleeping.
pub fn prime_cpu() {
    LAST_CPU.lock().unwrap().0 = protoagent_sys::cpu_ticks();
}

/// CPU % between two `(busy, total)` tick samples; None when the interval is under ~0.25 s
/// of all cores (two calls at once: the second would read about 0 %).
fn cpu_pct(prev: (u64, u64), now: (u64, u64), cores: u32) -> Option<f32> {
    let (b0, t0) = prev;
    let (b1, t1) = now;
    // ticks are summed over cores at ~100 per core-second
    let total = t1
        .checked_sub(t0)
        .filter(|&t| t >= u64::from(cores.max(1)) * 25)?;
    Some((b1.saturating_sub(b0) as f32 * 100.0 / total as f32).clamp(0.0, 100.0))
}

fn machine(manager: &Manager) -> protoagent_protocol::Machine {
    let now = protoagent_sys::cpu_ticks();
    let cpu_pct = {
        // under one lock: concurrent calls each get a distinct interval or the last answer
        let mut last = LAST_CPU.lock().unwrap();
        match (last.0, now) {
            (Some(prev), Some(now)) => match cpu_pct(prev, now, protoagent_sys::cores()) {
                Some(p) => {
                    *last = (Some(now), p);
                    p
                }
                None => last.1,
            },
            (None, now) => {
                last.0 = now;
                0.0
            }
            (Some(_), None) => 0.0,
        }
    };
    let home = &manager.reg.home;
    let (mem_used, mem_total) = protoagent_sys::memory();
    let (disk_used, disk_total) = protoagent_sys::disk_usage(home);
    protoagent_protocol::Machine {
        cpu_pct,
        cores: protoagent_sys::cores(),
        mem_used,
        mem_total,
        disk_used,
        disk_total,
        disk_path: home.to_string_lossy().into_owned(),
        load1: protoagent_sys::load1(),
        uptime_s: protoagent_sys::uptime_s(),
        agents: manager.reg.running() as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file past one chunk comes back whole over several `ReadFile` replies, then empty.
    #[test]
    fn read_chunk_pages_through_a_file() {
        let dir = std::env::temp_dir().join(format!("pa-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a b.bin");
        let data: Vec<u8> = (0..protoagent_protocol::READ_CHUNK as usize + 3)
            .map(|i| i as u8)
            .collect();
        std::fs::write(&f, &data).unwrap();
        let p = f.to_str().unwrap();
        let (mut got, mut off) = (Vec::new(), 0);
        loop {
            let c = read_chunk(p, off, u32::MAX).unwrap();
            assert_eq!(c.size, data.len() as u64);
            let b = c.bytes().unwrap();
            if b.is_empty() {
                break;
            }
            off += b.len() as u64;
            got.extend(b);
        }
        assert_eq!(got, data);
        assert!(
            read_chunk("rel/path", 0, 1).is_err(),
            "a relative path is refused"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_files_and_stat_file_cover_metadata_symlinks_and_pagination() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("pa-listfiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("Alpha.RS"), b"fn main() {}").unwrap();
        std::fs::write(dir.join(".hidden"), b"x").unwrap();
        symlink(dir.join("sub"), dir.join("link_dir")).unwrap();
        symlink(dir.join("missing"), dir.join("broken_link")).unwrap();

        let p = dir.to_str().unwrap();
        let all = list_files(p, 0, 0).unwrap();
        assert_eq!(all.total, 5);
        assert!(!all.truncated);
        assert!(all.parent.is_some());
        // dirs (including symlink-to-dir) come first, case-insensitive
        assert_eq!(all.entries[0].name, "link_dir");
        assert!(all.entries[0].is_dir_like());
        assert_eq!(all.entries[0].kind, protoagent_protocol::FileKind::Symlink);
        assert_eq!(all.entries[0].symlink_broken, Some(false));
        assert_eq!(all.entries[1].name, "sub");
        assert_eq!(all.entries[1].kind, protoagent_protocol::FileKind::Dir);

        let alpha = all.entries.iter().find(|e| e.name == "Alpha.RS").unwrap();
        assert_eq!(alpha.ext, "rs");
        assert_eq!(alpha.size, 12);
        assert!(!alpha.hidden);

        let hidden = all.entries.iter().find(|e| e.name == ".hidden").unwrap();
        assert!(hidden.hidden);
        assert_eq!(hidden.ext, "");

        let broken = all
            .entries
            .iter()
            .find(|e| e.name == "broken_link")
            .unwrap();
        assert_eq!(broken.kind, protoagent_protocol::FileKind::Symlink);
        assert_eq!(broken.symlink_broken, Some(true));
        assert!(!broken.is_dir_like());

        // pagination
        let p1 = list_files(p, 0, 2).unwrap();
        assert_eq!(p1.entries.len(), 2);
        assert_eq!(p1.total, 5);
        assert!(p1.truncated);
        let p2 = list_files(p, 2, 10).unwrap();
        assert_eq!(p2.entries.len(), 3);
        assert!(!p2.truncated);

        // stat_file + relative path rejection
        let st = stat_file(dir.join("Alpha.RS").to_str().unwrap()).unwrap();
        assert_eq!(st.name, "Alpha.RS");
        assert_eq!(st.size, 12);
        assert!(list_files("rel/dir", 0, 0).is_err());
        assert!(stat_file("rel/file").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fs_mutations_create_rename_delete_and_guard_unsafe_paths() {
        let dir = std::env::temp_dir().join(format!("pa-fsmut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let sub = dir.join("folder");
        create_dir_path(sub.to_str().unwrap()).unwrap();
        assert!(sub.is_dir());

        let renamed = dir.join("folder2");
        rename_fs_path(sub.to_str().unwrap(), renamed.to_str().unwrap()).unwrap();
        assert!(!sub.exists() && renamed.is_dir());

        // overwrite refused
        let other = dir.join("other");
        create_dir_path(other.to_str().unwrap()).unwrap();
        let err = rename_fs_path(renamed.to_str().unwrap(), other.to_str().unwrap()).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("destination already exists: {}", other.display())
        );
        assert!(renamed.is_dir() && other.is_dir());

        // a file onto an existing file: refused, both contents intact
        let (fa, fb) = (dir.join("fa.txt"), dir.join("fb.txt"));
        std::fs::write(&fa, b"A").unwrap();
        std::fs::write(&fb, b"B").unwrap();
        let err = rename_fs_path(fa.to_str().unwrap(), fb.to_str().unwrap()).unwrap_err();
        assert!(
            err.to_string().starts_with("destination already exists"),
            "{err}"
        );
        assert_eq!(std::fs::read(&fa).unwrap(), b"A");
        assert_eq!(std::fs::read(&fb).unwrap(), b"B");
        let fc = dir.join("fc.txt");
        rename_fs_path(fa.to_str().unwrap(), fc.to_str().unwrap()).unwrap();
        assert!(!fa.exists());
        assert_eq!(std::fs::read(&fc).unwrap(), b"A");

        // non-empty dir requires recursive = true
        std::fs::write(renamed.join("f.txt"), b"hi").unwrap();
        assert!(delete_fs_path(&dir, renamed.to_str().unwrap(), false).is_err());
        delete_fs_path(&dir, renamed.to_str().unwrap(), true).unwrap();
        assert!(!renamed.exists());

        // safety guards: root, home, relative paths
        assert!(delete_fs_path(&dir, "/", true).is_err());
        assert!(delete_fs_path(&dir, dir.to_str().unwrap(), true).is_err());
        assert!(create_dir_path("rel/dir").is_err());
        assert!(rename_fs_path("rel/a", "/tmp/b").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The second of two calls at once answers the last value, not about 0 % (#318).
    #[test]
    fn cpu_pct_needs_a_long_enough_interval() {
        // 4 cores, 1 s: 400 ticks, half busy
        assert_eq!(cpu_pct((0, 0), (200, 400), 4), Some(50.0));
        assert_eq!(cpu_pct((200, 400), (201, 402), 4), None, "a few ms later");
        assert_eq!(
            cpu_pct((200, 400), (100, 300), 4),
            None,
            "counters went back"
        );
    }

    #[test]
    fn replay_from_cursor() {
        // a fresh client gets the screen, even from an empty log
        assert_eq!(replay_from(0, 0), Replay::Snapshot);
        assert_eq!(replay_from(0, 10 * TAIL_MAX), Replay::Snapshot);
        // a reconnect gets what it missed, nothing when it is up to date
        assert_eq!(replay_from(100, 100), Replay::Missed(0));
        assert_eq!(replay_from(100, 150), Replay::Missed(50));
        assert_eq!(replay_from(1, TAIL_MAX + 1), Replay::Missed(TAIL_MAX));
        // lagging more than TAIL_MAX, or a cursor past the history (another log): stale
        assert_eq!(replay_from(1, TAIL_MAX + 2), Replay::Gap);
        assert_eq!(replay_from(101, 100), Replay::Gap);
    }

    fn queue(evs: Vec<HubEvent>) -> impl FnMut() -> Option<HubEvent> {
        let mut evs = evs.into_iter();
        move || evs.next()
    }

    #[test]
    fn batch_glues_queued_output() {
        let out = |d: &[u8]| HubEvent::Output(d.into());
        // an empty queue ends the batch
        let mut b = b"a".to_vec();
        let st = batch(&mut b, queue(vec![out(b"b"), out(b"c")]));
        assert_eq!(b, b"abc".to_vec());
        assert!(st.is_none());
        // a status ends it and output queued after it stays unread
        let mut q = queue(vec![
            out(b"b"),
            HubEvent::Status("exited".into(), 3),
            out(b"x"),
        ]);
        let mut b = b"a".to_vec();
        let st = batch(&mut b, &mut q);
        assert!(matches!(st, Some(HubEvent::Status(ref s, 3)) if s == "exited"));
        assert_eq!(b, b"ab".to_vec());
        assert!(matches!(q(), Some(HubEvent::Output(d)) if &*d == b"x"));
        // BATCH reached: the rest waits for the next frame (the last read may overshoot)
        let mut q = queue(vec![out(&[0; 10]), out(b"next")]);
        let mut b = vec![0; BATCH - 1];
        let st = batch(&mut b, &mut q);
        assert_eq!(b.len(), BATCH + 9);
        assert!(st.is_none());
        assert!(q().is_some());
    }

    #[test]
    fn plain_tail_takes_last_lines_without_vt_wrapping() {
        let data = b"{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n";
        let got = plain_tail(data, 2);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0][0].text, "{\"b\":2}");
        assert_eq!(got[1][0].text, "{\"c\":3}");
        assert!(plain_tail(data, 0).is_empty());
    }

    #[test]
    fn conn_slot_caps_and_releases() {
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let s1 = ConnSlot::try_acquire(&counter, 2).expect("slot 1");
        let s2 = ConnSlot::try_acquire(&counter, 2).expect("slot 2");
        assert!(ConnSlot::try_acquire(&counter, 2).is_none());
        drop(s1);
        let _s3 = ConnSlot::try_acquire(&counter, 2).expect("slot 3 after release");
        drop(s2);
        assert_eq!(counter.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn serve_closes_stalled_handshake_after_timeout() {
        let dir = std::env::temp_dir().join(format!("pa-hs-timeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let manager = Arc::new(Manager::new(dir.clone(), std::process::id() as i32));
        let (server_end, _client_end) = UnixStream::pair().expect("pair");
        let t0 = std::time::Instant::now();
        serve_with_timeout(manager, server_end, std::time::Duration::from_millis(50));
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(1),
            "stalled handshake did not time out promptly: {:?}",
            t0.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_project_and_list_dirs() {
        let dir = std::env::temp_dir().join(format!("pa-proj-srv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("projects/.hidden")).unwrap();
        std::fs::create_dir_all(dir.join("projects/alpha")).unwrap();

        let created = create_project(&dir, "~/projects", "beta", "Demo", true).unwrap();
        let created_path = std::path::Path::new(&created);
        assert!(created_path.join(".protoagent").is_dir());
        assert!(created_path.join(".git").is_dir());

        let listing = list_dirs(&dir, "~/projects").unwrap();
        assert_eq!(listing.dirs, vec!["alpha", "beta"]);
        assert!(listing.parent.is_some());

        assert!(create_project(&dir, "~/projects", "../escape", "", false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
