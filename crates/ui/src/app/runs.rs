//! Pipeline runs: the run screen's actions and the Pipelines tab. Daemon calls run in `perform`.

use crate::*;
use protoagent_protocol::{DaemonError, RunVerb, ERR_UNTRUSTED};
use protoagent_ui_lib::pipeline_studio::{FindingsFilter, PipelinePreset};
use std::collections::BTreeSet;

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
    /// the run screen's crumb: the project's Pipelines tab on this pipeline
    Back {
        project: ProjectKey,
        pipeline: String,
    },
    /// Pipelines tab: the pipeline shown
    Select(String),
    /// Pipelines tab: the task of the next run
    Task(String),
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
    /// the last lines of a step session: (session id, lines)
    Tail(String, Vec<(String, bool)>),
    /// Pipeline Studio `1B`: open/close preset creator panel
    OpenCreate,
    CloseCreate,
    SetNewName(String),
    PickPreset(PipelinePreset),
    CreatePipeline {
        project: ProjectKey,
    },
    /// Pipeline Studio `2B`: select a node in the preview graph to inspect
    PickPreviewStep(Option<usize>),
    /// Pipeline Studio `3B`: filter or dismiss findings in the run screen's Merged Findings card
    SetFindingsFilter(FindingsFilter),
    ToggleDismissFinding(String, usize),
}

/// Run screen and Pipelines tab state of the window.
pub struct RunsUi {
    /// the step the user picked on the run screen
    pub sel: Option<usize>,
    /// the pipeline shown on the Pipelines tab
    pub pipeline: Option<String>,
    pub task: String,
    /// a `RunStart` is on its way
    pub starting: bool,
    /// the last lines of the step session the run screen shows: (session id, lines)
    pub tail: (String, Vec<(String, bool)>),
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
    /// Pipeline Studio `3B`: active filter and dismissed `(run_id, idx)` pairs in Merged Findings
    pub findings_filter: FindingsFilter,
    pub dismissed_findings: BTreeSet<(String, usize)>,
}

impl Default for RunsUi {
    fn default() -> Self {
        Self {
            sel: None,
            pipeline: None,
            task: String::new(),
            starting: false,
            tail: (String::new(), Vec::new()),
            tail_tries: 0,
            creating: false,
            new_name: String::new(),
            new_preset: PipelinePreset::ParallelAuditAndFix,
            preview_sel: None,
            preview_issues: Vec::new(),
            findings_filter: FindingsFilter::default(),
            dismissed_findings: BTreeSet::new(),
        }
    }
}

/// Lines of a step session's tail on the run screen.
const TAIL: u16 = 8;

