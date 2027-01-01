//! A key press to its action: the context it lands in, the table lookup, and the keys of
//! screens that read them directly (Files, the fleet dialogs, option lists).

use super::*;

impl App {
    /// Focused workspace session eligible for `SessionMsg::Close` (excludes tool/run tabs).
    pub(in crate::app) fn focused_closeable_session(&self) -> Option<(ProjectKey, SessionKey)> {
        let key = self.ws.focused_key()?;
        if key.is_tool_tab() {
            return None;
        }
        let project = self
            .find(key)
            .map(|(p, _)| p.key())
            .or_else(|| self.ws.terms.get(key).map(|t| t.project.clone()))?;
        Some((project, key.clone()))
    }

    /// The message for a table action; None — nothing to do (no such session number).
    pub(in crate::app) fn action_msg(&self, h: Hit) -> Option<Msg> {
        match h.action {
            Action::SessionPrev | Action::SessionPrevGlobal => {
                Some(Msg::Session(SessionMsg::Step(-1)))
            }
            Action::SessionNext | Action::SessionNextGlobal => {
                Some(Msg::Session(SessionMsg::Step(1)))
            }
            Action::SessionByNumber => {
                let (project, session) = self.flat_sessions().into_iter().nth(h.n as usize - 1)?;
                Some(Msg::Session(SessionMsg::OpenTerminal { project, session }))
            }
            // Enter: the selected session's terminal; nothing selected — nothing to open
            Action::OpenTerminal => {
                let (project, session) = self.selected.clone()?;
                Some(Msg::Session(SessionMsg::OpenTerminal { project, session }))
            }
            Action::NextNeedsMe => Some(Msg::Queue(QueueMsg::Step(1))),
            Action::PrevNeedsMe => Some(Msg::Queue(QueueMsg::Step(-1))),
            Action::Queue => Some(Msg::Queue(QueueMsg::Toggle)),
            Action::SessionPrs => {
                let (p, a) = self.inspected()?;
                Some(Msg::Pr(PrMsg::Open {
                    project: p.key(),
                    session: p.key().session(&a.id),
                }))
            }
            Action::OpenPeek => {
                let (_, s) = self.selected.clone()?;
                Some(Msg::Queue(QueueMsg::Peek(s)))
            }
            Action::Close => {
                (self.queue.overlay != Overlay::Closed).then_some(Msg::Queue(QueueMsg::Close))
            }
            Action::PickAnswer => {
                let (key, _) = self.peek_options().into_iter().nth(h.n as usize - 1)?;
                Some(Msg::Queue(QueueMsg::Send(key)))
            }
            Action::SendReply => Some(Msg::Queue(QueueMsg::Submit)),
            Action::NewTerminal => Some(self.new_terminal_msg()),
            Action::NewSession => Some(Msg::Fleet(FleetMsg::NewOpen)),
            Action::Projects => Some(Msg::Fleet(FleetMsg::ProjectsOpen)),
            Action::ToggleInspector => Some(Msg::Layout(LayoutMsg::ToggleInspector)),
            Action::Search => Some(Msg::Palette(PaletteMsg::Open)),
            Action::StartRun => self.start_shown_pipeline(),
            Action::KeySheet => Some(Msg::Modal(ModalMsg::ToggleKeys)),
            Action::Merge | Action::Review | Action::SendCiLog | Action::OpenPr => {
                self.pr_key(h.action)
            }
            Action::OpenSettings => Some(Msg::Modal(ModalMsg::OpenSettings)),
            Action::ToggleRail => Some(Msg::Layout(LayoutMsg::ToggleRail)),
            Action::ToggleFiles => Some(Msg::Files(FilesMsg::Toggle)),
            Action::ZoomIn => Some(Msg::Window(WindowMsg::ZoomFocused(1))),
            Action::ZoomOut => Some(Msg::Window(WindowMsg::ZoomFocused(-1))),
            Action::ZoomReset => Some(Msg::Window(WindowMsg::ZoomResetFocused)),
            Action::WindowZoomIn => Some(Msg::Window(WindowMsg::ZoomWindow(self.os.focused, 1))),
            Action::WindowZoomOut => Some(Msg::Window(WindowMsg::ZoomWindow(self.os.focused, -1))),
            Action::WindowZoomReset => {
                Some(Msg::Window(WindowMsg::ZoomResetWindow(self.os.focused)))
            }
            Action::SplitRight => Some(Msg::Pane(PaneMsg::Split(Axis::Vertical))),
            Action::SplitDown => Some(Msg::Pane(PaneMsg::Split(Axis::Horizontal))),
            Action::ClosePane => Some(Msg::Pane(PaneMsg::Close(None))),
            Action::CloseSession => self
                .focused_closeable_session()
                .map(|(project, session)| Msg::Session(SessionMsg::Close { project, session })),
            Action::TabNext => Some(Msg::Pane(PaneMsg::CycleTab(1))),
            Action::TabPrev => Some(Msg::Pane(PaneMsg::CycleTab(-1))),
            Action::FocusLeft => Some(Msg::Pane(PaneMsg::FocusAdjacent(Direction::Left))),
            Action::FocusRight => Some(Msg::Pane(PaneMsg::FocusAdjacent(Direction::Right))),
            Action::FocusUp => Some(Msg::Pane(PaneMsg::FocusAdjacent(Direction::Up))),
            Action::FocusDown => Some(Msg::Pane(PaneMsg::FocusAdjacent(Direction::Down))),
            Action::Copy => Some(Msg::Term(TermMsg::Copy)),
            Action::Paste => Some(Msg::Term(TermMsg::Paste)),
        }
    }

