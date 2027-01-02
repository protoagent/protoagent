//! `dispatch`: a control request routed to its domain's handler. Each handler answers the
//! requests it owns and hands any other back, so a new variant lands in exactly one of them.

use super::*;
use crate::fs::{
    create_dir_path, create_project, delete_fs_path, find_files_cancellable, git_file_diff,
    git_repo_status, git_revert_file, list_dirs, list_files, read_chunk, rename_fs_path,
    replace_in_files, search_files_cancellable, stat_file, write_fs_file,
};
use protoagent_protocol::Request;
use std::ops::ControlFlow;
use std::sync::atomic::AtomicBool;

/// One domain's handler: `Break` with the answer to a request it owns, `Continue` with any other.
type Handler = fn(
    &Arc<Manager>,
    Request,
    &AtomicBool,
    Option<&super::worker_pool::WorkerPoolMetrics>,
) -> ControlFlow<ServerResponse, Request>;

const HANDLERS: [Handler; 7] = [
    sessions,
    fs,
    assignments,
    projects,
    integrations,
    pipelines,
    moves,
];

pub(super) fn check_role(
    manager: &Arc<Manager>,
    req: Request,
    role: &ClientRole,
) -> Result<Request, ServerResponse> {
    match role {
        ClientRole::Step { session } => match req {
            Request::Handoff {
                name,
                blocked,
                verdict,
            } if name.is_empty() || name == *session => Ok(Request::Handoff {
                name: session.clone(),
                blocked,
                verdict,
            }),
            Request::RunLink { name, key, value } if name.is_empty() || name == *session => {
                Ok(Request::RunLink {
                    name: session.clone(),
                    key,
                    value,
                })
            }
            Request::Notify {
                name,
                kind,
                message,
                worker,
            } if name.is_empty() || name == *session => Ok(Request::Notify {
                name: session.clone(),
                kind,
                message,
                worker,
            }),
            Request::Hook { name, raw } if name.is_empty() || name == *session => {
                Ok(Request::Hook {
                    name: session.clone(),
                    raw,
                })
            }
            _ => Err(error_response(&anyhow::Error::new(PermissionDenied(
                "request not permitted on step session ctl socket".into(),
            )))),
        },
        ClientRole::Human => {
            match req {
                Request::Handoff { ref name, .. } => {
                    let is_step = manager.ctl.has(name)
                        || manager.reg.get(name).ok().is_some_and(|s| {
                            let wd = s.workdir.to_string_lossy();
                            protoagent_core::store::read_assignment(
                                std::path::Path::new(&*wd),
                                name,
                            )
                            .is_some_and(|a| !a.run.is_empty())
                        });
                    if is_step {
                        return Err(error_response(&anyhow::Error::new(PermissionDenied(
                            "handoff from a step session is not allowed over the main daemon socket; use PROTOAGENT_CTL"
                                .into(),
                        ))));
                    }
                }
                Request::RunLink { ref name, .. } => {
                    let is_step = manager.ctl.has(name)
                        || manager.reg.get(name).ok().is_some_and(|s| {
                            let wd = s.workdir.to_string_lossy();
                            protoagent_core::store::read_assignment(
                                std::path::Path::new(&*wd),
                                name,
                            )
                            .is_some_and(|a| !a.run.is_empty())
                        });
                    if is_step {
                        return Err(error_response(&anyhow::Error::new(PermissionDenied(
                            "run_link from a step session is not allowed over the main daemon socket; use PROTOAGENT_CTL"
                                .into(),
                        ))));
                    }
                }
                _ => {}
            }
            Ok(req)
        }
    }
}

#[cfg(test)]
pub(crate) fn dispatch(manager: &Arc<Manager>, req: Request) -> ServerResponse {
    let cancel = AtomicBool::new(false);
    dispatch_cancellable_with_role(manager, req, &cancel, &ClientRole::Human, None)
}

