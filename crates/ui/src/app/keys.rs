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
mod tests {
    use super::*;

    /// The Linux keys with Linux labels, whatever OS runs the tests.
    fn app() -> App {
        App {
            keys: keys_table::Keymap::linux().with_glyphs(keys_table::Glyphs::Words),
            ..App::default()
        }
    }

    /// The app's keymap with Linux labels: a rebind rebuilds it with the labels of this OS.
    fn words(app: &App) -> keys_table::Keymap {
        app.keys.clone().with_glyphs(keys_table::Glyphs::Words)
    }

    fn msg(app: &App, key: Key, m: keyboard::Modifiers) -> Option<String> {
        app.keys
            .hit(&key, &key, m, app.key_ctx())
            .and_then(|h| app.action_msg(h))
            .map(|m| format!("{m:?}"))
    }

    /// The keys that were `HOTKEYS` before the one table still send their messages.
    #[test]
    fn pane_and_tab_keys_reach_their_msgs() {
        use keyboard::Modifiers as M;
        let term = App {
            screen: Screen::Terminal,
            ..app()
        };
        let ch = |s: &str| Key::Character(s.into());
        let cases = [
            (ch(","), M::CTRL, Msg::Modal(ModalMsg::OpenSettings)),
            (ch("b"), M::CTRL, Msg::Layout(LayoutMsg::ToggleRail)),
            (
                ch("D"),
                M::CTRL | M::SHIFT,
                Msg::Pane(PaneMsg::Split(Axis::Vertical)),
            ),
            (
                ch("E"),
                M::CTRL | M::SHIFT,
                Msg::Pane(PaneMsg::Split(Axis::Horizontal)),
            ),
            (ch("W"), M::CTRL | M::SHIFT, Msg::Pane(PaneMsg::Close(None))),
            (
                Key::Named(Named::Tab),
                M::CTRL,
                Msg::Pane(PaneMsg::CycleTab(1)),
            ),
            (
                Key::Named(Named::PageDown),
                M::CTRL,
                Msg::Pane(PaneMsg::CycleTab(1)),
            ),
            (
                Key::Named(Named::PageUp),
                M::CTRL,
                Msg::Pane(PaneMsg::CycleTab(-1)),
            ),
            (
                Key::Named(Named::Tab),
                M::CTRL | M::SHIFT,
                Msg::Pane(PaneMsg::CycleTab(-1)),
            ),
            (
                Key::Named(Named::ArrowLeft),
                M::ALT,
                Msg::Pane(PaneMsg::FocusAdjacent(Direction::Left)),
            ),
            (
                Key::Named(Named::ArrowDown),
                M::ALT,
                Msg::Pane(PaneMsg::FocusAdjacent(Direction::Down)),
            ),
            (
                Key::Named(Named::ArrowDown),
                M::ALT | M::SHIFT,
                Msg::Session(SessionMsg::Step(1)),
            ),
            (
                Key::Named(Named::ArrowUp),
                M::ALT | M::SHIFT,
                Msg::Session(SessionMsg::Step(-1)),
            ),
            (ch("C"), M::CTRL | M::SHIFT, Msg::Term(TermMsg::Copy)),
            (ch("V"), M::CTRL | M::SHIFT, Msg::Term(TermMsg::Paste)),
        ];
        for (key, m, want) in cases {
            let label = format!("{key:?} {m:?}");
            assert_eq!(msg(&term, key, m), Some(format!("{want:?}")), "{label}");
        }
    }