    /// The table action for a press; a non-Latin press also tries its US-layout key.
    pub(in crate::app) fn key_hit(
        &self,
        key: &Key,
        typed: &Key,
        m: keyboard::Modifiers,
        latin: Option<&Key>,
    ) -> Option<Hit> {
        let ctx = self.key_ctx();
        self.keys
            .map
            .hit(key, typed, m, ctx)
            .or_else(|| self.keys.map.hit(latin?, latin?, m, ctx))
    }

    /// An overlay takes the keys from a terminal under it.
    pub(crate) fn key_ctx(&self) -> Ctx {
        match &self.queue.overlay {
            Overlay::Peek(_) | Overlay::Run(..) => Ctx::Peek,
            Overlay::Queue => Ctx::Queue,
            Overlay::Closed => {
                if self.os.focused != crate::workspace::Win::Main
                    && self.ws.area(self.os.focused).is_some()
                {
                    Ctx::Terminal
                } else {
                    match self.screen {
                        Screen::Terminal => Ctx::Terminal,
                        Screen::Prs(..) => Ctx::Pr,
                        _ => Ctx::Screen,
                    }
                }
            }
        }
    }

    /// `latin` is the US-layout key of a non-Latin press (`keys_table::latin_key`): the app's
    /// chords and Ctrl to the agent work in a Russian layout too.
    pub(crate) fn handle_key(
        &mut self,
        key: Key,
        typed: Key,
        m: keyboard::Modifiers,
        latin: Option<Key>,
    ) -> Task<Msg> {
        debug(|| {
            format!(
                "key {key:?} {m:?} screen={:?} focused={:?}",
                self.screen,
                self.ws.focused_key()
            )
        });
        let ctrl = m.control();

        // leaving the Settings Shortcuts tab mid-capture ends the capture
        if !self.settings_shortcuts_active() {
            self.keys.rebinding = None;
        }
        // Settings is capturing a chord: the press is the chord, no app key fires
        if let Some(r) = self.keys.rebinding {
            return self.capture(r, &key, &typed, m, latin.as_ref());
        }
        if !self.files.drag.is_idle() && key == Key::Named(Named::Escape) {
            return Task::done(Msg::Files(FilesMsg::CancelDrag));
        }
        if self.dragged().is_some() && key == Key::Named(Named::Escape) {
            return Task::done(Msg::Pane(PaneMsg::CancelDrag));
        }
        if self.modal.is_none()
            && !self.palette.open
            && self.fl.dialog.is_none()
            && self.rail.quick_launch.is_some()
            && key == Key::Named(Named::Escape)
        {
            self.rail.quick_launch = None;
            return Task::none();
        }
        // Global project text search (Ctrl+Shift+F / Cmd+Shift+F) when no modal/palette is open
        if self.modal.is_none()
            && !self.palette.open
            && self.fl.dialog.is_none()
            && is_project_search_chord(&key, latin.as_ref(), m)
        {
            return Task::done(Msg::Files(FilesMsg::OpenProjectSearch));
        }
        // the file browser's tab, focused, owns navigation keys (unless its code editor owns them)
        let files_on = self.ws.focused_key().is_some_and(|k| k.is_files());
        if self.terminal_focused() && files_on && self.modal.is_none() {
            let cmd = m.command() || m.control();
            let is_ch = |ch: &str| {
                [Some(&key), latin.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|k| matches!(k, Key::Character(c) if c.eq_ignore_ascii_case(ch)))
            };
            if self.files.editor.has_tabs()
                && ((cmd && !m.alt() && !m.shift() && is_ch("b"))
                    || (cmd && m.shift() && !m.alt() && is_ch("e")))
            {
                return Task::done(Msg::Files(FilesMsg::Editor(
                    crate::app::EditorMsg::ToggleSidebar,
                )));
            }
            if self.files.editor.has_tabs() && cmd && m.shift() && !m.alt() && is_ch("m") {
                return Task::done(Msg::Files(FilesMsg::Editor(
                    crate::app::EditorMsg::CycleMdMode,
                )));
            }
            if self.files.editor.has_editor_focus() {
                if m.is_empty() && key == Key::Named(Named::F12) {
                    return Task::done(Msg::Files(FilesMsg::Editor(
                        crate::app::EditorMsg::LspGotoDefinition,
                    )));
                }
                if cmd && !m.alt() && !m.shift() && key == Key::Named(Named::Space) {
                    return Task::done(Msg::Files(FilesMsg::Editor(
                        crate::app::EditorMsg::LspRequestCompletion,
                    )));
                }
                if m.shift() && m.alt() && !cmd && is_ch("f") {
                    return Task::done(Msg::Files(FilesMsg::Editor(crate::app::EditorMsg::Format)));
                }
                if cmd && m.shift() && !m.alt() && is_ch("v") {
                    return Task::done(Msg::Files(FilesMsg::Editor(
                        crate::app::EditorMsg::PasteMdImage,
                    )));
                }
                if cmd && !m.alt() && !m.shift() {
                    match &key {
                        _ if is_ch("w") => {
                            if let Some(idx) = self.files.editor.active {
                                return Task::done(Msg::Files(FilesMsg::Editor(
                                    crate::app::EditorMsg::CloseTab(idx),
                                )));
                            }
                        }
                        Key::Named(Named::PageDown) => {
                            return Task::done(Msg::Files(FilesMsg::Editor(
                                crate::app::EditorMsg::CycleTab(1),
                            )));
                        }
                        Key::Named(Named::PageUp) => {
                            return Task::done(Msg::Files(FilesMsg::Editor(
                                crate::app::EditorMsg::CycleTab(-1),
                            )));
                        }
                        _ => {}
                    }
                }
                // iced-code-editor matches ASCII letters on `key`/`modified_key`; on non-Latin
                // layouts (e.g. Russian), translate Ctrl/Cmd + physical Latin key to editor msgs.
                if let Some(msg) = non_latin_editor_shortcut(&key, latin.as_ref(), m) {
                    return Task::done(msg);
                }
            } else if let Some(m) = files_full_key(self, &key, latin.as_ref(), m) {
                return Task::done(m);
            }
        }
        if self.palette.open {
            return match key {
                Key::Named(Named::Escape) => Task::done(Msg::Palette(PaletteMsg::Close)),
                Key::Named(Named::ArrowDown) => Task::done(Msg::Palette(PaletteMsg::Move(1))),
                Key::Named(Named::ArrowUp) => Task::done(Msg::Palette(PaletteMsg::Move(-1))),
                _ if [Some(&key), latin.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|k| self.keys.map.is(Action::Search, k, k, m)) =>
                {
                    Task::done(Msg::Palette(PaletteMsg::Close))
                }
                _ => Task::none(),
            };
        }
        if let Some(crate::app::Dialog::NewSession { setup, .. }) = &self.fl.dialog {
            if setup.is_none() && m.alt() && !m.control() && !m.logo() {
                let alt_msg = match latin.as_ref().unwrap_or(&key) {
                    Key::Character(s) => match s.as_str() {
                        "1" => Some(FleetMsg::NewPickIndex(0)),
                        "2" => Some(FleetMsg::NewPickIndex(1)),
                        "3" => Some(FleetMsg::NewPickIndex(2)),
                        "4" => Some(FleetMsg::NewPickIndex(3)),
                        "5" => Some(FleetMsg::NewPickIndex(4)),
                        "6" => Some(FleetMsg::NewPickIndex(5)),
                        "m" | "M" => Some(FleetMsg::NewCycleModel),
                        "w" | "W" => Some(FleetMsg::NewToggleWorktree),
                        _ => None,
                    },
                    Key::Named(Named::ArrowLeft) => Some(FleetMsg::NewCycleNode(-1)),
                    Key::Named(Named::ArrowRight) => Some(FleetMsg::NewCycleNode(1)),
                    _ => None,
                };
                if let Some(msg) = alt_msg {
                    return Task::done(Msg::Fleet(msg));
                }
            }
            return match new_session_key(&key, setup.is_some()) {
                Some(m) => Task::done(Msg::Fleet(m)),
                None => Task::none(),
            };
        }
        if let Some(crate::app::Dialog::Projects { create, .. }) = &self.fl.dialog {
            return match projects_key(&key, create.is_some()) {
                Some(m) => Task::done(Msg::Fleet(m)),
                None => Task::none(),
            };
        }
        if self.fl.dialog.is_some() {
            let m = match key {
                Key::Named(Named::Escape) => FleetMsg::DialogClose,
                Key::Named(Named::ArrowDown) => FleetMsg::Move(1),
                Key::Named(Named::ArrowUp) => FleetMsg::Move(-1),
                Key::Named(Named::Enter) => FleetMsg::Enter,
                _ => return Task::none(),
            };
            return Task::done(Msg::Fleet(m));
        }
        if self.modal.is_some() {
            let sheet_key = matches!(self.modal, Some(modal::Kind::Keys))
                && typed == Key::Character("?".into());
            if key == Key::Named(Named::Escape) || sheet_key {
                self.modal = None;
            }
            return Task::none();
        }
        let ctx = self.key_ctx();
        if self.settings_focused()
            && self.modal.is_none()
            && !self.palette.open
            && self.fl.dialog.is_none()
            && self.queue.overlay == Overlay::Closed
            && key == Key::Named(Named::Escape)
        {
            return Task::done(Msg::Modal(ModalMsg::CloseSettings));
        }
        if let (Ctx::Pr, Screen::Prs(path, _)) = (ctx, &self.screen) {
            match key {
                Key::Named(Named::ArrowDown) if m.is_empty() => {
                    return Task::done(Msg::Pr(PrMsg::Move(1)))
                }
                Key::Named(Named::ArrowUp) if m.is_empty() => {
                    return Task::done(Msg::Pr(PrMsg::Move(-1)))
                }
                Key::Named(Named::Escape) => {
                    return Task::done(Msg::Nav(NavMsg::OpenProject(path.clone())));
                }
                _ => {}
            }
        }
        // the run screen (or a run tab): Enter is its panel's primary action, Esc goes back to the project
        let run_project = match (ctx, &self.screen) {
            (Ctx::Screen, Screen::Run(path, _)) => Some(path.clone()),
            (Ctx::Terminal, Screen::Terminal) => self
                .ws
                .focused_key()
                .and_then(SessionKey::run_key)
                .map(|(p, _)| p),
            _ => None,
        };
        if let Some(path) = run_project {
            match key {
                Key::Named(Named::Escape) => {
                    return Task::done(Msg::Nav(NavMsg::OpenProject(path)));
                }
                Key::Named(Named::Enter) if m.is_empty() => {
                    return self.run_primary().map_or(Task::none(), Task::done);
                }
                _ => {}
            }
        }
        if let Some(h) = self.key_hit(&key, &typed, m, latin.as_ref()) {
            return self.action_msg(h).map_or(Task::none(), Task::done);
        }
        if ctx == Ctx::Terminal {
            if let Some(pr_key) = self.ws.focused_key().and_then(|k| k.pr_key()) {
                if let Some(msg) = pr_viewer_key(self, pr_key, &key, latin.as_ref(), m) {
                    return Task::done(msg);
                }
                return Task::none();
            }
        }
        // a feed pane takes text in its input line; raw keys would corrupt the agent's stdin
        let feed = self.ws.focused_key().is_some_and(|k| self.shows_feed(k));
        if ctx == Ctx::Terminal && feed {
            if m == keyboard::Modifiers::CTRL
                && matches!(
                    latin.as_ref().unwrap_or(&key),
                    Key::Character(c) if c.eq_ignore_ascii_case("v")
                )
            {
                return Task::done(Msg::Term(TermMsg::Paste));
            }
            if let Some(k) = self.ws.focused_key().cloned() {
                if key == Key::Named(Named::Tab) && m == keyboard::Modifiers::SHIFT {
                    let supports_ctrl = self
                        .find(&k)
                        .is_some_and(|(p, a)| p.resolved_kind(a).caps().control_requests);
                    if supports_ctrl {
                        return Task::done(Msg::Term(TermMsg::FeedCycleMode(k)));
                    }
                }
                if key == Key::Named(Named::Escape) && m.is_empty() {
                    let popup_open = self
                        .ws
                        .terms
                        .get(&k)
                        .is_some_and(|t| crate::views::feed::composer::candidate_count(t) > 0);
                    if popup_open {
                        return Task::done(Msg::Term(TermMsg::FeedCompleteDismiss(k)));
                    }
                    let busy_ctrl = self.find(&k).is_some_and(|(p, a)| {
                        matches!(
                            p.dot_status(a),
                            crate::data::SessionState::Running | crate::data::SessionState::Waiting
                        ) && p.resolved_kind(a).caps().control_requests
                    });
                    if busy_ctrl {
                        return Task::done(Msg::Term(TermMsg::FeedStop(k)));
                    }
                }
            }
        }
        // non-terminal tool tabs (Settings, Config, Files, PR viewer) never forward keys to PTY
        if ctx == Ctx::Terminal && self.ws.focused_key().is_some_and(SessionKey::is_tool_tab) {
            return Task::none();
        }
        if ctx == Ctx::Terminal && !feed {
            // the app's modifiers (Ctrl Shift on Linux, Cmd): unbound chords are not typed either
            if self.keys.map.reserved(m) {
                return Task::none();
            }
            let mode = self
                .ws
                .focused()
                .map(|t| t.shared.lock().unwrap().key_mode())
                .unwrap_or_default();
            // Ctrl+C in a Russian layout is ^C, as in xterm and VTE; plain keys keep their text
            let key = match latin {
                Some(l) if ctrl => l,
                _ => key,
            };
            let (typed, m) = if cfg!(target_os = "macos") {
                option_key(&key, typed, m, self.prefs.option_as_meta)
            } else {
                (typed, m)
            };
            // the agent on a remote node reads that node's clipboard (and `wl-paste` there can
            // hang), so Ctrl+V brings this machine's image itself
            let remote = self
                .ws
                .focused()
                .is_some_and(|t| !t.session.node.is_local());
            if remote && m == keyboard::Modifiers::CTRL && key == Key::Character("v".into()) {
                return Task::done(Msg::Term(TermMsg::CtrlV));
            }
            if let Some(bytes) = key_to_input(&key, &typed, m, mode) {
                return Task::done(Msg::Term(TermMsg::Key(bytes)));
            }
        }
        Task::none()
    }
}

