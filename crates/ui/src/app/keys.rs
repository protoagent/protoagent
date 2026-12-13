//! Keyboard: `handle_key`. Every app key comes from the `Keymap` (`keys_table`); here are
//! the messages of its actions and the keys that are not the app's (terminal input).

use crate::keys_table::{Action, Chord, Ctx, Hit, KeyName, Keymap};
use crate::*;
use keyboard::key::Named;
use keyboard::Key;
use pane_grid::{Axis, Direction};

/// Shown in Settings after the link click; handled elsewhere (terminal widget, editor, palette,
/// modal).
const OTHER_KEYS: &[(&str, &str)] = &[
    ("Shift drag", "select text while the TUI uses the mouse"),
    ("Esc", "close palette / dialog"),
    ("Ctrl S", "save active file in editor"),
    ("Ctrl F / H", "find / replace in editor"),
    ("Ctrl Shift F", "search across project files"),
    ("Ctrl G", "go to line in editor"),
    ("Shift Alt F", "format JSON / TOML in editor"),
    (
        "Ctrl Space / F12",
        "LSP completions / go to definition (when LSP enabled)",
    ),
    ("Ctrl B / Ctrl Shift E", "toggle file explorer sidebar"),
    ("Ctrl Shift M", "cycle Markdown Preview / Split / Source"),
    ("Ctrl W", "close active file tab in editor"),
];

/// Reference rows of the Settings shortcuts page, below the editable table: the keys that
/// are not table actions — the link click and `OTHER_KEYS`.
pub(crate) fn hotkey_list(keys: &keys_table::Keymap) -> Vec<(String, &'static str)> {
    let link = (
        format!("{} click", keys.mouse_label()),
        "open link in terminal",
    );
    std::iter::once(link)
        .chain(OTHER_KEYS.iter().map(|(k, w)| (k.to_string(), *w)))
        .collect()
}

/// A chord being captured in Settings: the action and the slot it replaces (`None` adds one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rebind {
    pub action: Action,
    pub slot: Option<usize>,
}

/// The last thing the editor said about an action: a warning, or a refusal (`refused`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebindNote {
    pub action: Action,
    pub text: String,
    pub refused: bool,
    /// the refused chords, offered to "Take over" from the actions they conflict with
    pub pending: Option<Vec<Chord>>,
}

/// The key editor of Settings → Keyboard shortcuts. Not a `PrefMsg`: `Prefs::update` sees only
/// `Prefs`, while the editor rebuilds `App::keys` and reports refusals.
#[derive(Debug, Clone)]
pub enum KeysMsg {
    /// start capturing a chord for the action's slot (`None`: a new chord)
    Capture(Action, Option<usize>),
    CancelCapture,
    /// drop one chord of the action
    Remove(Action, usize),
    /// back to the preset's chords
    Reset(Action),
    /// drop every override
    ResetAll,
    /// "" (this OS), "linux", "macos"
    Preset(String),
    /// the link click / wheel modifier, `KeysConfig::mouse` form; "" — the preset's
    Mouse(String),
    /// apply the refused chords of the note, removing them from the actions they conflict with
    TakeOver,
}

impl App {
    pub(crate) fn handle_keys(&mut self, msg: KeysMsg) -> Task<Msg> {
        match msg {
            KeysMsg::Capture(action, slot) => {
                self.rebinding = Some(Rebind { action, slot });
                self.rebind_note = None;
            }
            KeysMsg::CancelCapture => {
                self.rebinding = None;
                self.rebind_note = None;
            }
            KeysMsg::Remove(a, i) => {
                let mut chords = self.keys.chords(a).to_vec();
                if i < chords.len() {
                    chords.remove(i);
                    self.rebind(a, chords);
                }
            }
            KeysMsg::Reset(a) => {
                let preset = Keymap::preset_of(&self.prefs.keys).chords(a).to_vec();
                self.rebind(a, preset);
            }
            KeysMsg::ResetAll => {
                self.prefs.keys.bind.clear();
                self.rebind_note = None;
                self.reload_keys();
            }
            KeysMsg::Preset(p) => {
                self.prefs.keys.preset = p;
                self.rebind_note = None;
                self.reload_keys();
            }
            KeysMsg::Mouse(m) => {
                self.prefs.keys.mouse = m;
                self.rebind_note = None;
                self.reload_keys();
            }
            KeysMsg::TakeOver => self.take_over(),
        }
        Task::none()
    }