impl App {
    pub(crate) fn handle_runs(&mut self, msg: RunMsg) -> Task<Msg> {
        match msg {
            RunMsg::Pick(i) => {
                self.runs.sel = i;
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
                    self.ws.open(&project, &proj_tab, None);
                    self.screen = Screen::Terminal;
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
            RunMsg::Back { project, pipeline } => {
                self.project_tab = ProjectTab::Pipelines;
                self.runs.pipeline = Some(pipeline);
                Task::done(Msg::Nav(NavMsg::OpenProject(project)))
            }
            RunMsg::Select(p) => {
                self.runs.pipeline = Some(p);
                self.runs.preview_sel = None;
                self.runs.preview_issues.clear();
                self.runs.creating = false;
                Task::none()
            }
            RunMsg::Task(t) => {
                self.runs.task = t;
                Task::none()
            }
            RunMsg::Start {
                project,
                pipeline,
                trust,
            } => {
                self.modal = None;
                self.runs.starting = true;
                let (d, task) = (Daemon::for_node(&project.node), self.runs.task.clone());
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
                        self.runs.task.clear();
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
            RunMsg::Tail(id, lines) => {
                if self.runs.tail.0 == id {
                    self.runs.tail.1 = lines;
                }
                Task::none()
            }
            RunMsg::OpenCreate => {
                self.runs.creating = true;
                self.runs.preview_sel = None;
                self.runs.preview_issues.clear();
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
                let file_path = format!("{}/.protoagent/pipelines/{slug}.toml", project.path);
                let d = Daemon::for_node(&project.node);
                self.runs.creating = false;
                self.runs.pipeline = Some(slug.clone());
                self.runs.preview_sel = None;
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
            RunMsg::PickPreviewStep(idx) => {
                self.runs.preview_sel = idx;
                self.runs.preview_issues.clear();
                let pk = match &self.screen {
                    Screen::Project(pk) => Some(pk),
                    _ => None,
                };
                if let (Some(i), Some(pk)) = (idx, pk) {
                    if let Some(p) = self.states.get(pk) {
                        let sel_name = self
                            .runs
                            .pipeline
                            .as_deref()
                            .filter(|s| p.pipelines.iter().any(|(n, _)| n == s))
                            .or_else(|| p.pipelines.first().map(|(n, _)| n.as_str()));
                        if let Some(Ok(spec)) = sel_name
                            .and_then(|n| p.pipelines.iter().find(|(k, _)| k == n))
                            .map(|(_, s)| s)
                        {
                            if let Some(step) = spec.steps.get(i) {
                                let profiles: Vec<protoagent_core::profiles::Profile> = p
                                    .profiles
                                    .iter()
                                    .map(|info| {
                                        protoagent_core::profiles::Profile::builtin(&info.name)
                                            .unwrap_or_else(|| protoagent_core::profiles::Profile {
                                                name: info.name.clone(),
                                                ..Default::default()
                                            })
                                    })
                                    .collect();
                                self.runs.preview_issues =
                                    protoagent_core::pipeline::preflight::check_pipeline(
                                        spec, &p.roles, &profiles,
                                    )
                                    .into_iter()
                                    .filter(|issue| issue.step == step.id)
                                    .map(|issue| issue.message)
                                    .collect();
                            }
                        }
                    }
                }
                Task::none()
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

    /// The run on the screen with the step its panel shows.
    pub(crate) fn run_on_screen(&self) -> Option<(&ProjectState, &protoagent_core::pipeline::Run)> {
        if let Screen::Run(key, id) = &self.screen {
            let p = self.states.get(key)?;
            return Some((p, p.runs.iter().find(|r| r.id == *id)?));
        }
        if self.screen == Screen::Terminal {
            let (key, id) = self.ws.focused_key()?.run_key()?;
            let p = self.states.get(&key)?;
            return Some((p, p.runs.iter().find(|r| r.id == id)?));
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

    /// Called on every tick: the last lines of the session of the step the run panel shows.
    pub(crate) fn run_tail_poll(&mut self) -> Task<Msg> {
        use protoagent_ui_lib::pipeline_view::step_session;
        let Some((p, r, sel)) = self.run_shown() else {
            return Task::none();
        };
        let (i, _) = protoagent_ui_lib::pipeline_view::panel(r, sel);
        let id = step_session(r, i).map(str::to_string);
        // a session that is not alive has a fixed screen: read it once
        let alive = id.as_ref().and_then(|id| p.info_of(id)).is_some_and(|s| {
            matches!(
                s.status,
                protoagent_protocol::Status::Running | protoagent_protocol::Status::Restarting
            )
        });
        let d = Daemon::for_node(&p.key().node);
        let Some(id) = id else {
            self.runs.tail = Default::default();
            return Task::none();
        };
        if !alive && !views::tail_stale(&self.runs.tail, &id, self.runs.tail_tries) {
            return Task::none();
        }
        if self.runs.tail.0 != id {
            self.runs.tail = (id.clone(), Vec::new());
            self.runs.tail_tries = 0;
        }
        self.runs.tail_tries = self.runs.tail_tries.saturating_add(1);
        perform(
            move || {
                let lines = d
                    .with_conn_retry(|c| c.screen(&id, TAIL))
                    .map(views::tail_lines)
                    // an old daemon or a session it no longer holds: no tail
                    .unwrap_or_default();
                (id, lines)
            },
            |(id, lines)| Msg::Run(RunMsg::Tail(id, lines)),
        )
    }
}