/// The Option key on a Mac, for the terminal. As Meta (`on`): Option B is Meta B, the key
/// itself with Shift applied (`key_to_input` adds the ESC for Alt), not the `∫` it types.
/// Off: Option only composes a character (`€`, `–`), which goes as typed, without the ESC.
pub(in crate::app) fn option_key(
    key: &Key,
    typed: Key,
    m: keyboard::Modifiers,
    on: bool,
) -> (Key, keyboard::Modifiers) {
    match key {
        Key::Character(c) if m.alt() && on => {
            let c = if m.shift() {
                c.to_uppercase()
            } else {
                c.to_string()
            };
            (Key::Character(c.into()), m)
        }
        Key::Character(_) if m.alt() => (typed, m.difference(keyboard::Modifiers::ALT)),
        _ => (typed, m),
    }
}

/// Translates `Ctrl/Cmd` + non-Latin key presses (e.g. Russian keyboard layout) into
/// `iced_code_editor::Message` when `CodeEditor` is focused. English/ASCII presses return `None`
/// so `CodeEditor`'s own canvas shortcut handler runs without double-firing.
pub(crate) fn non_latin_editor_shortcut(
    key: &Key,
    latin: Option<&Key>,
    m: keyboard::Modifiers,
) -> Option<Msg> {
    let cmd = m.command() || m.control();
    if !cmd || m.alt() {
        return None;
    }
    // Only translate when the logical key is non-ASCII (e.g. Cyrillic 'с', 'м', 'я', 'ы').
    let is_non_ascii = matches!(key, Key::Character(c) if !c.is_ascii());
    if !is_non_ascii {
        return None;
    }
    let Key::Character(lat) = latin? else {
        return None;
    };
    let ch = lat.as_str().to_ascii_lowercase();
    use crate::app::EditorMsg as E;
    use iced_code_editor::Message as C;
    let em = if m.shift() {
        match ch.as_str() {
            "z" => E::Event(C::Redo),
            _ => return None,
        }
    } else {
        match ch.as_str() {
            "s" => E::Save { force: false },
            "c" => E::Event(C::Copy),
            "x" => E::Event(C::Cut),
            "v" => E::PasteClipboard,
            "a" => E::Event(C::SelectAll),
            "z" => E::Event(C::Undo),
            "y" => E::Event(C::Redo),
            "f" => E::Event(C::OpenSearch),
            "h" => E::Event(C::OpenSearchReplace),
            "g" => E::Event(C::OpenGotoLine),
            _ => return None,
        }
    };
    Some(Msg::Files(FilesMsg::Editor(em)))
}

