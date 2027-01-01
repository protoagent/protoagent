//! Command palette: open/close, query, navigation and running the selected item.

use crate::*;

/// Command palette messages, `Msg::Palette`.
#[derive(Debug, Clone)]
pub enum PaletteMsg {
    Open,
    Close,
    Query(String),
    Move(i32),
    Exec,
    Run(usize),
}

impl App {
    pub(crate) fn handle_palette(&mut self, msg: PaletteMsg) -> Task<Msg> {
        match msg {
            PaletteMsg::Open => {
                self.palette.open(&self.palette_items());
                let (node, root) = self.default_files_root();
                Task::batch([
                    iced::widget::operation::focus(palette::INPUT_ID),
                    self.ensure_project_files(node, root),
                ])
            }
            PaletteMsg::Close => {
                self.palette.close();
                Task::none()
            }
            PaletteMsg::Query(q) => {
                // Quick Open filters project files by the query: store it before the items
                self.palette.query = q.clone();
                let items = self.palette_items();
                self.palette.query(q, &items);
                Task::none()
            }
            PaletteMsg::Move(d) => {
                let n = self.palette.shown.len();
                let sel = self.palette.sel as i32 + d;
                self.palette.sel = sel.clamp(0, n.saturating_sub(1) as i32) as usize;
                Task::none()
            }
            PaletteMsg::Exec => Task::done(Msg::Palette(PaletteMsg::Run(self.palette.sel))),
            PaletteMsg::Run(i) => self
                .palette_take(i)
                .map_or_else(Task::none, |it| Task::done(it.msg)),
        }
    }

    /// Closes the palette and returns row `i` as it was on screen (`shown`), not as a
    /// rebuilt list would have it now (#215).
    fn palette_take(&mut self, i: usize) -> Option<palette::Item> {
        let it = self.palette.shown.get(i).cloned();
        self.palette.close();
        it
    }

    pub(crate) fn palette_items(&self) -> Vec<palette::Item> {
        let mut items = Vec::new();
        let general = data::general_path();

        // Attention: failed/oom-killed first
        self.palette_attention(&mut items);
        self.palette_screens(&mut items);
        let here = self
            .current_project()
            .unwrap_or_else(|| ProjectKey::local(general.clone()));
        self.palette_new_terminals(&mut items, &here);
        self.palette_actions(&mut items);
        // all sessions of loaded projects → terminal
        self.palette_sessions(&mut items);
        // agent conversations in the current project without an assignment yet
        self.palette_earlier(&mut items, &here);
        // open editor tabs and cached files in the current browser directory (Quick Open)
        self.palette_files(&mut items);
        palette_view(&mut items);
        self.palette_layout(&mut items);
        self.palette_nodes(&mut items);
        items
    }

    /// Quick Open entries for open file tabs, recursive project files (when indexed), and
    /// fallback cached entries in the current browser directory.
    fn palette_files(&self, items: &mut Vec<palette::Item>) {
        use std::collections::HashSet;
        let mut seen = HashSet::new();
        for (idx, tab) in self.files.editor.tabs.iter().enumerate() {
            seen.insert(tab.key.path.clone());
            let mark = if tab.is_dirty() { " ●" } else { "" };
            items.push(palette::Item {
                section: "Files",
                label: format!(
                    "Open tab: {}{mark} ({})",
                    tab.name,
                    views::tilde(&tab.key.path)
                ),
                msg: Msg::Files(FilesMsg::Editor(crate::app::EditorMsg::SelectTab(idx))),
            });
        }
        items.push(palette::Item {
            section: "Files",
            label: "Search in project files (Ctrl+Shift+F)".into(),
            msg: Msg::Files(FilesMsg::OpenProjectSearch),
        });
        if let Some(index) = &self.files.project_files {
            let q = self.palette.query.trim().to_lowercase();
            let tokens: Vec<&str> = q.split_whitespace().collect();
            let mut added = 0usize;
            for rel in &index.files {
                if !tokens.is_empty() {
                    let rl = rel.to_lowercase();
                    if !tokens.iter().all(|tok| rl.contains(tok)) {
                        continue;
                    }
                }
                let full = format!("{}/{}", index.root.trim_end_matches('/'), rel);
                if !seen.insert(full.clone()) {
                    continue;
                }
                items.push(palette::Item {
                    section: "Files",
                    label: format!("File: {rel}"),
                    // the index's node, which need not be the browser's
                    msg: Msg::Files(FilesMsg::Editor(crate::app::EditorMsg::OpenOn {
                        node: index.node.clone(),
                        path: full,
                        line: None,
                    })),
                });
                added += 1;
                if added >= 80 {
                    break;
                }
            }
            if added > 0 {
                return;
            }
        }
        let cwd = &self.files.model.cwd;
        for entry in self.files.model.visible_entries(cwd).into_iter().take(60) {
            if entry.is_dir_like() || !seen.insert(entry.path.clone()) {
                continue;
            }
            items.push(palette::Item {
                section: "Files",
                label: format!("File: {} ({})", entry.name, views::tilde(&entry.path)),
                msg: Msg::Files(FilesMsg::Editor(crate::app::EditorMsg::Open {
                    path: entry.path.clone(),
                    edit: false,
                })),
            });
        }
    }

