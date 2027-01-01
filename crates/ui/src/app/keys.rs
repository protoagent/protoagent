//! Keyboard: `handle_key`. Every app key comes from the `Keymap` (`keys_table`); here are
//! the messages of its actions and the keys that are not the app's (terminal input).

use crate::keys_table::{Action, Chord, Ctx, Hit, KeyName, Keymap};
use crate::*;
use keyboard::key::Named;
use keyboard::Key;
use pane_grid::{Axis, Direction};

mod dispatch;
pub(crate) use dispatch::is_project_search_chord;
// the keys of single screens, for the tests next to this file and in `app/files`
#[cfg(test)]
pub(crate) use dispatch::*;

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

/// Keyboard state of the app: the effective key table, its warnings, a rebinding in progress
/// in Settings, and the modifiers held right now.
#[derive(Default)]
pub struct KeysUi {
    /// The effective key table
    pub map: keys_table::Keymap,
    /// What `prefs.keys` had that could not apply; shown in Settings
    pub warnings: Vec<String>,
    /// Settings is capturing a chord for this action and slot
    pub rebinding: Option<Rebind>,
    /// the editor's last warning or refusal, shown under its action
    pub note: Option<RebindNote>,
    /// The modifiers of `SessionByNumber` are held: the session list shows the numbers
    pub digit_mods_held: bool,
    /// Shift is held: a click on a session opens it beside the focused pane
    pub shift_held: bool,
    /// Cmd (macOS) or Ctrl is held: multi-select toggle in the file browser
    pub cmd_held: bool,
    /// Ctrl is held (distinct from Cmd on macOS)
    pub ctrl_held: bool,
    /// Alt (Option on macOS) is held: opens a PR in the built-in viewer on click
    pub alt_held: bool,
    /// The configured zoom/mouse modifier (`keys.map.mouse_mods()`, Ctrl on Linux / Cmd on macOS) is held
    pub zoom_mod_held: bool,
    /// Fractional trackpad pixel accumulator for `Ctrl/Cmd + wheel` zoom.
    pub zoom_wheel_accum: protoagent_ui_lib::scroll::ScrollAccum,
    /// Last OS window that received a `ZoomWheel` delta (switching windows resets `zoom_wheel_accum`).
    pub zoom_wheel_win: Option<iced::window::Id>,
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
                self.keys.rebinding = Some(Rebind { action, slot });
                self.keys.note = None;
            }
            KeysMsg::CancelCapture => {
                self.keys.rebinding = None;
                self.keys.note = None;
            }
            KeysMsg::Remove(a, i) => {
                let mut chords = self.keys.map.chords(a).to_vec();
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
                self.keys.note = None;
                self.reload_keys();
            }
            KeysMsg::Preset(p) => {
                self.prefs.keys.preset = p;
                self.keys.note = None;
                self.reload_keys();
            }
            KeysMsg::Mouse(m) => {
                self.prefs.keys.mouse = m;
                self.keys.note = None;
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
        }) = self.keys.note.take()
        else {
            return;
        };
        let mut candidate = self.keys.map.clone();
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
            self.keys.note = Some(RebindNote {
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
        self.keys.rebinding = None;
        let text = removed
            .iter()
            .map(|(o, y)| {
                format!(
                    "{} removed from «{}»",
                    self.keys.map.chord_label(*y),
                    o.what()
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        self.keys.note = Some(RebindNote {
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
        (self.keys.map, self.keys.warnings) = Keymap::from_config(&self.prefs.keys);
    }

    /// Gives `a` these chords, unless one is taken by another action where both listen: then
    /// the note says by what and nothing changes. `bind` keeps only what differs from the
    /// preset. True when applied.
    fn rebind(&mut self, a: Action, chords: Vec<Chord>) -> bool {
        let mut candidate = self.keys.map.clone();
        candidate.set(a, chords.clone());
        if let Some(c) = candidate
            .conflicts()
            .into_iter()
            .find(|c| c.a == a || c.b == a)
        {
            let other = if c.a == a { c.b } else { c.a };
            self.keys.note = Some(RebindNote {
                action: a,
                text: format!(
                    "{} is taken by «{}»",
                    self.keys.map.chord_label(c.chord),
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
            .flat_map(|c| self.keys.map.warnings(a, *c))
            .collect();
        self.keys.note = (!warnings.is_empty()).then(|| RebindNote {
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
            Key::Named(Named::Escape) => self.keys.rebinding = None,
            Key::Named(Named::Backspace) => {
                self.keys.rebinding = None;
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
                        self.keys.note = Some(note(e));
                        return Task::none();
                    }
                };
                // a number action keeps its digits: only the modifiers change
                if a.takes_digit() {
                    if !matches!(c.key, KeyName::Char(d) if d.is_ascii_digit()) {
                        self.keys.note = Some(note("press a modifier and a digit".into()));
                        return Task::none();
                    }
                    c.key = KeyName::Digit;
                }
                let mut chords = self.keys.map.chords(a).to_vec();
                match r.slot {
                    Some(i) if i < chords.len() => chords[i] = c,
                    _ => chords.push(c),
                }
                if self.rebind(a, chords) {
                    self.keys.rebinding = None;
                }
            }
        }
        Task::none()
    }
}

#[cfg(test)]
#[path = "keys_tests.rs"]
mod tests;
