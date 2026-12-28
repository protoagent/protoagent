//! Editor tabs: opening files into them, selecting, moving and closing tabs, the
//! unsaved-changes prompts, the sidebar and split dividers, and tabs restored from ui.json.

use super::*;

impl App {
    /// `EditorMsg` variants of this module, routed here by `handle_editor`.
    pub(in crate::app::files) fn handle_editor_tabs(&mut self, msg: EditorMsg) -> Task<Msg> {
        match msg {
            EditorMsg::Open { path, edit } => self.open_file_in_editor(path, edit),
            EditorMsg::OpenOn { node, path, line } => {
                self.open_file_on_at(node, path, line.is_some(), line.map(|l| (l, 0)))
            }
            EditorMsg::OpenPreview(path) => self.open_file_preview(path),
            EditorMsg::OpenAtLine { path, line, col } => self.open_file_at_line(path, line, col),
            EditorMsg::OpenExternal { node, path } => self.open_file_externally(node, path),
            EditorMsg::SelectTab(idx) => {
                if idx < self.files.editor.tabs.len() {
                    let focus = self.focus_files_workspace_tab();
                    self.files.editor.blur_active();
                    self.files.editor.active = Some(idx);
                    self.files.editor.tab_menu = None;
                    self.files.editor.confirm_close = None;
                    if let Some(doc) = self.files.editor.tabs[idx].text_doc_mut() {
                        if !doc.is_markdown || doc.md_mode != MdMode::Preview {
                            doc.focus_editor();
                        }
                    }
                    return Task::batch([focus, self.check_active_tab_external()]);
                }
                Task::none()
            }
            EditorMsg::PinTab(idx) => {
                self.files.editor.pin_tab(idx);
                self.files.editor.tab_menu = None;
                Task::none()
            }
            EditorMsg::TabMenu(menu) => {
                self.files.editor.tab_menu = menu;
                Task::none()
            }
            EditorMsg::MoveTab(idx, delta) => {
                self.files.editor.move_tab(idx, delta);
                Task::none()
            }
            EditorMsg::CloseOtherTabs(keep) => {
                self.files.editor.close_other_tabs(keep);
                Task::none()
            }
            EditorMsg::CloseSavedTabs => {
                self.files.editor.close_saved_tabs();
                Task::none()
            }
            EditorMsg::CycleTab(delta) => {
                self.files.editor.cycle_tab(delta);
                if let Some(doc) = self
                    .files
                    .editor
                    .active_tab_mut()
                    .and_then(OpenFileTab::text_doc_mut)
                {
                    if !doc.is_markdown || doc.md_mode != MdMode::Preview {
                        doc.focus_editor();
                    }
                }
                self.check_active_tab_external()
            }
            EditorMsg::CloseTab(idx) => {
                let Some(tab) = self.files.editor.tabs.get(idx) else {
                    return Task::none();
                };
                if tab.is_dirty() {
                    self.files.editor.active = Some(idx);
                    self.files.editor.confirm_close = Some(idx);
                } else {
                    self.files.editor.remove_tab(idx);
                }
                Task::none()
            }
            EditorMsg::ConfirmDiscard(idx) => {
                self.files.editor.remove_tab(idx);
                Task::none()
            }
            EditorMsg::ConfirmSaveAndClose(idx) => {
                if idx < self.files.editor.tabs.len() {
                    self.files.editor.active = Some(idx);
                    self.files.editor.confirm_close = None;
                    return self.save_active_tab(false, true);
                }
                Task::none()
            }
            EditorMsg::CancelClose => {
                self.files.editor.confirm_close = None;
                Task::none()
            }
            EditorMsg::ConfirmCloseWorkspace => {
                self.files.editor.close_all_tabs();
                self.files.menu = None;
                self.files.drag = FileDrag::Idle;
                self.ws.close_session(&SessionKey::files());
                self.after_close()
            }
            EditorMsg::CancelCloseWorkspace => {
                self.files.editor.confirm_close_all = false;
                Task::none()
            }
            EditorMsg::ToggleSidebar => {
                self.files.editor.sidebar_open = !self.files.editor.sidebar_open;
                Task::none()
            }
            EditorMsg::GoBack => {
                if let Some(ret) = self.files.editor.return_to.take() {
                    match ret.dest {
                        ReturnDest::Screen(s) => self.screen = s,
                        ReturnDest::WorkspaceTab(k) => {
                            if let Some((at, idx)) = self.ws.locate(&k) {
                                self.ws.activate(at, idx);
                                self.screen = Screen::Terminal;
                            }
                        }
                    }
                }
                Task::none()
            }
            EditorMsg::DividerDrag(which) => {
                self.files.editor.dragging_divider = which;
                self.files.editor.drag_last_x = None;
                Task::none()
            }
            EditorMsg::DividerMove(pt) => {
                let Some(div) = self.files.editor.dragging_divider else {
                    return Task::none();
                };
                let prev = self.files.editor.drag_last_x.replace(pt.x);
                let Some(prev_x) = prev else {
                    return Task::none();
                };
                let dx = pt.x - prev_x;
                match div {
                    EditorDivider::Sidebar => {
                        self.files.editor.sidebar_w =
                            (self.files.editor.sidebar_w + dx).clamp(MIN_SIDEBAR_W, MAX_SIDEBAR_W);
                    }
                    EditorDivider::MdSplit => {
                        let avail = self.editor_pane_width().max(320.0);
                        self.files.editor.md_split_ratio =
                            (self.files.editor.md_split_ratio + dx / avail).clamp(0.25, 0.75);
                    }
                }
                Task::none()
            }
            _ => unreachable!("handle_editor routes only this module's variants"),
        }
    }

