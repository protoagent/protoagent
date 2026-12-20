//! `ui.json` glue: the window from `UiState` and back.

use crate::*;

impl App {
    /// The window as `ui.json` left it; the screen and the tabs open once the daemon is up.
    /// The file holds the local node's paths, as before the keys (`ui_state` writes them back).
    pub(crate) fn from_ui(ui: UiState) -> Self {
        let mut nodes = App::default().nodes;
        if let Some(n) = nodes.get_mut(&NodeId::local()) {
            n.seen_ready = ui.seen_ready.clone();
        }
        let prefs = ui.prefs.clone().sanitized();
        termw::set_font_size(prefs.term_font);
        let (keys, key_warnings) = keys_table::Keymap::from_config(&prefs.keys);
        for w in &key_warnings {
            eprintln!("[keys] {w}");
        }
        let mut files = app::FilesUi::default();
        files.model.view = match ui.files_view.as_str() {
            "tree" => protoagent_ui_lib::files_model::ViewMode::Tree,
            "grid" => protoagent_ui_lib::files_model::ViewMode::Grid,
            "columns" => protoagent_ui_lib::files_model::ViewMode::Columns,
            _ => protoagent_ui_lib::files_model::ViewMode::Table,
        };
        files.model.show_hidden = ui.files_hidden;
        files.editor.sidebar_w = ui.files_sidebar_w.clamp(180.0, 520.0);
        files.editor.md_split_ratio = ui.files_md_split.clamp(0.25, 0.75);
        App {
            layout: app::Layout {
                rail_open: ui.rail_open,
                inspector_open: ui.inspector_open,
                rail_w: ui.rail_w.clamp(160.0, 520.0),
                insp_w: ui.insp_w.clamp(220.0, 640.0),
                ..Default::default()
            },
            files,
            launch: {
                let mut opts = ui.launch.clone();
                opts.sanitize_for_agent(&ui.new_agent);
                app::LaunchUi {
                    agent: ui.new_agent.clone(),
                    opts,
                    ..Default::default()
                }
            },
            rail: app::RailUi {
                order: (ui.order.iter())
                    .map(|(p, ids)| (ProjectKey::local(p), ids.clone()))
                    .collect(),
                project_order: ui.project_order.iter().map(ProjectKey::local).collect(),
                pinned: ui.pinned.iter().map(ProjectKey::local).collect(),
                collapsed: ui.collapsed.iter().map(ProjectKey::local).collect(),
                folded_nodes: ui.folded_nodes.iter().map(|s| NodeId::new(s)).collect(),
                tab_colors: ui
                    .tab_colors
                    .iter()
                    .map(|(id, &c)| (SessionKey::local(id.clone()), c))
                    .collect(),
                ..Default::default()
            },
            nodes,
            prefs,
            keys: app::KeysUi {
                map: keys,
                warnings: key_warnings,
                ..Default::default()
            },
            restore: Some(ui.clone()),
            saved: ui,
            ..Default::default()
        }
    }