    /// One key — one action: Ctrl T always makes a new terminal, Enter opens the selected one.
    #[test]
    fn ctrl_t_is_new_terminal_enter_opens_selected() {
        let ctrl_t = |app: &App| msg(app, Key::Character("t".into()), keyboard::Modifiers::CTRL);
        let enter = |app: &App| msg(app, Key::Named(Named::Enter), keyboard::Modifiers::empty());
        let sel = App {
            selected: Some((ProjectKey::local("/p"), SessionKey::local("s1"))),
            ..app()
        };
        let new = Some(format!("{:?}", sel.new_terminal_msg()));
        assert_eq!(ctrl_t(&sel), new);
        assert_eq!(
            enter(&sel),
            Some(format!(
                "{:?}",
                Msg::Session(SessionMsg::OpenTerminal {
                    project: ProjectKey::local("/p"),
                    session: SessionKey::local("s1")
                })
            ))
        );
        assert_eq!(enter(&app()), None);
        let term = App {
            screen: Screen::Terminal,
            ..sel
        };
        assert_eq!(
            ctrl_t(&term),
            Some(format!("{:?}", term.new_terminal_msg()))
        );
        // Enter in the terminal goes to the agent
        assert_eq!(enter(&term), None);
    }

    #[test]
    fn queue_key_reaches_its_msg_from_the_terminal() {
        let app = App {
            screen: Screen::Terminal,
            ..app()
        };
        let cs = keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT;
        assert_eq!(
            msg(&app, Key::Character("Q".into()), cs),
            Some(format!("{:?}", Msg::Queue(QueueMsg::Toggle)))
        );
    }

    #[test]
    fn overlay_takes_keys_from_the_terminal() {
        let mut app = App {
            screen: Screen::Terminal,
            ..app()
        };
        assert_eq!(app.key_ctx(), Ctx::Terminal);
        app.queue.overlay = Overlay::Queue;
        assert_eq!(app.key_ctx(), Ctx::Queue);
        app.queue.overlay = Overlay::Peek(SessionKey::local("s"));
        assert_eq!(app.key_ctx(), Ctx::Peek);
    }

    /// Pane keys act on what lies under an overlay, so an overlay takes them.
    #[test]
    fn overlay_takes_pane_keys_from_the_terminal() {
        let close = || Key::Character("W".into());
        let mods = keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT;
        let mut app = App {
            screen: Screen::Terminal,
            ..app()
        };
        assert!(msg(&app, close(), mods).is_some());
        app.queue.overlay = Overlay::Peek(SessionKey::local("s"));
        assert!(msg(&app, close(), mods).is_none());
        app.queue.overlay = Overlay::Queue;
        assert!(msg(&app, close(), mods).is_none());
    }

    #[test]
    fn pr_screen_keys_yield_to_an_overlay() {
        let mut app = App {
            screen: Screen::Prs(ProjectKey::local("/p"), SessionKey::local("s")),
            ..app()
        };
        assert_eq!(app.key_ctx(), Ctx::Pr);
        app.queue.overlay = Overlay::Queue;
        assert_eq!(app.key_ctx(), Ctx::Queue);
    }

    #[test]
    fn question_mark_toggles_the_key_sheet() {
        let mut app = app();
        let q = || Key::Character("?".into());
        let press = |app: &mut App| {
            let _ = app.handle_key(q(), q(), keyboard::Modifiers::SHIFT, None);
        };
        let _ = app.update(Msg::Modal(ModalMsg::ToggleKeys));
        assert!(matches!(app.modal, Some(modal::Kind::Keys)));
        press(&mut app);
        assert!(app.modal.is_none());
    }

    #[test]
    fn search_key_closes_the_palette() {
        let mut app = app();
        app.palette.open = true;
        let p = || Key::Character("p".into());
        let task = app.handle_key(p(), p(), keyboard::Modifiers::CTRL, None);
        assert!(task.units() > 0);
    }