/// Navigation keys owned by the file browser's tab while it is focused.
pub(in crate::app) fn files_full_key(
    app: &App,
    key: &Key,
    latin: Option<&Key>,
    m: keyboard::Modifiers,
) -> Option<Msg> {
    let cmd = m.command() || m.control();
    if cmd && !m.alt() && !m.shift() {
        let eff = match key {
            Key::Character(c) if !c.is_ascii() => latin.unwrap_or(key),
            _ => key,
        };
        return match eff {
            Key::Character(c) if c.eq_ignore_ascii_case("s") && app.files.editor.has_tabs() => {
                Some(Msg::Files(FilesMsg::Editor(crate::app::EditorMsg::Save {
                    force: false,
                })))
            }
            Key::Character(c) if c.eq_ignore_ascii_case("w") && app.files.editor.has_tabs() => app
                .files
                .editor
                .active
                .map(|idx| Msg::Files(FilesMsg::Editor(crate::app::EditorMsg::CloseTab(idx)))),
            Key::Character(c) if c.eq_ignore_ascii_case("f") && app.files.editor.has_tabs() => {
                Some(Msg::Files(FilesMsg::Editor(
                    crate::app::EditorMsg::OpenSearch,
                )))
            }
            Key::Named(Named::PageDown) if app.files.editor.has_tabs() => Some(Msg::Files(
                FilesMsg::Editor(crate::app::EditorMsg::CycleTab(1)),
            )),
            Key::Named(Named::PageUp) if app.files.editor.has_tabs() => Some(Msg::Files(
                FilesMsg::Editor(crate::app::EditorMsg::CycleTab(-1)),
            )),
            Key::Character(c) if c.eq_ignore_ascii_case("c") => app
                .files
                .model
                .selection
                .iter()
                .next()
                .cloned()
                .map(|p| Msg::Files(FilesMsg::CopyPath(p))),
            Key::Character(c) if c.eq_ignore_ascii_case("r") => Some(Msg::Files(FilesMsg::Refresh)),
            _ => None,
        };
    }
    if m.control() || m.command() || m.alt() {
        return None;
    }
    match key {
        Key::Named(Named::ArrowDown) => Some(Msg::Files(FilesMsg::Step(1))),
        Key::Named(Named::ArrowUp) => Some(Msg::Files(FilesMsg::Step(-1))),
        Key::Named(Named::Enter) => Some(Msg::Files(FilesMsg::OpenSelected)),
        Key::Named(Named::Backspace) => Some(Msg::Files(FilesMsg::Up)),
        Key::Named(Named::F5) => Some(Msg::Files(FilesMsg::Refresh)),
        Key::Named(Named::Escape) => {
            if app.files.inline.is_some() {
                Some(Msg::Files(FilesMsg::InlineCancel))
            } else if app.files.menu.is_some() {
                Some(Msg::Files(FilesMsg::Menu(None)))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// A key in the new-session dialog; `on_setup`: its second step is open.
pub(in crate::app) fn new_session_key(key: &Key, on_setup: bool) -> Option<FleetMsg> {
    Some(match key {
        Key::Named(Named::Escape) => FleetMsg::NewSetup(false),
        Key::Named(Named::Tab) => FleetMsg::NewSetup(!on_setup),
        Key::Named(Named::ArrowRight) if on_setup => FleetMsg::NewCycle(1),
        Key::Named(Named::ArrowLeft) if on_setup => FleetMsg::NewCycle(-1),
        Key::Named(Named::ArrowDown) => FleetMsg::Move(1),
        Key::Named(Named::ArrowUp) => FleetMsg::Move(-1),
        Key::Named(Named::Enter) => FleetMsg::Enter,
        _ => return None,
    })
}

pub(in crate::app) fn projects_key(key: &Key, on_create: bool) -> Option<FleetMsg> {
    Some(match key {
        Key::Named(Named::Escape) => FleetMsg::ProjectsCreateStep(false),
        Key::Named(Named::Tab) if !on_create => FleetMsg::ProjectsCreateStep(true),
        Key::Named(Named::ArrowDown) if !on_create => FleetMsg::Move(1),
        Key::Named(Named::ArrowUp) if !on_create => FleetMsg::Move(-1),
        Key::Named(Named::Enter) => FleetMsg::Enter,
        _ => return None,
    })
}

/// Keyboard shortcuts when a PR Viewer workspace tab is focused.
fn pr_viewer_key(
    app: &App,
    pr_key: crate::PrKey,
    key: &Key,
    latin: Option<&Key>,
    m: keyboard::Modifiers,
) -> Option<Msg> {
    use crate::app::{PrViewerMsg, PrViewerTab};
    use protoagent_ui_lib::diff_model::DiffViewMode;

    let st = app.pr_viewer.open.get(&pr_key)?;
    if *key == Key::Named(Named::Escape) {
        if st.inline_target.is_some() {
            return Some(Msg::PrViewer(PrViewerMsg::CloseInline(pr_key)));
        }
        if st.review_open {
            return Some(Msg::PrViewer(PrViewerMsg::ToggleReview(pr_key)));
        }
        return None;
    }
    if !m.is_empty() || st.is_typing() {
        return None;
    }
    let is_ch = |ch: &str| {
        [Some(key), latin]
            .into_iter()
            .flatten()
            .any(|k| matches!(k, Key::Character(c) if c.eq_ignore_ascii_case(ch)))
    };
    for (idx, digit) in ["1", "2", "3", "4", "5"].into_iter().enumerate() {
        if is_ch(digit) {
            return Some(Msg::PrViewer(PrViewerMsg::SetTab(
                pr_key,
                PrViewerTab::ALL[idx],
            )));
        }
    }
    if is_ch("j") {
        return Some(Msg::PrViewer(PrViewerMsg::StepSelection(pr_key, 1)));
    }
    if is_ch("k") {
        return Some(Msg::PrViewer(PrViewerMsg::StepSelection(pr_key, -1)));
    }
    if is_ch("u") && st.tab == PrViewerTab::Files {
        return Some(Msg::PrViewer(PrViewerMsg::SetDiffMode(
            pr_key,
            DiffViewMode::Unified,
        )));
    }
    if is_ch("s") && st.tab == PrViewerTab::Files {
        return Some(Msg::PrViewer(PrViewerMsg::SetDiffMode(
            pr_key,
            DiffViewMode::Split,
        )));
    }
    if is_ch("w") && st.tab == PrViewerTab::Files {
        return Some(Msg::PrViewer(PrViewerMsg::ToggleIgnoreWs(pr_key)));
    }
    if is_ch("r") {
        return Some(Msg::PrViewer(PrViewerMsg::ToggleReview(pr_key)));
    }
    if is_ch("v") && st.tab == PrViewerTab::Files {
        if let Some(path) = st.selected_file.clone() {
            let viewed = st
                .overview
                .as_ref()
                .and_then(|ov| ov.files.iter().find(|f| f.path == path))
                .is_some_and(|f| f.viewed);
            return Some(Msg::PrViewer(PrViewerMsg::ToggleFileViewed(
                pr_key, path, !viewed,
            )));
        }
    }
    if is_ch("e") && st.tab == PrViewerTab::Files && !st.workdir.is_empty() {
        if let Some(path) = st.selected_file.clone() {
            return Some(Msg::PrViewer(PrViewerMsg::OpenFileInEditor(pr_key, path)));
        }
    }
    None
}

/// Global project text search chord (`Ctrl+Shift+F` / `Cmd+Shift+F`), including non-Latin layouts.
pub(crate) fn is_project_search_chord(
    key: &Key,
    latin: Option<&Key>,
    m: keyboard::Modifiers,
) -> bool {
    let cmd_shift = (m.command() || m.control()) && m.shift() && !m.alt();
    cmd_shift
        && [Some(key), latin]
            .into_iter()
            .flatten()
            .any(|k| matches!(k, Key::Character(c) if c.eq_ignore_ascii_case("f")))
}