    /// Applies the note's pending chords: every chord of another action that conflicts with
    /// them is dropped (its other chords stay). Checked on the candidate first: all or nothing.
    fn take_over(&mut self) {
        let Some(RebindNote {
            action: a,
            pending: Some(chords),
            ..
        }) = self.rebind_note.take()
        else {
            return;
        };
        let mut candidate = self.keys.clone();
        candidate.set(a, chords.clone());
        let mut removed = Vec::new();
        for c in candidate.conflicts() {
            let other = if c.a == a { c.b } else { c.a };
            let mut left = candidate.chords(other).to_vec();
            left.retain(|y| {
                let hit = y.overlaps(c.chord);
                if hit {
                    removed.push((other, *y));
                }
                !hit
            });
            candidate.set(other, left);
        }
        if candidate.conflicts().iter().any(|c| c.a == a || c.b == a) {
            self.rebind_note = Some(RebindNote {
                action: a,
                text: "cannot take over: the chord still overlaps another action".into(),
                refused: true,
                pending: None,
            });
            return;
        }
        let mut changed: Vec<Action> = removed.iter().map(|r| r.0).collect();
        changed.dedup();
        for o in changed {
            self.store(o, candidate.chords(o));
        }
        self.store(a, &chords);
        self.reload_keys();
        self.rebinding = None;
        let text = removed
            .iter()
            .map(|(o, y)| format!("{} removed from «{}»", self.keys.chord_label(*y), o.what()))
            .collect::<Vec<_>>()
            .join("; ");
        self.rebind_note = Some(RebindNote {
            action: a,
            text,
            refused: false,
            pending: None,
        });
    }

    /// Writes `a`'s chords to `bind`, which keeps only what differs from the preset.
    fn store(&mut self, a: Action, chords: &[Chord]) {
        if Keymap::preset_of(&self.prefs.keys).chords(a) == chords {
            self.prefs.keys.bind.remove(a.id());
        } else {
            let cfg = chords.iter().map(|c| c.to_config()).collect();
            self.prefs.keys.bind.insert(a.id().into(), cfg);
        }
    }

    /// The key table from `prefs.keys`, the single source of truth.
    fn reload_keys(&mut self) {
        (self.keys, self.key_warnings) = Keymap::from_config(&self.prefs.keys);
    }

    /// Gives `a` these chords, unless one is taken by another action where both listen: then
    /// the note says by what and nothing changes. `bind` keeps only what differs from the
    /// preset. True when applied.
    fn rebind(&mut self, a: Action, chords: Vec<Chord>) -> bool {
        let mut candidate = self.keys.clone();
        candidate.set(a, chords.clone());
        if let Some(c) = candidate
            .conflicts()
            .into_iter()
            .find(|c| c.a == a || c.b == a)
        {
            let other = if c.a == a { c.b } else { c.a };
            self.rebind_note = Some(RebindNote {
                action: a,
                text: format!(
                    "{} is taken by «{}»",
                    self.keys.chord_label(c.chord),
                    other.what()
                ),
                refused: true,
                pending: Some(chords),
            });
            return false;
        }
        self.store(a, &chords);
        self.reload_keys();
        let warnings: Vec<String> = chords
            .iter()
            .flat_map(|c| self.keys.warnings(a, *c))
            .collect();
        self.rebind_note = (!warnings.is_empty()).then(|| RebindNote {
            action: a,
            text: warnings.join("; "),
            refused: false,
            pending: None,
        });
        true
    }

    /// A press while a chord is being captured: Esc cancels, Backspace removes the slot's
    /// chord, anything else becomes the chord. No app key fires meanwhile.
    fn capture(
        &mut self,
        r: Rebind,
        key: &Key,
        typed: &Key,
        m: keyboard::Modifiers,
        latin: Option<&Key>,
    ) -> Task<Msg> {
        let a = r.action;
        match key {
            Key::Named(Named::Escape) => self.rebinding = None,
            Key::Named(Named::Backspace) => {
                self.rebinding = None;
                if let Some(i) = r.slot {
                    return self.handle_keys(KeysMsg::Remove(a, i));
                }
            }
            _ => {
                let note = |text: String| RebindNote {
                    action: a,
                    text,
                    refused: true,
                    pending: None,
                };
                let mut c = match Chord::from_press(key, typed, latin, m) {
                    Ok(None) => return Task::none(),
                    Ok(Some(c)) => c,
                    Err(e) => {
                        self.rebind_note = Some(note(e));
                        return Task::none();
                    }
                };
                // a number action keeps its digits: only the modifiers change
                if a.takes_digit() {
                    if !matches!(c.key, KeyName::Char(d) if d.is_ascii_digit()) {
                        self.rebind_note = Some(note("press a modifier and a digit".into()));
                        return Task::none();
                    }
                    c.key = KeyName::Digit;
                }
                let mut chords = self.keys.chords(a).to_vec();
                match r.slot {
                    Some(i) if i < chords.len() => chords[i] = c,
                    _ => chords.push(c),
                }
                if self.rebind(a, chords) {
                    self.rebinding = None;
                }
            }
        }
        Task::none()
    }