pub(super) fn dispatch_cancellable_with_role(
    manager: &Arc<Manager>,
    req: Request,
    cancel: &AtomicBool,
    role: &ClientRole,
    runtime_metrics: Option<&super::worker_pool::WorkerPoolMetrics>,
) -> ServerResponse {
    let mut req = match check_role(manager, req, role) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    for handler in HANDLERS {
        match handler(manager, req, cancel, runtime_metrics) {
            ControlFlow::Break(resp) => return resp,
            ControlFlow::Continue(other) => req = other,
        }
    }
    err(0, "misplaced action on control connection")
}

/// Session lifecycle, input and screen; daemon health and machine stats.
fn sessions(
    manager: &Arc<Manager>,
    req: Request,
    _cancel: &AtomicBool,
    runtime_metrics: Option<&super::worker_pool::WorkerPoolMetrics>,
) -> ControlFlow<ServerResponse, Request> {
    let resp = match req {
        Request::List => json_ok(manager.list()),
        Request::Health => {
            let mut health = manager.reg.health(manager.daemon_pid);
            health.runtime = runtime_metrics.map(super::worker_pool::WorkerPoolMetrics::snapshot);
            json_ok(health)
        }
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
        Request::SessionPermission {
            name,
            request_id,
            decision,
        } => wrap_ok(manager.session_permission(&name, &request_id, decision)),
        Request::SessionControl { name, control } => {
            match manager.session_control(&name, control) {
                Ok(data) => json_ok(data),
                Err(e) => error_response(&e),
            }
        }
        Request::SessionPrompt { name, text, images } => {
            wrap_ok(manager.session_prompt(&name, text, images))
        }
        Request::BlobPut {
            session,
            mime,
            data_b64,
        } => match manager.blob_put(&session, &mime, &data_b64) {
            Ok(blob) => json_ok(serde_json::to_value(blob).unwrap_or(serde_json::Value::Null)),
            Err(e) => error_response(&e),
        },
        Request::BlobGet {
            session,
            sha256,
            offset,
            limit,
        } => match manager.blob_get(&session, &sha256, offset, limit) {
            Ok(slice) => json_ok(serde_json::to_value(slice).unwrap_or(serde_json::Value::Null)),
            Err(e) => error_response(&e),
        },
        Request::FlushWireRing { name } => wrap_ok(manager.flush_wire_rings(name.as_deref())),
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
        Request::Screen { name, lines } => answer(manager.reg.get(&name).map(|s| {
            let mut log = s.log.lock().unwrap();
            if s.headless {
                plain_tail(&log.tail(crate::registry::SCREEN_TAIL), lines as usize)
            } else {
                s.screen_locked(&mut log).styled_tail(lines as usize)
            }
        })),
        Request::Signal { name, sig } => wrap_ok(manager.signal(&name, sig)),
        Request::Restart { name, profile } => {
            let r = manager.restart(&name, profile);
            dinfo!("daemon", "restart {name}: {}", outcome(&r));
            wrap_ok(r)
        }
        Request::Delete { name } => wrap_ok(manager.delete(&name)),
        Request::Machine => json_ok(machine(manager)),
        Request::Handoff {
            name,
            blocked,
            verdict,
        } => wrap_ok(manager.handoff(&name, blocked, verdict)),
        Request::RunLink { name, key, value } => wrap_ok(manager.run_link(&name, key, value)),
        other => return ControlFlow::Continue(other),
    };
    ControlFlow::Break(resp)
}