    /// Estimates the current width of the editor pane (for proportional split dragging).
    pub(in crate::app::files) fn editor_pane_width(&self) -> f32 {
        let l = &self.layout;
        let side = |open: bool, w: f32| if open { w } else { 0.0 };
        let centre = l.window_w - side(l.rail_open, l.rail_w) - side(l.inspector_open, l.insp_w);
        let groups = self.ws.panes_in(crate::workspace::Win::Main).len().max(1);
        let pane_w = centre / groups as f32;
        if self.files.editor.sidebar_open {
            pane_w - self.files.editor.sidebar_w
        } else {
            pane_w
        }
    }

    /// Brings the Files workspace tab forward. When `Files` already lives in an auxiliary OS
    /// window, activates it there and raises that window without hijacking `self.screen` on the
    /// main window.
    pub(in crate::app::files) fn focus_files_workspace_tab(&mut self) -> Task<Msg> {
        let files = SessionKey::files();
        if let Some((at, idx)) = self.ws.locate(&files) {
            if let crate::workspace::Win::Os(win_id) = at.win {
                self.ws.activate(at, idx);
                return iced::window::gain_focus(win_id);
            }
        }
        if self.screen != crate::Screen::Terminal || self.ws.focused_key() != Some(&files) {
            self.ws.open(&ProjectKey::local(""), &files, None);
            self.screen = crate::Screen::Terminal;
        }
        Task::none()
    }

    /// Restores previously open file tabs from `ui.json` without hijacking the active screen.
    pub(crate) fn restore_file_tabs(
        &mut self,
        saved: &[crate::persist::SavedFileTab],
        active: usize,
    ) -> Task<Msg> {
        let mut tasks = Vec::new();
        for item in saved.iter().take(MAX_OPEN_TABS) {
            let node = if item.node.is_empty() {
                NodeId::local()
            } else {
                NodeId::new(&item.node)
            };
            if node.is_local() && !std::path::Path::new(&item.path).is_file() {
                continue;
            }
            let key = FileTabKey {
                node,
                path: item.path.clone(),
            };
            if self.files.editor.find_tab(&key).is_some() {
                continue;
            }
            let gen = self.files.editor.alloc_gen();
            let name = std::path::Path::new(&item.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| item.path.clone());
            let restored_md_mode = match item.md_mode.as_str() {
                "preview" => Some(MdMode::Preview),
                "split" => Some(MdMode::Split),
                "source" => Some(MdMode::Source),
                _ => None,
            };
            let edit = matches!(restored_md_mode, Some(MdMode::Split | MdMode::Source));
            let pending_jump = if item.line > 0 || item.col > 0 {
                Some((item.line, item.col))
            } else {
                None
            };
            self.files.editor.tabs.push(OpenFileTab {
                key: key.clone(),
                name,
                gen,
                body: TabBody::Loading,
                preview: item.preview,
                restored_md_mode,
                restored_wrap: item.wrap,
                pending_jump,
            });
            tasks.push(self.fetch_file_for_tab(key, gen, edit));
        }
        if !self.files.editor.tabs.is_empty() {
            self.files.editor.active = Some(active.min(self.files.editor.tabs.len() - 1));
        }
        Task::batch(tasks)
    }