    /// A Russian layout: Ctrl T is still a new terminal, Ctrl+С still reaches the agent as ^C,
    /// and plain Cyrillic is typed as is.
    #[test]
    fn a_russian_layout_keeps_the_keys() {
        use keyboard::key::{Code, Physical};
        let app = App {
            screen: Screen::Terminal,
            ..app()
        };
        let ch = |s: &str| Key::Character(s.into());
        let hit = |s: &str, code: Code, m: keyboard::Modifiers| {
            let latin = keys_table::latin_key(&ch(s), Physical::Code(code));
            app.key_hit(&ch(s), &ch(s), m, latin.as_ref())
                .map(|h| h.action)
        };
        let ctrl = keyboard::Modifiers::CTRL;
        let cs = ctrl | keyboard::Modifiers::SHIFT;
        assert_eq!(hit("е", Code::KeyT, ctrl), Some(Action::NewTerminal));
        assert_eq!(hit("В", Code::KeyD, cs), Some(Action::SplitRight));
        assert_eq!(hit("с", Code::KeyC, ctrl), None);
        // Ctrl+С goes to the agent with the C key's control byte
        let mode = Default::default();
        let latin = keys_table::latin_key(&ch("с"), Physical::Code(Code::KeyC));
        let c = latin.expect("Cyrillic с is on the C key");
        assert_eq!(key_to_input(&c, &ch("с"), ctrl, mode), Some(vec![0x03]));
        // plain Cyrillic stays text: the terminal path swaps the key only under Ctrl
        assert_eq!(
            key_to_input(&ch("т"), &ch("т"), keyboard::Modifiers::empty(), mode),
            Some("т".as_bytes().to_vec())
        );
    }

    /// On a Mac an unbound Cmd chord is swallowed, Ctrl goes to the agent.
    #[test]
    fn mac_terminal_keeps_cmd_and_gives_ctrl_away() {
        let mut app = App {
            screen: Screen::Terminal,
            keys: keys_table::Keymap::macos(),
            ..App::default()
        };
        let x = || Key::Character("x".into());
        let cmd = keyboard::Modifiers::LOGO;
        assert_eq!(app.handle_key(x(), x(), cmd, None).units(), 0);
        let ctrl = keyboard::Modifiers::CTRL;
        assert_eq!(app.handle_key(x(), x(), ctrl, None).units(), 1);
        let cs = ctrl | keyboard::Modifiers::SHIFT;
        assert_eq!(app.handle_key(x(), x(), cs, None).units(), 1);
        // and Cmd T is the app's
        assert_eq!(
            msg(&app, Key::Character("t".into()), cmd),
            Some(format!("{:?}", app.new_terminal_msg()))
        );
    }

    #[test]
    fn option_as_meta_sends_the_key_not_its_symbol() {
        let ch = |s: &str| Key::Character(s.into());
        let alt = keyboard::Modifiers::ALT;
        let mode = Default::default();
        let meta = |typed: &str, m, on| {
            let (t, m) = option_key(&ch("b"), ch(typed), m, on);
            key_to_input(&ch("b"), &t, m, mode)
        };
        assert_eq!(meta("∫", alt, true), Some(b"\x1bb".to_vec()));
        assert_eq!(
            meta("ı", alt | keyboard::Modifiers::SHIFT, true),
            Some(b"\x1bB".to_vec())
        );
        // off: Option types its character (€, – …), without the ESC
        assert_eq!(meta("∫", alt, false), Some("∫".as_bytes().to_vec()));
        // no Option: nothing changes
        assert_eq!(
            meta("b", keyboard::Modifiers::empty(), true),
            Some(b"b".to_vec())
        );
    }

    /// The reference rows under the editable table are the keys that are not table actions.
    #[test]
    fn settings_reference_rows_are_not_actions() {
        let keys = app().keys;
        let list = hotkey_list(&keys);
        let whats: Vec<&str> = keys_table::ALL.iter().map(|a| a.what()).collect();
        assert!(list.iter().all(|r| !whats.contains(&r.1)));
        assert_eq!(list.len(), 1 + OTHER_KEYS.len());
        assert!(list.contains(&("Ctrl click".to_string(), "open link in terminal")));
    }

    /// The editor on the Settings screen with the Linux preset.
    fn editor() -> App {
        let mut a = App {
            screen: Screen::Settings(SettingsPage::Shortcuts),
            ..app()
        };
        a.prefs.keys.preset = "linux".into();
        a
    }

    fn press(app: &mut App, s: &str) -> Task<Msg> {
        let c = keys_table::Chord::parse(s).expect("chord");
        let key = match c.key {
            KeyName::Char(ch) => Key::Character(ch.to_string().into()),
            KeyName::Named(n) => Key::Named(n),
            KeyName::Digit => Key::Character("5".into()),
        };
        app.handle_key(key.clone(), key, c.mods, None)
    }