    /// Group layout commands (`arrange::commands`), while terminals are open.
    fn palette_layout(&self, items: &mut Vec<palette::Item>) {
        let panes = self.ws.panes();
        let focus = (self.ws.focus_at())
            .and_then(|f| panes.iter().position(|p| *p == f))
            .unwrap_or(0);
        for cmd in crate::arrange::commands(panes.len(), focus) {
            items.push(palette::Item {
                section: "Layout",
                label: cmd.label(panes.len()),
                msg: Msg::Pane(PaneMsg::Layout(None, cmd)),
            });
        }
        if let Some(at) = self.ws.focus_at() {
            items.push(palette::Item {
                section: "Layout",
                label: "Move group to a new window".into(),
                msg: Msg::Pane(PaneMsg::ToNewWindow(at)),
            });
        }
    }

    /// Fleet commands: no keys of their own, only here (FLEET-DESIGN decision 4); last, so a
    /// window without nodes lists what it did before.
    fn palette_nodes(&self, items: &mut Vec<palette::Item>) {
        use crate::app::FleetMsg as F;
        let mut push = |label: String, m: F| {
            items.push(palette::Item {
                section: "Nodes",
                label,
                msg: Msg::Fleet(m),
            })
        };
        push("Add node".into(), F::AddOpen);
        if self.has_fleet() {
            push("New session on a node…".into(), F::NewOpen);
        }
        for v in &self.fl.fleet.nodes {
            let id = v.id();
            push(format!("Node {id}"), F::Open(id.clone()));
            push(format!("Open shell on {id}"), F::ShellSession(id.clone()));
            push(
                format!("Restart daemon on {id}"),
                F::RestartDaemon(id.clone()),
            );
            push(format!("Reconnect {id}"), F::Retry(id.clone()));
            push(format!("Remove node {id}"), F::Remove(id));
        }
    }

    fn palette_attention(&self, items: &mut Vec<palette::Item>) {
        use palette::Item;
        for p in self.states.values() {
            for a in &p.assignments {
                let st = a.effective_status(&p.daemon_status);
                if theme::is_failed(&st) {
                    items.push(Item {
                        section: "Attention",
                        label: format!("⟳ Restart (resume): {} · {st}", a.name),
                        msg: Msg::Session(SessionMsg::Restart {
                            project: p.key(),
                            session: p.key().session(&a.id),
                        }),
                    });
                }
            }
        }
    }

    fn palette_screens(&self, items: &mut Vec<palette::Item>) {
        use palette::Item;
        items.push(Item {
            section: "Screens",
            label: "Home".into(),
            msg: Msg::Nav(NavMsg::Home),
        });
        for c in self.nodes.values().flat_map(|n| &n.home.cards) {
            items.push(Item {
                section: "Screens",
                label: if c.general {
                    "Project General (default)".into()
                } else {
                    format!("Project {}", c.name)
                },
                msg: Msg::Nav(NavMsg::OpenProject(c.key())),
            });
        }
    }

    /// "New terminal" per agent of the current project.
    fn palette_new_terminals(&self, items: &mut Vec<palette::Item>, here: &ProjectKey) {
        use palette::Item;
        let here_name = self
            .states
            .get(here)
            .map(|p| p.info.name.clone())
            .unwrap_or_else(|| "General".into());
        let agents: Vec<String> = self
            .states
            .get(here)
            .map(|p| {
                p.profiles
                    .iter()
                    .filter(|x| x.pickable)
                    .map(|x| x.name.clone())
                    .collect()
            })
            .unwrap_or_else(|| vec!["claude".into(), "agy".into(), "opencode".into()]);
        for agent in agents {
            items.push(Item {
                section: "Actions",
                label: format!("New terminal ({agent}) · {here_name}"),
                msg: Msg::Session(SessionMsg::NewAdhoc {
                    project: here.clone(),
                    agent,
                }),
            });
        }
    }