/// File-system requests of the file browser and the project picker (`crate::fs`).
fn fs(
    manager: &Arc<Manager>,
    req: Request,
    cancel: &AtomicBool,
    _runtime_metrics: Option<&super::worker_pool::WorkerPoolMetrics>,
) -> ControlFlow<ServerResponse, Request> {
    let resp = match req {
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
        Request::FindFiles { root, limit } => answer(find_files_cancellable(&root, limit, cancel)),
        Request::SearchFiles {
            root,
            query,
            case_sensitive,
            regex,
            include_glob,
            limit,
        } => answer(search_files_cancellable(
            &root,
            &query,
            case_sensitive,
            regex,
            &include_glob,
            limit,
            cancel,
        )),
        Request::ReplaceInFiles {
            root,
            query,
            replacement,
            case_sensitive,
            regex,
            include_glob,
            paths,
        } => answer(replace_in_files(
            &root,
            &query,
            &replacement,
            case_sensitive,
            regex,
            &include_glob,
            &paths,
        )),
        Request::GitFileDiff { path } => answer(git_file_diff(&path)),
        Request::GitRepoStatus { root } => answer(git_repo_status(&root)),
        Request::GitRevertFile { path } => wrap_ok(git_revert_file(&path)),
        Request::ListDirs { path } => {
            let os_home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| manager.reg.home.clone());
            answer(list_dirs(&os_home, &path))
        }
        other => return ControlFlow::Continue(other),
    };
    ControlFlow::Break(resp)
}

/// Assignment create / open / update / delete and their order.
fn assignments(
    manager: &Arc<Manager>,
    req: Request,
    _cancel: &AtomicBool,
    _runtime_metrics: Option<&super::worker_pool::WorkerPoolMetrics>,
) -> ControlFlow<ServerResponse, Request> {
    let resp = match req {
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
        other => return ControlFlow::Continue(other),
    };
    ControlFlow::Break(resp)
}

/// Project list, snapshot and creation; project roles and budgets.
fn projects(
    manager: &Arc<Manager>,
    req: Request,
    _cancel: &AtomicBool,
    _runtime_metrics: Option<&super::worker_pool::WorkerPoolMetrics>,
) -> ControlFlow<ServerResponse, Request> {
    let resp = match req {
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
        Request::Project {
            workdir,
            open,
            summarize,
        } => {
            let home = &manager.reg.home;
            let res = protoagent_core::project::snapshot_with_jobs(home, &workdir, open, summarize)
                .map(|(snap, jobs)| {
                    if !jobs.is_empty() {
                        manager.summarizer.offer(jobs);
                    }
                    snap
                });
            answer(res)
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
        Request::SetProjectSecret {
            workdir,
            key,
            value,
        } => {
            // Never log `value`: secret updates are strictly write-only.
            let r =
                (|| -> anyhow::Result<Vec<protoagent_core::project_config::IntegrationStatus>> {
                    let wd = protoagent_core::store::Store::open_in(&manager.reg.home, &workdir)?
                        .workdir;
                    let status = protoagent_core::project_config::set_project_secret(
                        &wd,
                        &key,
                        value.as_deref(),
                    )?;
                    manager.reg.projects_changed();
                    Ok(status)
                })();
            answer(r)
        }
        Request::AgentCatalog { workdir, refresh } => {
            json_ok(manager.agent_catalog(workdir.as_deref(), refresh))
        }
        Request::NodeConfig { refresh } => json_ok(manager.node_config(refresh)),
        other => return ControlFlow::Continue(other),
    };
    ControlFlow::Break(resp)
}

/// GitHub and Linear polls and PR actions.
fn integrations(
    manager: &Arc<Manager>,
    req: Request,
    _cancel: &AtomicBool,
    _runtime_metrics: Option<&super::worker_pool::WorkerPoolMetrics>,
) -> ControlFlow<ServerResponse, Request> {
    let resp = match req {
        Request::Github {
            urls,
            heads,
            focused,
        } => {
            let (view, changed) = github::poll_with_changed(
                &manager.github,
                &manager.reg.home,
                &urls,
                &heads,
                focused,
            );
            if changed {
                manager.reg.github_changed();
            }
            json_ok(view)
        }
        Request::Linear { items } => {
            let (view, changed) =
                protoagent_core::linear::poll_with_changed(&manager.linear, &items);
            if changed {
                manager.reg.linear_changed();
            }
            json_ok(view)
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
                manager.reg.github_changed();
            }
            gh_answer(r.map(|()| serde_json::Value::Null))
        }
        Request::GithubCiLog { url, lines } => gh_answer(with_github(manager, |c| {
            github::ci_log(c, &url, lines as usize)
        })),
        Request::GithubPrOverview { url } => {
            gh_answer(with_github(manager, |c| github::pr_overview(c, &url)))
        }
        Request::GithubPrFileDiff {
            url,
            path,
            base_oid,
            head_oid,
            workdir,
            ignore_ws,
            context,
        } => {
            if let Some(diff) = crate::git_diff::local_pr_file_diff(
                &workdir, &base_oid, &head_oid, &path, ignore_ws, context,
            ) {
                json_ok(diff)
            } else {
                gh_answer(with_github(manager, |c| {
                    github::rest_file_diff(c, &url, &path)
                }))
            }
        }
        Request::GithubPrImageDiff {
            path,
            base_oid,
            head_oid,
            workdir,
        } => gh_answer(crate::git_diff::local_pr_image_diff(
            &workdir, &base_oid, &head_oid, &path,
        )),
        Request::GithubJobLog { url, job_id, lines } => gh_answer(with_github(manager, |c| {
            github::job_log_tail(c, &url, job_id, lines as usize)
        })),
        Request::GithubPrAction { url, action } => {
            let parsed: Result<github::PrAction, String> =
                serde_json::from_value(action).map_err(|e| format!("invalid pr_action: {e}"));
            let r =
                parsed.and_then(|act| with_github(manager, |c| github::pr_action(c, &url, &act)));
            if r.is_ok() {
                github::invalidate(&manager.github, &url);
                manager.reg.github_changed();
            }
            gh_answer(r.map(|()| serde_json::Value::Null))
        }
        other => return ControlFlow::Continue(other),
    };
    ControlFlow::Break(resp)
}

