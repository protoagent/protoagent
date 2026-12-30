//! Config tab state and handlers: category selection, multi-file skill
//! bundle expansion, template creation (`Request::WriteFile`), and write-only `.env.proto`
//! integration secret updates (`Request::SetProjectSecret`).

use crate::*;
use protoagent_core::project_config::IntegrationStatus;
use std::collections::BTreeSet;

/// Sections shown in the left sidebar of the project `Config` tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConfigSection {
    Instructions,
    #[default]
    Skills,
    Hooks,
    SettingsMcp,
    Integrations,
}

/// Template types creatable from the `Config` tab via `Request::WriteFile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewTemplateKind {
    Skill,
    Command,
    Hook,
}

impl NewTemplateKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Command => "command",
            Self::Hook => "hook",
        }
    }
}

/// Write-only form for setting or rotating a secret key in `<project>/.env.proto`.
#[derive(Debug, Clone)]
pub struct SecretForm {
    pub key: String,
    pub label: String,
    pub value: String,
    pub is_custom: bool,
    pub saving: bool,
    pub error: Option<String>,
}

/// Inline form for creating a new skill, command, or hook from a starter template.
#[derive(Debug, Clone)]
pub struct NewTemplateForm {
    pub kind: NewTemplateKind,
    pub name: String,
    pub creating: bool,
    pub error: Option<String>,
}

/// UI state of the project `Config` tab.
#[derive(Debug, Default)]
pub struct ConfigUi {
    pub section: ConfigSection,
    /// Absolute `entry_path` values of currently expanded multi-file skill bundles.
    pub expanded_skills: BTreeSet<String>,
    pub secret_form: Option<SecretForm>,
    pub new_form: Option<NewTemplateForm>,
    /// Secret keys with an in-flight daemon update (`Set` or `Clear`).
    pub secret_busy: BTreeSet<String>,
}

/// Messages routed to [`App::handle_config`].
#[derive(Debug, Clone)]
pub enum ConfigMsg {
    /// Opens a project's `Config` tab (`:config:<path>`) in the workspace.
    Open(ProjectKey),
    SelectSection(ProjectKey, ConfigSection),
    ToggleSkillBundle(ProjectKey, String),
    OpenFile(NodeId, String),
    OpenFolder(NodeId, String),
    OpenNew(ProjectKey, NewTemplateKind),
    NewName(ProjectKey, String),
    CancelNew(ProjectKey),
    SubmitNew(ProjectKey),
    Created {
        project: ProjectKey,
        path: String,
        res: Result<(), String>,
    },
    OpenSecretForm {
        project: ProjectKey,
        key: String,
        label: String,
        is_custom: bool,
    },
    SecretKeyInput(ProjectKey, String),
    SecretValueInput(ProjectKey, String),
    CancelSecretForm(ProjectKey),
    SubmitSecret(ProjectKey),
    ClearSecret {
        project: ProjectKey,
        key: String,
    },
    SecretUpdated {
        project: ProjectKey,
        key: String,
        cleared: bool,
        res: Result<Vec<IntegrationStatus>, String>,
    },
    RunUsedByRole {
        project: ProjectKey,
        role_name: String,
    },
}