    /// Ctrl N is the new-session dialog's; in it Tab and Esc walk the steps, and ←→ change a
    /// setting only on the setup step (on the first they move the filter's cursor).
    #[test]
    fn new_session_keys() {
        let app = editor();
        let c = keys_table::Chord::parse("Ctrl+N").expect("chord");
        let n = Key::Character("n".into());
        assert_eq!(
            app.key_hit(&n, &n, c.mods, None).map(|h| h.action),
            Some(Action::NewSession)
        );
        let k = |n| Key::Named(n);
        let m = |key, on| format!("{:?}", new_session_key(&k(key), on));
        assert_eq!(m(Named::Tab, false), "Some(NewSetup(true))");
        assert_eq!(m(Named::Tab, true), "Some(NewSetup(false))");
        assert_eq!(m(Named::Escape, true), "Some(NewSetup(false))");
        assert_eq!(m(Named::ArrowRight, true), "Some(NewCycle(1))");
        assert_eq!(m(Named::ArrowLeft, false), "None");
    }

    #[test]
    fn projects_dialog_keys() {
        let app = editor();
        let c = keys_table::Chord::parse("Ctrl+Shift+N").expect("chord");
        let n = Key::Character("n".into());
        assert_eq!(
            app.key_hit(&n, &n, c.mods, None).map(|h| h.action),
            Some(Action::Projects)
        );
        let k = |n| Key::Named(n);
        let m = |key, on| format!("{:?}", projects_key(&k(key), on));
        assert_eq!(m(Named::Tab, false), "Some(ProjectsCreateStep(true))");
        assert_eq!(m(Named::Tab, true), "None");
        assert_eq!(m(Named::Escape, true), "Some(ProjectsCreateStep(false))");
        assert_eq!(m(Named::ArrowDown, false), "Some(Move(1))");
        assert_eq!(m(Named::ArrowDown, true), "None");
        assert_eq!(m(Named::Enter, true), "Some(Enter)");
    }

    #[test]
    fn a_taken_chord_is_refused() {
        let mut app = editor();
        let before = app.keys.clone();
        let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
        // Ctrl B is the rail's
        assert_eq!(press(&mut app, "Ctrl+B").units(), 0, "not executed");
        assert_eq!(app.keys, before);
        assert!(app.prefs.keys.bind.is_empty());
        let note = app.rebind_note.clone().expect("refused");
        assert!(
            note.refused && note.text.contains("show / hide sessions rail"),
            "{note:?}"
        );
        assert!(app.rebinding.is_some(), "still capturing");
    }

    #[test]
    fn take_over_moves_a_taken_chord() {
        let mut app = editor();
        let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
        let _ = press(&mut app, "Ctrl+B");
        let _ = app.handle_keys(KeysMsg::TakeOver);
        let ctrl_b = keys_table::Chord::parse("Ctrl+B").expect("chord");
        assert_eq!(app.keys.chords(Action::NewTerminal), &[ctrl_b]);
        assert!(app.keys.chords(Action::ToggleRail).is_empty());
        assert_eq!(app.prefs.keys.bind.get("toggle_rail"), Some(&vec![]));
        assert!(app.keys.conflicts().is_empty());
        assert_eq!(app.rebinding, None);
        let note = app.rebind_note.clone().expect("note");
        assert!(
            !note.refused
                && note
                    .text
                    .contains("removed from «show / hide sessions rail»"),
            "{note:?}"
        );
        // an action with two chords loses only the taken one
        let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
        let _ = press(&mut app, "Ctrl+Tab");
        let _ = app.handle_keys(KeysMsg::TakeOver);
        assert_eq!(words(&app).labels(Action::TabNext), "Ctrl PgDn");
        assert!(app.keys.conflicts().is_empty());
    }

    #[test]
    fn a_function_key_is_captured() {
        let mut app = editor();
        let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
        let _ = press(&mut app, "Ctrl+Shift+F5");
        assert_eq!(app.rebinding, None);
        assert_eq!(
            app.prefs.keys.bind.get("search").and_then(|b| b.last()),
            Some(&"Ctrl+Shift+F5".to_string())
        );
    }