    /// The message for a table action; None — nothing to do (no such session number).
    fn action_msg(&self, h: Hit) -> Option<Msg> {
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
            Action::KeySheet => Some(Msg::Modal(ModalMsg::ToggleKeys)),
            Action::Merge | Action::Review | Action::SendCiLog | Action::OpenPr => {
                self.pr_key(h.action)
            }
            Action::OpenSettings => Some(Msg::Modal(ModalMsg::OpenSettings)),
            Action::ToggleRail => Some(Msg::Layout(LayoutMsg::ToggleRail)),
            Action::ToggleFiles => Some(Msg::Files(FilesMsg::Toggle)),
            Action::SplitRight => Some(Msg::Pane(PaneMsg::Split(Axis::Vertical))),
            Action::SplitDown => Some(Msg::Pane(PaneMsg::Split(Axis::Horizontal))),
            Action::ClosePane => Some(Msg::Pane(PaneMsg::Close(None))),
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
    fn key_hit(
        &self,
        key: &Key,
        typed: &Key,
        m: keyboard::Modifiers,
        latin: Option<&Key>,
    ) -> Option<Hit> {
        let ctx = self.key_ctx();
        self.keys
            .hit(key, typed, m, ctx)
            .or_else(|| self.keys.hit(latin?, latin?, m, ctx))
    }

    /// An overlay takes the keys from a terminal under it.
    fn key_ctx(&self) -> Ctx {
        match &self.queue.overlay {
            Overlay::Peek(_) | Overlay::Run(..) => Ctx::Peek,
            Overlay::Queue => Ctx::Queue,
            Overlay::Closed => match self.screen {
                Screen::Terminal => Ctx::Terminal,
                Screen::Prs(..) => Ctx::Pr,
                _ => Ctx::Screen,
            },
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

        // the rail can leave Settings mid-capture: the capture ends with the page
        if self.screen != Screen::Settings(SettingsPage::Shortcuts) {
            self.rebinding = None;
        }
        // Settings is capturing a chord: the press is the chord, no app key fires
        if let Some(r) = self.rebinding {
            return self.capture(r, &key, &typed, m, latin.as_ref());
        }
        if !self.files.drag.is_idle() && key == Key::Named(Named::Escape) {
            return Task::done(Msg::Files(FilesMsg::CancelDrag));
        }
        // Global project text search (Ctrl+Shift+F / Cmd+Shift+F) when no modal/palette is open
        let cmd_shift = (m.command() || m.control()) && m.shift() && !m.alt();
        if self.modal.is_none()
            && !self.palette.open
            && self.fl.dialog.is_none()
            && cmd_shift
            && [Some(&key), latin.as_ref()]
                .into_iter()
                .flatten()
                .any(|k| matches!(k, Key::Character(c) if c.eq_ignore_ascii_case("f")))
        {
            return Task::done(Msg::Files(FilesMsg::OpenProjectSearch));
        }
        // the file browser's tab, focused, owns navigation keys (unless its code editor owns them)
        let files_on = self.ws.focused_key().is_some_and(|k| k.is_files());
        if self.screen == Screen::Terminal && files_on && self.modal.is_none() {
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
                    .any(|k| self.keys.is(Action::Search, k, k, m)) =>
                {
                    Task::done(Msg::Palette(PaletteMsg::Close))
                }
                _ => Task::none(),
            };
        }
        if let Some(crate::app::Dialog::NewSession { setup, .. }) = &self.fl.dialog {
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
        if let (Ctx::Screen, Screen::Settings(_), Key::Named(Named::Escape)) =
            (ctx, &self.screen, &key)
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
        // the run screen: Enter is its panel's primary action, Esc goes back to the project
        if let (Ctx::Screen, Screen::Run(path, _)) = (ctx, &self.screen) {
            match key {
                Key::Named(Named::Escape) => {
                    return Task::done(Msg::Nav(NavMsg::OpenProject(path.clone())));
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
        // a feed pane takes text in its input line; raw keys would corrupt the agent's stdin
        let feed = self.ws.focused_key().is_some_and(|k| self.shows_feed(k));
        if ctx == Ctx::Terminal && !feed {
            // the app's modifiers (Ctrl Shift on Linux, Cmd): unbound chords are not typed either
            if self.keys.reserved(m) {
                return Task::none();
            }
            let mode = self
                .ws
                .focused()
                .map(|t| t.shared.lock().unwrap().key_mode())
                .unwrap_or_default();
            // Ctrl+С in a Russian layout is ^C, as in xterm and VTE; plain keys keep their text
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
fn option_key(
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
fn files_full_key(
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
fn new_session_key(key: &Key, on_setup: bool) -> Option<FleetMsg> {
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

fn projects_key(key: &Key, on_create: bool) -> Option<FleetMsg> {
    Some(match key {
        Key::Named(Named::Escape) => FleetMsg::ProjectsCreateStep(false),
        Key::Named(Named::Tab) if !on_create => FleetMsg::ProjectsCreateStep(true),
        Key::Named(Named::ArrowDown) if !on_create => FleetMsg::Move(1),
        Key::Named(Named::ArrowUp) if !on_create => FleetMsg::Move(-1),
        Key::Named(Named::Enter) => FleetMsg::Enter,
        _ => return None,
    })
}

#[cfg(test)]
#[path = "keys_tests.rs"]
mod tests;