/// Pipelines and their runs.
fn pipelines(
    manager: &Arc<Manager>,
    req: Request,
    _cancel: &AtomicBool,
    _runtime_metrics: Option<&super::worker_pool::WorkerPoolMetrics>,
) -> ControlFlow<ServerResponse, Request> {
    let resp = match req {
        Request::Pipelines { workdir } => answer(manager.pipelines(&workdir)),
        Request::RunStart {
            workdir,
            pipeline,
            task,
            trust,
            headless,
            ticket,
        } => answer(manager.run_start(&workdir, &pipeline, &task, trust, headless, &ticket)),
        Request::Runs { workdir } => answer(manager.runs(&workdir)),
        Request::RunAction {
            workdir,
            run,
            verb,
            reason,
        } => wrap_ok(manager.run_action(&workdir, &run, verb, &reason)),
        Request::RunReplay {
            workdir,
            run,
            step,
            feedback,
        } => wrap_ok(manager.run_replay(&workdir, &run, step, &feedback)),
        Request::RunDelete { workdir, run } => wrap_ok(manager.run_delete(&workdir, &run)),
        Request::IntakeStatus { workdir } => answer(manager.intake_status(&workdir)),
        Request::IntakeAction { workdir, action } => {
            let r = manager.intake_action(&workdir, action);
            if r.is_ok() {
                manager.reg.projects_changed();
            }
            wrap_ok(r)
        }
        Request::StepStart { package } => {
            let token = package.token.clone();
            let r = manager.step_start(package);
            dinfo!("daemon", "step {token} of another node: {}", outcome(&r));
            manager.reg.projects_changed();
            wrap_ok(r)
        }
        Request::StepPoll { token } => answer(manager.step_poll(&token)),
        Request::StepDrop { token, discard } => {
            let r = manager.step_drop(&token, discard);
            manager.reg.projects_changed();
            wrap_ok(r)
        }
        other => return ControlFlow::Continue(other),
    };
    ControlFlow::Break(resp)
}

/// Moving an assignment between nodes.
fn moves(
    manager: &Arc<Manager>,
    req: Request,
    _cancel: &AtomicBool,
    _runtime_metrics: Option<&super::worker_pool::WorkerPoolMetrics>,
) -> ControlFlow<ServerResponse, Request> {
    let resp = match req {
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
        other => return ControlFlow::Continue(other),
    };
    ControlFlow::Break(resp)
}