    fn palette_actions(&self, items: &mut Vec<palette::Item>) {
        use palette::Item;
        items.push(Item {
            section: "Actions",
            label: "Projects (open, browse or create)".into(),
            msg: Msg::Fleet(FleetMsg::ProjectsOpen),
        });
        items.push(Item {
            section: "Actions",
            label: "Add project (system dialog)".into(),
            msg: Msg::Nav(NavMsg::PickFolder),
        });
        if let Some((p, a)) = self.inspected() {
            if !a.agent_session_id.is_empty() {
                items.push(Item {
                    section: "Actions",
                    label: format!("Copy session id of {}", a.name),
                    msg: Msg::Window(WindowMsg::CopyText(
                        a.agent_session_id.clone(),
                        "session id copied",
                    )),
                });
            }
            if a.adhoc {
                items.push(Item {
                    section: "Actions",
                    label: format!("Pin {} as role", a.name),
                    msg: Msg::Modal(ModalMsg::Pin {
                        project: p.key(),
                        session: p.key().session(&a.id),
                    }),
                });
            }
        }
        // the focused pane: its header has no buttons
        if self.terminal_focused() {
            if let Some((p, a)) = self.ws.focused_key().and_then(|k| self.find(k)) {
                items.push(Item {
                    section: "Actions",
                    label: format!("Restart session {}", a.name),
                    msg: Msg::Session(SessionMsg::Restart {
                        project: p.key(),
                        session: p.key().session(&a.id),
                    }),
                });
            }
            items.push(Item {
                section: "Actions",
                label: "Split pane right".into(),
                msg: Msg::Pane(PaneMsg::Split(pane_grid::Axis::Vertical)),
            });
            items.push(Item {
                section: "Actions",
                label: "Split pane down".into(),
                msg: Msg::Pane(PaneMsg::Split(pane_grid::Axis::Horizontal)),
            });
            items.push(Item {
                section: "Actions",
                label: "Close pane (agent keeps running)".into(),
                msg: Msg::Pane(PaneMsg::Close(None)),
            });
            if let Some((project, session)) = self.focused_closeable_session() {
                items.push(Item {
                    section: "Actions",
                    label: "Close session (stop & hide to History)".into(),
                    msg: Msg::Session(SessionMsg::Close { project, session }),
                });
            }
        }
        if self.local().stale {
            items.push(Item {
                section: "Actions",
                label: "Restart daemon (new build · sessions resume)".into(),
                msg: Msg::Daemon(DaemonMsg::Restart),
            });
        }
        if let Some(rel) = &self.update.available {
            items.push(Item {
                section: "Actions",
                label: format!("Update protoagent to {}", rel.tag),
                msg: Msg::Window(WindowMsg::ApplyUpdate),
            });
        }
        items.push(Item {
            section: "Actions",
            label: "Check for updates".into(),
            msg: Msg::Window(WindowMsg::CheckUpdate(true)),
        });
    }

    fn palette_sessions(&self, items: &mut Vec<palette::Item>) {
        use palette::Item;
        for p in self.states.values() {
            for a in &p.assignments {
                items.push(Item {
                    section: "Sessions",
                    label: format!(
                        "{}{} · {}",
                        a.name,
                        if a.adhoc { " · ad-hoc" } else { "" },
                        p.info.name
                    ),
                    msg: Msg::Session(SessionMsg::OpenTerminal {
                        project: p.key(),
                        session: p.key().session(&a.id),
                    }),
                });
            }
        }
    }

    fn palette_earlier(&self, items: &mut Vec<palette::Item>, here: &ProjectKey) {
        use palette::Item;
        if let Some(p) = self.states.get(here) {
            for (agent, s) in p.history.iter().filter(|(_, s)| !s.busy) {
                items.push(Item {
                    section: "Earlier",
                    label: format!(
                        "{} · {agent} · {}",
                        views::short(&s.title, 60),
                        data::rel_secs(s.updated)
                    ),
                    msg: Msg::Session(SessionMsg::Adopt {
                        project: p.key(),
                        agent: agent.clone(),
                        conversation: s.id.clone(),
                        title: s.title.clone(),
                        fork: false,
                    }),
                });
            }
        }
    }
}