    #[test]
    fn a_new_capture_drops_the_take_over() {
        let mut app = editor();
        let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
        let _ = press(&mut app, "Ctrl+B");
        assert!(app
            .rebind_note
            .as_ref()
            .is_some_and(|n| n.pending.is_some()));
        let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
        let before = app.keys.clone();
        let _ = app.handle_keys(KeysMsg::TakeOver);
        assert_eq!(app.keys, before);
        assert!(app.prefs.keys.bind.is_empty());
    }

    #[test]
    fn bind_keeps_only_differences() {
        let mut app = editor();
        let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
        let _ = press(&mut app, "Ctrl+Shift+M");
        assert_eq!(app.rebinding, None);
        assert_eq!(
            app.prefs.keys.bind.get("new_terminal"),
            Some(&vec!["Ctrl+Shift+M".to_string()])
        );
        assert_eq!(words(&app).label(Action::NewTerminal), "Ctrl ⇧ M");
        // the preset's chord again: no override left
        let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
        let _ = press(&mut app, "Ctrl+T");
        assert!(app.prefs.keys.bind.is_empty());
        // Reset, then Reset all
        let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, None));
        let _ = press(&mut app, "Ctrl+Shift+M");
        let _ = app.handle_keys(KeysMsg::Reset(Action::NewTerminal));
        assert!(app.prefs.keys.bind.is_empty());
        let _ = app.handle_keys(KeysMsg::Remove(Action::TabNext, 1));
        let _ = app.handle_keys(KeysMsg::Remove(Action::TabPrev, 1));
        assert_eq!(app.prefs.keys.bind.len(), 2);
        let _ = app.handle_keys(KeysMsg::ResetAll);
        assert!(app.prefs.keys.bind.is_empty());
        assert_eq!(words(&app).labels(Action::TabNext), "Ctrl Tab · Ctrl PgDn");
    }

    #[test]
    fn capture_takes_the_keys() {
        let mut app = editor();
        let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
        // Esc ends the capture, not Settings
        let _ = press(&mut app, "Esc");
        assert_eq!(app.rebinding, None);
        assert_eq!(app.screen, Screen::Settings(SettingsPage::Shortcuts));
        // an app chord is captured, not run (Ctrl T is taken: refused, still capturing)
        let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
        assert_eq!(press(&mut app, "Ctrl+T").units(), 0);
        assert!(app.rebinding.is_some());
        // a number action keeps its digits
        let _ = app.handle_keys(KeysMsg::Capture(Action::SessionByNumber, Some(0)));
        let _ = press(&mut app, "Alt+Shift+K");
        assert!(app
            .rebind_note
            .as_ref()
            .is_some_and(|n| n.text.contains("digit")));
        let _ = press(&mut app, "Alt+Shift+5");
        assert_eq!(words(&app).label(Action::SessionByNumber), "Alt ⇧ 1–0");
        // leaving Settings ends a capture
        let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
        let _ = app.update(Msg::Modal(ModalMsg::CloseSettings));
        assert_eq!(app.rebinding, None);
        // so does leaving it through the rail: the press is a normal key
        let _ = app.update(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts)));
        let _ = app.handle_keys(KeysMsg::Capture(Action::Search, None));
        let _ = app.update(Msg::Nav(NavMsg::Home));
        let _ = press(&mut app, "Ctrl+Shift+Y");
        assert_eq!(app.rebinding, None);
        assert!(!app.prefs.keys.bind.contains_key("search"));
    }

    #[test]
    fn a_binding_survives_ui_json() {
        let mut app = editor();
        let _ = app.handle_keys(KeysMsg::Capture(Action::NewTerminal, Some(0)));
        let _ = press(&mut app, "Ctrl+Shift+N");
        let back = App::from_ui(app.ui_state());
        assert_eq!(back.prefs.keys, app.prefs.keys);
        assert_eq!(
            back.keys.chords(Action::NewTerminal),
            app.keys.chords(Action::NewTerminal)
        );
    }
}