    pub(crate) fn open_file_in_editor(&mut self, path: String, edit: bool) -> Task<Msg> {
        let node = self.files.node.clone();
        self.open_file_on(node, path, edit)
    }

    fn current_return_target(&self) -> Option<ReturnTarget> {
        match &self.screen {
            Screen::Project(_) => {
                let label = match self.project_tab {
                    ProjectTab::Roles => "Roles",
                    ProjectTab::Pipelines => "Pipelines",
                    ProjectTab::Config => "Config",
                    ProjectTab::History => "History",
                    ProjectTab::Sessions => "Sessions",
                };
                Some(ReturnTarget {
                    label: label.to_string(),
                    dest: ReturnDest::Screen(self.screen.clone()),
                })
            }
            Screen::Run(_, _) => Some(ReturnTarget {
                label: "Run".to_string(),
                dest: ReturnDest::Screen(self.screen.clone()),
            }),
            Screen::Prs(_, _) => Some(ReturnTarget {
                label: "PRs".to_string(),
                dest: ReturnDest::Screen(self.screen.clone()),
            }),
            Screen::Home => Some(ReturnTarget {
                label: "Today".to_string(),
                dest: ReturnDest::Screen(Screen::Home),
            }),
            Screen::Node(_) => Some(ReturnTarget {
                label: "Node".to_string(),
                dest: ReturnDest::Screen(self.screen.clone()),
            }),
            Screen::Terminal => {
                let k = self.ws.focused_key()?;
                if k.is_files() {
                    return None;
                }
                let label = if k.is_config() {
                    "Config"
                } else if k.is_settings() {
                    "Settings"
                } else if k.is_project() {
                    match self.project_tab {
                        ProjectTab::Roles => "Roles",
                        ProjectTab::Pipelines => "Pipelines",
                        ProjectTab::Config => "Config",
                        ProjectTab::History => "History",
                        ProjectTab::Sessions => "Sessions",
                    }
                } else if k.is_run() {
                    "Run"
                } else if k.is_pr() {
                    "PR"
                } else {
                    "Session"
                };
                Some(ReturnTarget {
                    label: label.to_string(),
                    dest: ReturnDest::WorkspaceTab(k.clone()),
                })
            }
        }
    }

    /// Returns `return_to` only if its destination still exists in the workspace.
    pub(crate) fn valid_return_target(&self) -> Option<&ReturnTarget> {
        let ret = self.files.editor.return_to.as_ref()?;
        match &ret.dest {
            ReturnDest::WorkspaceTab(k) => self.ws.locate(k).is_some().then_some(ret),
            ReturnDest::Screen(_) => Some(ret),
        }
    }

    /// `open_file_in_editor` for a file on `node`.
    pub(crate) fn open_file_on(&mut self, node: NodeId, path: String, edit: bool) -> Task<Msg> {
        self.open_file_on_at(node, path, edit, None)
    }

    /// Opens `path` on `node` inside the `Files` workspace tab (beside the selected tab) and
    /// optionally jumps to 0-based `(line, col)`.
    pub(crate) fn open_file_on_at(
        &mut self,
        node: NodeId,
        path: String,
        edit: bool,
        jump: Option<(usize, usize)>,
    ) -> Task<Msg> {
        let files_in_os_win = self
            .ws
            .locate(&SessionKey::files())
            .is_some_and(|(at, _)| matches!(at.win, crate::workspace::Win::Os(_)));
        let was_in_files =
            self.terminal_focused() && self.ws.focused_key().is_some_and(SessionKey::is_files);
        if files_in_os_win {
            self.files.editor.return_to = None;
        }
        if !was_in_files {
            if !files_in_os_win {
                self.files.editor.return_to = self.current_return_target();
            }
            self.files.editor.sidebar_open = false;
            self.files.search.open = false;
        }
        let focus = self.focus_files_workspace_tab();
        let load = self.open_file_tab(node, path, edit, jump);
        Task::batch([focus, load])
    }