fn palette_view(items: &mut Vec<palette::Item>) {
    use palette::Item;
    items.push(Item {
        section: "View",
        label: "Settings & keyboard shortcuts".into(),
        msg: Msg::Modal(ModalMsg::OpenSettings),
    });
    items.push(Item {
        section: "View",
        label: "Files: show / hide file browser".into(),
        msg: Msg::Files(FilesMsg::Toggle),
    });
    items.push(Item {
        section: "View",
        label: "Inspector: show / hide".into(),
        msg: Msg::Layout(LayoutMsg::ToggleInspector),
    });
    items.push(Item {
        section: "View",
        label: "Rail: show / hide".into(),
        msg: Msg::Layout(LayoutMsg::ToggleRail),
    });
    items.push(Item {
        section: "View",
        label: "Density: compact / comfortable".into(),
        msg: Msg::Pref(PrefMsg::ToggleDensity),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_commands_only_on_the_terminal() {
        let has = |app: &App, l: &str| app.palette_items().iter().any(|i| i.label.starts_with(l));
        let mut app = App::default();
        assert!(!has(&app, "Close pane"));
        app.screen = Screen::Terminal;
        assert!(has(&app, "Close pane") && has(&app, "Split pane down"));
    }

    /// Items that appear while the palette is open (here the pane commands, ahead of View) do
    /// not move what an index points at: `Run(i)` runs the row that was on screen (#215).
    #[test]
    fn run_indexes_the_shown_list() {
        let mut app = App::default();
        let _ = app.update(Msg::Palette(PaletteMsg::Open));
        let i = app.palette.shown.len() - 1;
        let label = app.palette.shown[i].label.clone();
        app.screen = Screen::Terminal;
        let rebuilt = palette::filtered(&app.palette_items(), "")
            .get(i)
            .map(|it| it.label.clone());
        assert_ne!(
            rebuilt.as_ref(),
            Some(&label),
            "the items must have shifted"
        );
        assert_eq!(app.palette.shown[i].label, label);
        // what `Run(i)` runs
        let run = app.palette_take(i).expect("row i");
        assert_eq!(run.label, label);
        assert!(!app.palette.open, "and the palette closes");
    }

    #[test]
    fn palette_open_query_nav_close() {
        let mut app = App::default();
        let _ = app.update(Msg::Palette(PaletteMsg::Open));
        assert!(app.palette.open);
        let _ = app.update(Msg::Palette(PaletteMsg::Query("view".into())));
        let _ = app.update(Msg::Palette(PaletteMsg::Move(1)));
        assert_eq!(app.palette.sel, 1);
        let _ = app.update(Msg::Palette(PaletteMsg::Move(100)));
        let n = app.palette.shown.len();
        assert_eq!(app.palette.sel, n - 1, "stays within the list");
        let _ = app.update(Msg::Palette(PaletteMsg::Close));
        assert!(!app.palette.open);
    }

    /// Each `PaletteMsg` that does not run an item changes `App::palette` alone, not `ui.json`.
    #[test]
    fn palette_msgs_touch_only_the_palette() {
        use PaletteMsg::*;
        type Change = fn(&mut palette::Palette);
        let cases: [(Vec<PaletteMsg>, Change); 4] = [
            (vec![Open], |p| p.open = true),
            (vec![Open, Close], |_| {}),
            (vec![Open, Query("set".into())], |p| {
                p.open = true;
                p.query = "set".into();
            }),
            (vec![Open, Move(1)], |p| {
                p.open = true;
                p.sel = 1;
            }),
        ];
        for (msgs, change) in cases {
            let mut app = App::default();
            let before = app.ui_state();
            let mut want = app.palette.clone();
            change(&mut want);
            for m in &msgs {
                let _ = app.update(Msg::Palette(m.clone()));
            }
            let key = |p: &palette::Palette| (p.open, p.query.clone(), p.sel);
            assert_eq!(key(&app.palette), key(&want), "{msgs:?}");
            assert_eq!(app.ui_state(), before, "{msgs:?}");
        }
    }

    #[test]
    fn update_actions_appear_in_palette() {
        let has = |app: &App, label: &str| app.palette_items().iter().any(|i| i.label == label);
        let mut app = App::default();
        assert!(has(&app, "Check for updates"));
        assert!(!has(&app, "Update protoagent to v0.9.0"));

        app.update.available = Some(protoagent_core::update::ReleaseInfo {
            tag: "v0.9.0".into(),
            version: "0.9.0".into(),
            url: "https://github.com/protoagent/protoagent/releases/tag/v0.9.0".into(),
        });
        assert!(has(&app, "Update protoagent to v0.9.0"));
    }

    #[test]
    fn close_session_palette_command_tracks_focused_session() {
        let has = |app: &App, label: &str| app.palette_items().iter().any(|i| i.label == label);
        let label = "Close session (stop & hide to History)";
        let mut app = App::default();
        assert!(!has(&app, label));

        let p = ProjectKey::local("/p");
        let s = p.session("s1");
        app.ws.open(&p, &s, None);
        app.screen = Screen::Terminal;
        assert!(has(&app, label));

        // Non-session tool tab hides the command.
        let settings = SessionKey::settings();
        app.ws.open(&p, &settings, None);
        assert!(!has(&app, label));
    }
}