    pub(crate) fn ui_state(&self) -> UiState {
        let screen = if self.screen == Screen::Terminal
            && self.ws.focused_key().is_some_and(SessionKey::is_settings)
        {
            self.settings_return.as_ref().unwrap_or(&self.screen)
        } else {
            &self.screen
        };
        let screen = match screen {
            Screen::Home | Screen::Node(_) => SavedScreen::Home,
            // shortcut: ui.json holds local paths only, so a node's screens reopen as Home;
            // give its entries a node field when reopening them matters
            Screen::Project(p) | Screen::Prs(p, _) | Screen::Run(p, _) if !p.node.is_local() => {
                SavedScreen::Home
            }
            Screen::Project(p) | Screen::Prs(p, _) | Screen::Run(p, _) => SavedScreen::Project {
                path: p.path.clone(),
            },
            Screen::Terminal => SavedScreen::Terminal {
                path: String::new(),
                id: String::new(),
            },
        };
        // ui.json keeps its format: the local node's paths; a remote node's rail order, pins
        // and folds last for the window only (see the shortcut above)
        let local = |k: &&ProjectKey| k.node.is_local();
        let paths = |keys: &mut dyn Iterator<Item = &ProjectKey>| {
            keys.filter(local)
                .map(|k| k.path.clone())
                .collect::<Vec<_>>()
        };
        let state = UiState {
            rail_open: self.layout.rail_open,
            inspector_open: self.layout.inspector_open,
            new_agent: self.launch.agent.clone(),
            launch: self.launch.opts.clone(),
            rail_w: self.layout.rail_w,
            insp_w: self.layout.insp_w,
            files_view: match self.files.model.view {
                protoagent_ui_lib::files_model::ViewMode::Table => "",
                protoagent_ui_lib::files_model::ViewMode::Tree => "tree",
                protoagent_ui_lib::files_model::ViewMode::Grid => "grid",
                protoagent_ui_lib::files_model::ViewMode::Columns => "columns",
            }
            .to_string(),
            files_hidden: self.files.model.show_hidden,
            files_sidebar_w: self.files.editor.sidebar_w,
            files_md_split: self.files.editor.md_split_ratio,
            files_tabs: self.files.editor.saved_tabs(),
            files_active_tab: self.files.editor.active.unwrap_or(0),
            order: (self.rail.order.iter())
                .filter(|(k, _)| k.node.is_local())
                .map(|(k, ids)| (k.path.clone(), ids.clone()))
                .collect(),
            project_order: paths(&mut self.rail.project_order.iter()),
            pinned: paths(&mut self.rail.pinned.iter()).into_iter().collect(),
            collapsed: paths(&mut self.rail.collapsed.iter()).into_iter().collect(),
            folded_nodes: self
                .rail
                .folded_nodes
                .iter()
                .map(|n| n.as_str().to_string())
                .collect(),
            seen_ready: self.local().seen_ready.clone(),
            tab_colors: self
                .rail
                .tab_colors
                .iter()
                .filter(|(k, _)| k.node.is_local())
                .map(|(k, &c)| (k.id.clone(), c))
                .collect(),
            prefs: self.prefs.clone(),
            ..self.saved.clone()
        };
        // do not overwrite the saved screen before restore completes
        if self.restore.is_some() {
            return state;
        }
        UiState {
            screen,
            tabs: self.ws.save(),
            active_tab: 0,
            ..state
        }
    }

    /// Restores the window from ui.json: tabs (calling ensure for each session) and screen.
    pub(crate) fn restore_ui(&mut self, ui: UiState) -> Vec<Task<Msg>> {
        let mut tasks = Vec::new();
        let mut tabs = ui.tabs.clone();
        // pre-tab format: a single session on the terminal screen
        if let SavedScreen::Terminal { path, id } = &ui.screen {
            if tabs.is_empty() && !id.is_empty() {
                tabs.push(persist::SavedTab {
                    layout: persist::SavedNode::Pane {
                        path: path.clone(),
                        id: id.clone(),
                        node: String::new(),
                        toggled: Vec::new(),
                    },
                    focus: id.clone(),
                    focus_node: String::new(),
                    window: false,
                });
            }
        }
        // a node's pane is not checked here: its tunnel is not up yet, and `ensure_listed`
        // below closes a session that is gone
        let mut windows = Vec::new();
        let opened = self.ws.restore(
            &tabs,
            ui.active_tab,
            |node, path, _id| !node.is_local() || project_exists(path),
            || {
                let (id, open) = iced::window::open(crate::app::windows::settings());
                windows.push(open.map(|id| Msg::Window(WindowMsg::Opened(id))));
                crate::workspace::Win::Os(id)
            },
        );
        tasks.extend(windows);
        self.sync_feed_views();
        // the order ui.json kept before the nodes did moves to the local node
        for (project, ids) in &self.rail.order {
            tasks.push(self.send_order(project.clone(), ids.clone()));
        }
        let mut projects: Vec<ProjectKey> = Vec::new();
        for (project, session) in opened {
            let (path, id, d) = (
                project.path.clone(),
                session.id.clone(),
                Daemon::for_node(&session.node),
            );
            if !projects.contains(&project) {
                projects.push(project);
            }
            tasks.push(perform(
                move || app::ensure_listed(&d, &path, &id).map(|_| String::new()),
                move |r| done(r, Some(session)),
            ));
        }
        for p in &projects {
            tasks.push(self.refresh(p));
        }
        match ui.screen {
            SavedScreen::Project { path } if project_exists(&path) => {
                tasks.push(Task::done(Msg::Nav(NavMsg::OpenProject(
                    ProjectKey::local(path),
                ))));
            }
            SavedScreen::Terminal { .. } if !self.ws.is_empty() => {
                self.screen = Screen::Terminal;
                self.selected = self
                    .ws
                    .focused()
                    .map(|t| (t.project.clone(), t.session.clone()));
            }
            _ => {}
        }
        if !ui.files_tabs.is_empty() {
            tasks.push(self.restore_file_tabs(&ui.files_tabs, ui.files_active_tab));
        }
        tasks
    }
}