    /// Opens or activates a file tab in `self.files.editor` without touching workspace window/screen.
    pub(crate) fn open_file_tab(
        &mut self,
        node: NodeId,
        path: String,
        edit: bool,
        jump: Option<(usize, usize)>,
    ) -> Task<Msg> {
        let key = FileTabKey {
            node,
            path: path.clone(),
        };
        if let Some(existing) = self.files.editor.find_tab(&key) {
            self.files.editor.blur_active();
            self.files.editor.tabs[existing].preview = false;
            self.files.editor.active = Some(existing);
            let mut jump_task = Task::none();
            if let Some((line, col)) = jump {
                if let TabBody::Text(doc) = &mut self.files.editor.tabs[existing].body {
                    if doc.is_markdown && doc.md_mode == MdMode::Preview {
                        doc.md_mode = MdMode::Split;
                    }
                    doc.focus_editor();
                    jump_task = doc
                        .editor
                        .update(&CodeMsg::GotoPosition(line, col))
                        .map(|m| Msg::Files(FilesMsg::Editor(EditorMsg::Event(m))));
                } else {
                    self.files.editor.tabs[existing].pending_jump = Some((line, col));
                }
            } else if let TabBody::Text(doc) = &mut self.files.editor.tabs[existing].body {
                if edit && doc.is_markdown && doc.md_mode == MdMode::Preview {
                    doc.md_mode = MdMode::Split;
                }
                if !doc.is_markdown || doc.md_mode != MdMode::Preview {
                    doc.focus_editor();
                }
            }
            return Task::batch([self.check_active_tab_external(), jump_task]);
        }
        self.files.editor.blur_active();
        self.files.editor.evict_if_full();
        let gen = self.files.editor.alloc_gen();
        let name = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        self.files.editor.insert_tab_after_active(OpenFileTab {
            key: key.clone(),
            name,
            gen,
            body: TabBody::Loading,
            preview: false,
            restored_md_mode: None,
            restored_wrap: None,
            pending_jump: jump,
        });
        self.fetch_file_for_tab(key, gen, edit)
    }

    /// Opens `path` into the single reusable preview tab (italic title); if already open,
    /// activates that tab without duplicating it.
    pub(crate) fn open_file_preview(&mut self, path: String) -> Task<Msg> {
        let focus = self.focus_files_workspace_tab();
        let key = FileTabKey {
            node: self.files.node.clone(),
            path: path.clone(),
        };
        if let Some(existing) = self.files.editor.find_tab(&key) {
            self.files.editor.blur_active();
            self.files.editor.active = Some(existing);
            return Task::batch([focus, self.check_active_tab_external()]);
        }
        self.files.editor.blur_active();
        let gen = self.files.editor.alloc_gen();
        let name = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        if let Some(prev_idx) = self
            .files
            .editor
            .tabs
            .iter()
            .position(|t| t.preview && !t.is_dirty())
        {
            self.files.editor.tabs[prev_idx] = OpenFileTab {
                key: key.clone(),
                name,
                gen,
                body: TabBody::Loading,
                preview: true,
                restored_md_mode: None,
                restored_wrap: None,
                pending_jump: None,
            };
            self.files.editor.active = Some(prev_idx);
        } else {
            self.files.editor.evict_if_full();
            self.files.editor.insert_tab_after_active(OpenFileTab {
                key: key.clone(),
                name,
                gen,
                body: TabBody::Loading,
                preview: true,
                restored_md_mode: None,
                restored_wrap: None,
                pending_jump: None,
            });
        }
        Task::batch([focus, self.fetch_file_for_tab(key, gen, false)])
    }

    /// Opens `path` (or activates its existing tab) and jumps the cursor to 0-based `(line, col)`.
    pub(crate) fn open_file_at_line(&mut self, path: String, line: usize, col: usize) -> Task<Msg> {
        let node = self.files.node.clone();
        let focus = self.focus_files_workspace_tab();
        let load = self.open_file_tab(node, path, true, Some((line, col)));
        Task::batch([focus, load])
    }

    pub(crate) fn open_file_externally(&mut self, node: NodeId, path: String) -> Task<Msg> {
        self.files.menu = None;
        if node.is_local() {
            if let Err(e) = protoagent_sys::open_path(&path) {
                self.push_event(&format!("open failed: {e}"), None);
            }
            Task::none()
        } else {
            self.handle(Msg::Window(WindowMsg::OpenRemote(node, path)))
        }
    }
}