fn valid_slug(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn template_target(
    project_dir: &str,
    kind: NewTemplateKind,
    slug: &str,
) -> (String, String, &'static str) {
    let base = project_dir.trim_end_matches('/');
    match kind {
        NewTemplateKind::Skill => (
            format!("{base}/.claude/skills/{slug}"),
            format!("{base}/.claude/skills/{slug}/SKILL.md"),
            "---\ndescription: Describe when to use this skill\n---\n\n# Skill instructions\n",
        ),
        NewTemplateKind::Command => (
            format!("{base}/.claude/commands"),
            format!("{base}/.claude/commands/{slug}.md"),
            "---\ndescription: Describe what this command does\n---\n\n",
        ),
        NewTemplateKind::Hook => (
            format!("{base}/.protoagent/hooks"),
            format!("{base}/.protoagent/hooks/{slug}.json"),
            "{\n  \"hooks\": {\n    \"Stop\": [\n      {\n        \"hooks\": [\n          { \"type\": \"command\", \"command\": \"echo hook\" }\n        ]\n      }\n    ]\n  }\n}\n",
        ),
    }
}

impl App {
    pub(crate) fn handle_config(&mut self, msg: ConfigMsg) -> Task<Msg> {
        match msg {
            ConfigMsg::Open(project) => {
                let key = SessionKey::config(&project);
                self.open_tool_tab(&project, &key);
                if self.states.contains_key(&project) {
                    return Task::none();
                }
                let d = Daemon::for_node(&project.node);
                let wd = project.path.clone();
                let summarize = self.prefs.summaries;
                perform(
                    move || data::open_project(&d, &wd, summarize),
                    |r| match r {
                        Ok(s) => Msg::Nav(NavMsg::ProjectLoaded(s, false)),
                        Err(e) => Msg::Done(Err(format!("{e:#}")), None),
                    },
                )
            }
            ConfigMsg::SelectSection(project, section) => {
                self.config_of_mut(&project).section = section;
                Task::none()
            }
            ConfigMsg::ToggleSkillBundle(project, entry_path) => {
                let ui = self.config_of_mut(&project);
                if !ui.expanded_skills.remove(&entry_path) {
                    ui.expanded_skills.insert(entry_path);
                }
                Task::none()
            }
            ConfigMsg::OpenFile(node, path) => {
                self.handle(Msg::Files(FilesMsg::Editor(app::EditorMsg::OpenOn {
                    node,
                    path,
                    line: None,
                })))
            }
            ConfigMsg::OpenFolder(node, path) => {
                self.handle(Msg::Files(FilesMsg::OpenAt(node, path)))
            }
            ConfigMsg::OpenNew(project, kind) => {
                self.config_of_mut(&project).new_form = Some(NewTemplateForm {
                    kind,
                    name: String::new(),
                    creating: false,
                    error: None,
                });
                Task::none()
            }
            ConfigMsg::NewName(project, name) => {
                if let Some(form) = &mut self.config_of_mut(&project).new_form {
                    form.name = name;
                    form.error = None;
                }
                Task::none()
            }
            ConfigMsg::CancelNew(project) => {
                self.config_of_mut(&project).new_form = None;
                Task::none()
            }
            ConfigMsg::SubmitNew(project) => {
                let Some(form) = self.config_of_mut(&project).new_form.as_mut() else {
                    return Task::none();
                };
                if form.creating {
                    return Task::none();
                }
                let slug = form.name.trim().to_ascii_lowercase();
                if !valid_slug(&slug) {
                    form.error = Some("Use lowercase letters, digits, '-' or '_'.".into());
                    return Task::none();
                }
                form.creating = true;
                form.error = None;
                let (dir, file_path, content) = template_target(&project.path, form.kind, &slug);
                let d = Daemon::for_node(&project.node);
                let path_for_msg = file_path.clone();
                perform(
                    move || {
                        d.with_conn(|c| {
                            let _ = c.create_dir(&dir);
                            c.write_file(&file_path, content.as_bytes(), None)
                        })
                        .map(|_| ())
                        .map_err(|e| format!("{e:#}"))
                    },
                    move |res| {
                        Msg::Config(ConfigMsg::Created {
                            project,
                            path: path_for_msg,
                            res,
                        })
                    },
                )
            }
            ConfigMsg::Created { project, path, res } => match res {
                Ok(()) => {
                    self.config_of_mut(&project).new_form = None;
                    let open = self.open_file_on(project.node.clone(), path, true);
                    let d = Daemon::for_node(&project.node);
                    let wd = project.path.clone();
                    let summarize = self.prefs.summaries;
                    let refresh = perform(
                        move || data::open_project(&d, &wd, summarize),
                        |r| match r {
                            Ok(s) => Msg::Nav(NavMsg::ProjectLoaded(s, false)),
                            Err(e) => Msg::Done(Err(format!("{e:#}")), None),
                        },
                    );
                    Task::batch([open, refresh])
                }
                Err(err) => {
                    if let Some(form) = &mut self.config_of_mut(&project).new_form {
                        form.creating = false;
                        form.error = Some(err);
                    }
                    Task::none()
                }
            },
            ConfigMsg::OpenSecretForm {
                project,
                key,
                label,
                is_custom,
            } => {
                self.config_of_mut(&project).secret_form = Some(SecretForm {
                    key,
                    label,
                    value: String::new(),
                    is_custom,
                    saving: false,
                    error: None,
                });
                Task::none()
            }
            ConfigMsg::SecretKeyInput(project, key) => {
                if let Some(form) = &mut self.config_of_mut(&project).secret_form {
                    form.key = key.to_ascii_uppercase();
                    form.error = None;
                }
                Task::none()
            }
            ConfigMsg::SecretValueInput(project, value) => {
                if let Some(form) = &mut self.config_of_mut(&project).secret_form {
                    form.value = value;
                    form.error = None;
                }
                Task::none()
            }
            ConfigMsg::CancelSecretForm(project) => {
                self.config_of_mut(&project).secret_form = None;
                Task::none()
            }
            ConfigMsg::SubmitSecret(project) => {
                let ui = self.config_of_mut(&project);
                let Some(form) = ui.secret_form.as_mut() else {
                    return Task::none();
                };
                if form.saving {
                    return Task::none();
                }
                let key = form.key.trim().to_string();
                if key.is_empty() {
                    form.error = Some("Key name is required.".into());
                    return Task::none();
                }
                if form.value.is_empty() {
                    form.error = Some("Secret value cannot be empty.".into());
                    return Task::none();
                }
                form.saving = true;
                form.error = None;
                let value = form.value.clone();
                ui.secret_busy.insert(key.clone());
                let d = Daemon::for_node(&project.node);
                let wd = project.path.clone();
                let key_for_msg = key.clone();
                perform(
                    move || {
                        let mut c = d.connect_or_start().map_err(|e| format!("{e:#}"))?;
                        protoagent_core::client::daemon::set_project_secret(
                            &mut c,
                            &wd,
                            &key,
                            Some(&value),
                        )
                        .map_err(|e| format!("{e:#}"))
                    },
                    move |res| {
                        Msg::Config(ConfigMsg::SecretUpdated {
                            project,
                            key: key_for_msg,
                            cleared: false,
                            res,
                        })
                    },
                )
            }
            ConfigMsg::ClearSecret { project, key } => {
                self.config_of_mut(&project).secret_busy.insert(key.clone());
                let d = Daemon::for_node(&project.node);
                let wd = project.path.clone();
                let key_for_msg = key.clone();
                perform(
                    move || {
                        let mut c = d.connect_or_start().map_err(|e| format!("{e:#}"))?;
                        protoagent_core::client::daemon::set_project_secret(&mut c, &wd, &key, None)
                            .map_err(|e| format!("{e:#}"))
                    },
                    move |res| {
                        Msg::Config(ConfigMsg::SecretUpdated {
                            project,
                            key: key_for_msg,
                            cleared: true,
                            res,
                        })
                    },
                )
            }
            ConfigMsg::SecretUpdated {
                project,
                key,
                cleared,
                res,
            } => {
                let ui = self.config_of_mut(&project);
                ui.secret_busy.remove(&key);
                match res {
                    Ok(integrations) => {
                        ui.secret_form = None;
                        if let Some(st) = self.states.get_mut(&project) {
                            st.config.integrations = integrations;
                        }
                        let verb = if cleared { "cleared" } else { "updated" };
                        self.push_event(&format!("{verb} {key}"), None);
                    }
                    Err(err) => {
                        if let Some(form) = &mut ui.secret_form {
                            if form.key == key {
                                form.saving = false;
                                form.error = Some(err.clone());
                            }
                        }
                        self.push_event(&format!("secret update failed for {key}: {err}"), None);
                    }
                }
                Task::none()
            }
            ConfigMsg::RunUsedByRole { project, role_name } => {
                let role_id = self
                    .states
                    .get(&project)
                    .and_then(|st| st.roles.iter().find(|r| r.name == role_name))
                    .map(|r| r.id.clone());
                if let Some(role) = role_id {
                    self.handle(Msg::Role(RoleMsg::Start { project, role }))
                } else {
                    Task::none()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::project_config::SecretKeyStatus;

    #[test]
    fn project_config_state_toggles_and_template_form() {
        let mut app = App::default();
        let p = ProjectKey {
            node: NodeId::local(),
            path: "/tmp/demo".into(),
        };

        let _ = app.handle_config(ConfigMsg::SelectSection(p.clone(), ConfigSection::Hooks));
        assert_eq!(app.config_of(&p).section, ConfigSection::Hooks);

        let ep = "/tmp/demo/.claude/skills/rust-engineer/SKILL.md".to_string();
        let _ = app.handle_config(ConfigMsg::ToggleSkillBundle(p.clone(), ep.clone()));
        assert!(app.config_of(&p).expanded_skills.contains(&ep));
        let _ = app.handle_config(ConfigMsg::ToggleSkillBundle(p.clone(), ep.clone()));
        assert!(!app.config_of(&p).expanded_skills.contains(&ep));

        let _ = app.handle_config(ConfigMsg::OpenNew(p.clone(), NewTemplateKind::Skill));
        let _ = app.handle_config(ConfigMsg::NewName(p.clone(), "Bad Name!".into()));
        let _ = app.handle_config(ConfigMsg::SubmitNew(p.clone()));
        assert!(
            app.config_of(&p)
                .new_form
                .as_ref()
                .and_then(|f| f.error.as_ref())
                .is_some(),
            "invalid slug shows error"
        );
        let (dir, file, body) = template_target("/tmp/demo", NewTemplateKind::Skill, "my-skill");
        assert_eq!(dir, "/tmp/demo/.claude/skills/my-skill");
        assert_eq!(file, "/tmp/demo/.claude/skills/my-skill/SKILL.md");
        assert!(body.contains("description:"));
    }

    #[test]
    fn project_config_run_entity_targets_default_agent_and_project() {
        let spec = app::sessions::entity_run_assignment(
            "design",
            "claude",
            persist::LaunchOpts::default(),
            "/design".into(),
            Some("d7f0b92a".into()),
            true,
        );
        assert_eq!(spec.name, "design");
        assert_eq!(spec.agent, "claude");
        assert_eq!(spec.prompt, "/design");
        assert_eq!(spec.role, "d7f0b92a");
        assert!(!spec.adhoc);
        assert!(spec.args.contains(&"--permission-mode".to_string()));
        assert!(spec.args.contains(&"dontAsk".to_string()));

        let adhoc = app::sessions::entity_run_assignment(
            "rust-engineer",
            "claude",
            persist::LaunchOpts::default(),
            "/rust-engineer".into(),
            None,
            false,
        );
        assert!(adhoc.adhoc);
        assert!(adhoc.role.is_empty());
        assert_eq!(adhoc.prompt, "/rust-engineer");
    }

    #[test]
    fn integrations_secret_form_updates_and_drops_value() {
        let mut app = App::default();
        let p = ProjectKey {
            node: NodeId::local(),
            path: "/tmp/demo".into(),
        };
        app.states.insert(
            p.clone(),
            ProjectState {
                node: p.node.clone(),
                path: p.path.clone(),
                ..Default::default()
            },
        );

        let _ = app.handle_config(ConfigMsg::OpenSecretForm {
            project: p.clone(),
            key: "LINEAR_API_KEY".into(),
            label: "API key".into(),
            is_custom: false,
        });
        let _ = app.handle_config(ConfigMsg::SecretValueInput(
            p.clone(),
            "lin_secret_123".into(),
        ));
        assert_eq!(
            app.config_of(&p).secret_form.as_ref().unwrap().value,
            "lin_secret_123"
        );

        let updated = vec![IntegrationStatus {
            id: "linear".into(),
            name: "Linear".into(),
            description: "desc".into(),
            configured: true,
            keys: vec![SecretKeyStatus {
                key: "LINEAR_API_KEY".into(),
                label: "API key".into(),
                configured: true,
                required: true,
            }],
            builtin: true,
        }];
        let _ = app.handle_config(ConfigMsg::SecretUpdated {
            project: p.clone(),
            key: "LINEAR_API_KEY".into(),
            cleared: false,
            res: Ok(updated),
        });
        assert!(
            app.config_of(&p).secret_form.is_none(),
            "secret form is cleared after save so no value lingers in UI state"
        );
        assert!(app.states[&p].config.integrations[0].configured);
    }

    #[test]
    fn config_tabs_isolate_projects_and_return() {
        let mut app = App::default();
        let a = ProjectKey::local("/proj-a");
        let b = ProjectKey::local("/proj-b");
        app.states.insert(
            a.clone(),
            ProjectState {
                node: a.node.clone(),
                path: a.path.clone(),
                ..Default::default()
            },
        );
        app.states.insert(
            b.clone(),
            ProjectState {
                node: b.node.clone(),
                path: b.path.clone(),
                ..Default::default()
            },
        );

        let _ = app.handle_config(ConfigMsg::Open(a.clone()));
        let _ = app.handle_config(ConfigMsg::SelectSection(a.clone(), ConfigSection::Hooks));

        let _ = app.handle_config(ConfigMsg::Open(b.clone()));
        assert_eq!(app.config_of(&b).section, ConfigSection::default());
        assert_eq!(app.config_of(&a).section, ConfigSection::Hooks);

        // Open(a) while :config:a lives in Win::Os(_) leaves Win::Main's screen untouched.
        let win_id = iced::window::Id::unique();
        let _ = app.open_tab_window_for_test(win_id, SessionKey::config(&a));
        app.screen = Screen::Home;
        let _ = app.handle_config(ConfigMsg::Open(a.clone()));
        assert_eq!(app.screen, Screen::Home);
        app.ws.merge_into_main(workspace::Win::Os(win_id));

        // Focus :config:/proj-a and open a skill: GoBack returns to :config:/proj-a.
        let cfg_a = SessionKey::config(&a);
        app.ws.open(&a, &cfg_a, None);
        app.screen = Screen::Terminal;
        let _ = app.handle_config(ConfigMsg::OpenFile(
            a.node.clone(),
            "/proj-a/.claude/skills/s/SKILL.md".into(),
        ));
        assert_eq!(app.ws.focused_key(), Some(&SessionKey::files()));
        assert!(!app.files.editor.sidebar_open);
        assert_eq!(
            app.files
                .editor
                .return_to
                .as_ref()
                .map(|r| r.label.as_str()),
            Some("Config")
        );

        let _ = app.handle_files(FilesMsg::Editor(app::EditorMsg::GoBack));
        assert_eq!(app.screen, Screen::Terminal);
        assert_eq!(app.ws.focused_key(), Some(&cfg_a));
    }

    #[test]
    fn project_config_tab_open_file_and_go_back() {
        let mut app = App::default();
        let p = ProjectKey::local("/proj-a");
        app.screen = Screen::Project(p.clone());

        let _ = app.handle(Msg::View(ViewMsg::ProjectTab(ProjectTab::Config)));
        assert_eq!(app.project_tab_of(&p), ProjectTab::Config);
        assert_eq!(app.screen, Screen::Project(p.clone()));

        let _ = app.handle_config(ConfigMsg::OpenFile(
            p.node.clone(),
            "/proj-a/.claude/skills/s/SKILL.md".into(),
        ));
        assert_eq!(app.screen, Screen::Terminal);
        assert_eq!(app.ws.focused_key(), Some(&SessionKey::files()));
        assert!(!app.files.editor.sidebar_open);
        assert_eq!(
            app.files
                .editor
                .return_to
                .as_ref()
                .map(|r| r.label.as_str()),
            Some("Config")
        );

        let _ = app.handle_files(FilesMsg::Editor(app::EditorMsg::GoBack));
        assert_eq!(app.screen, Screen::Project(p.clone()));
        assert_eq!(app.project_tab_of(&p), ProjectTab::Config);
    }

    #[test]
    fn config_open_file_hides_browser_and_open_folder_shows_it() {
        let mut app = App::default();
        let node = NodeId::local();
        let path = "/tmp/demo/.claude/skills/rust-engineer/SKILL.md".to_string();
        let dir = "/tmp/demo/.claude/skills/rust-engineer".to_string();

        app.screen = Screen::Home;
        assert!(app.files.editor.sidebar_open);

        let _ = app.handle_config(ConfigMsg::OpenFile(node.clone(), path.clone()));
        assert_eq!(app.screen, Screen::Terminal);
        assert_eq!(app.ws.focused_key(), Some(&SessionKey::files()));
        assert!(!app.files.editor.sidebar_open);
        assert_eq!(
            app.files.editor.active_tab().map(|t| t.key.path.as_str()),
            Some(path.as_str())
        );

        let _ = app.handle_config(ConfigMsg::OpenFolder(node, dir));
        assert_eq!(app.screen, Screen::Terminal);
        assert_eq!(app.ws.focused_key(), Some(&SessionKey::files()));
        assert!(app.files.editor.sidebar_open);
    }

    #[test]
    fn config_created_skill_opens_editable_without_browser() {
        use iced_code_editor::Message as CodeMsg;
        use protoagent_ui_lib::files_model::MdMode;
        let _focus_guard = app::lock_editor_focus();

        let mut app = App::default();
        let p = ProjectKey {
            node: NodeId::local(),
            path: "/tmp/demo".into(),
        };
        let path = "/tmp/demo/.claude/skills/new-skill/SKILL.md".to_string();
        app.screen = Screen::Home;

        let _ = app.handle_config(ConfigMsg::Created {
            project: p,
            path: path.clone(),
            res: Ok(()),
        });
        assert!(!app.files.editor.sidebar_open);
        let tab = app.files.editor.active_tab().expect("new tab created");
        let key = tab.key.clone();
        let gen = tab.gen;

        let _ = app.handle_files(FilesMsg::Editor(app::EditorMsg::Loaded {
            key,
            gen,
            edit: true,
            res: Ok(app::LoadedFile::Text {
                text: "# Skill\n".into(),
                mtime_ms: Some(1_000),
                size: 8,
                can_write: true,
            }),
        }));
        let doc = app.files.editor.active_tab().unwrap().text_doc().unwrap();
        assert_eq!(doc.md_mode, MdMode::Split);

        let _ = app.handle_files(FilesMsg::Editor(app::EditorMsg::Event(
            CodeMsg::CharacterInput('x'),
        )));
        let content = app
            .files
            .editor
            .active_tab()
            .unwrap()
            .text_doc()
            .unwrap()
            .editor
            .content();
        assert!(
            content.starts_with('x'),
            "expected immediate typing to mutate buffer, got {content:?}"
        );
    }
}
