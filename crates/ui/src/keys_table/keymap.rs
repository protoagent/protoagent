//! The active key table: `ui.json` config, presets, conflicts, `hit`.

use super::*;
use iced::keyboard::key::Named;
use iced::keyboard::{Key, Modifiers};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use Action::*;

/// A matched key: the action and its argument — the number (1–10, 0 is 10) for `Digit`
/// chords (`SessionByNumber`, `PickAnswer`), else 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub action: Action,
    pub n: i32,
}

/// `ui.json` → `keys`: a preset and only what differs from it. Kept as written, so a hand
/// edit survives the UI saving its state; `Keymap::from_config` reads it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct KeysConfig {
    /// `linux` or `macos`; empty — the preset of this OS
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preset: String,
    /// action id → its chords (`Chord::parse` form), replacing the preset's; `[]` unbinds
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bind: BTreeMap<String, Vec<String>>,
    /// modifiers held for a link click and the wheel step (`Ctrl`, `Ctrl+Shift`); empty — the preset's
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mouse: String,
}

/// Two actions that one press would trigger in a shared context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict {
    pub a: Action,
    pub b: Action,
    pub chord: Chord,
    pub ctx: Ctx,
}

/// The effective chords of every action, indexed by `Action as usize`: every action has
/// exactly one entry, so an override can replace it but never duplicate or drop it.
#[derive(Debug, Clone, PartialEq)]
pub struct Keymap {
    chords: [Vec<Chord>; COUNT],
    glyphs: Glyphs,
    /// Held for a link click, its hover and the configured wheel step in the terminal.
    mouse: Modifiers,
    /// A terminal never passes a press holding one of these to the agent: the app's chords
    /// live there, bound or not (Cmd X must not type an x).
    reserved: &'static [Modifiers],
}

/// Ctrl alone is the agent's (Ctrl C); Ctrl Shift chords are the app's.
pub(super) const LINUX_RESERVED: &[Modifiers] =
    &[Modifiers::CTRL.union(Modifiers::SHIFT), Modifiers::LOGO];

/// The preset of this OS.
impl Default for Keymap {
    fn default() -> Self {
        if crate::MAC {
            Keymap::macos()
        } else {
            Keymap::linux()
        }
    }
}

pub(super) fn parse_preset(chords: &[&str]) -> Vec<Chord> {
    chords
        .iter()
        .map(|s| Chord::parse(s).expect("preset chords parse (every_preset_chord_parses)"))
        .collect()
}

/// Actions that take the Mac's own keys instead of Cmd in place of Ctrl.
pub(super) fn mac_own(a: Action) -> Option<&'static [&'static str]> {
    Some(match a {
        // iTerm2 and Ghostty: Cmd D splits, Cmd Option arrows move between panes; plain
        // Option arrows stay the shell's word jumps
        SplitRight => &["Cmd+D"],
        SplitDown => &["Cmd+Shift+D"],
        ClosePane => &["Cmd+W"],
        CloseSession => &["Cmd+Shift+W"],
        FocusLeft => &["Cmd+Alt+Left"],
        FocusRight => &["Cmd+Alt+Right"],
        FocusUp => &["Cmd+Alt+Up"],
        FocusDown => &["Cmd+Alt+Down"],
        // Ctrl Tab cycles tabs in every Mac app; Cmd Shift ] / [ too
        TabNext => &["Cmd+Shift+]", "Ctrl+Tab"],
        TabPrev => &["Cmd+Shift+[", "Ctrl+Shift+Tab"],
        Copy => &["Cmd+C"],
        Paste => &["Cmd+V"],
        _ => return None,
    })
}

impl Keymap {
    pub fn linux() -> Keymap {
        Keymap {
            chords: std::array::from_fn(|i| parse_preset(ALL[i].linux())),
            glyphs: Glyphs::native(),
            mouse: Modifiers::CTRL,
            reserved: LINUX_RESERVED,
        }
    }

    /// The Linux keys with the app's Ctrl turned into Cmd, so Ctrl is left to the agent,
    /// except `mac_own`.
    pub fn macos() -> Keymap {
        let mut k = Keymap {
            mouse: Modifiers::LOGO,
            // every Ctrl press is the agent's
            reserved: &[Modifiers::LOGO],
            ..Keymap::linux()
        };
        for (a, chords) in ALL.iter().zip(&mut k.chords) {
            if let Some(own) = mac_own(*a) {
                *chords = parse_preset(own);
                continue;
            }
            for c in chords
                .iter_mut()
                .filter(|c| c.mods.contains(Modifiers::CTRL))
            {
                c.mods = c.mods.difference(Modifiers::CTRL) | Modifiers::LOGO;
            }
        }
        k
    }

    /// The preset of `cfg` with its overrides, and what was skipped (for Settings). A bad
    /// entry never fails the load: an unknown action or chord is skipped, and an override that
    /// clashes with another action falls back to the preset. Overrides are applied together
    /// first, so swapping two actions' keys works.
    pub fn from_config(cfg: &KeysConfig) -> (Keymap, Vec<String>) {
        let mut warnings = Vec::new();
        if !matches!(cfg.preset.as_str(), "" | "linux" | "macos") {
            warnings.push(format!("unknown preset {:?}: using this OS's", cfg.preset));
        }
        let preset = Keymap::preset_of(cfg);
        let mut k = preset.clone();
        let mut overridden = Vec::new();
        for (id, chords) in &cfg.bind {
            let Some(a) = Action::from_id(id) else {
                warnings.push(format!("unknown action {id:?}"));
                continue;
            };
            match chords.iter().map(|s| Chord::parse(s)).collect() {
                Ok(c) => {
                    k.set(a, c);
                    overridden.push(a);
                }
                Err(e) => warnings.push(format!("{id}: {e}")),
            }
        }
        // each round puts one override back, so this ends; the preset alone is clean (tested)
        while let Some(c) = k.conflicts().into_iter().next() {
            let Some(back) = [c.b, c.a].into_iter().find(|a| overridden.contains(a)) else {
                break;
            };
            let other = if back == c.a { c.b } else { c.a };
            warnings.push(format!(
                "{}: {} is taken by {}, kept the preset",
                back.id(),
                c.chord.label(k.glyphs),
                other.id()
            ));
            k.set(back, preset.chords(back).to_vec());
            overridden.retain(|a| *a != back);
        }
        if !cfg.mouse.is_empty() {
            match parse_mods(&cfg.mouse, &cfg.mouse) {
                Ok(m) if m.is_empty() => {
                    warnings.push("mouse: no modifier, kept the preset".into());
                }
                Ok(m) => {
                    if m.contains(Modifiers::SHIFT) {
                        warnings.push("mouse: Shift drag also selects text".into());
                    }
                    k.mouse = m;
                }
                Err(e) => warnings.push(format!("mouse: {e}, kept the preset")),
            }
        }
        (k, warnings)
    }

    /// The preset `cfg` names, without its overrides; an unknown one is this OS's.
    pub fn preset_of(cfg: &KeysConfig) -> Keymap {
        match cfg.preset.as_str() {
            "linux" => Keymap::linux(),
            "macos" => Keymap::macos(),
            _ => Keymap::default(),
        }
    }

    /// What the editor says about binding `c` to `a` (shown, not refused): the agent loses a
    /// key, the chord never fires in a terminal, or it holds the letter O.
    pub fn warnings(&self, a: Action, c: Chord) -> Vec<String> {
        let mut out = Vec::new();
        if a.ctxs().contains(&Ctx::Terminal) {
            if !c.leaves_agent_keys() {
                out.push("never fires in a terminal (it types there)".into());
            } else if c.mods.intersects(Modifiers::CTRL | Modifiers::ALT) && !self.reserved(c.mods)
            {
                // the keys agents and shells act on
                let control = c.mods == Modifiers::CTRL
                    && match c.key {
                        KeyName::Char(k) => "cdrzlaeuw".contains(k),
                        KeyName::Named(n) => matches!(
                            n,
                            Named::ArrowUp
                                | Named::ArrowDown
                                | Named::ArrowLeft
                                | Named::ArrowRight
                        ),
                        KeyName::Digit => false,
                    };
                let what = if control {
                    " (one of its control keys)"
                } else {
                    ""
                };
                out.push(format!(
                    "the agent will not get {}{what}",
                    c.label(self.glyphs)
                ));
            }
        }
        if c.key == KeyName::Char('o') {
            out.push("the letter O reads as 0 in a monospace font".into());
        }
        out
    }

    /// A chord's label in this map's style.
    pub fn chord_label(&self, c: Chord) -> String {
        c.label(self.glyphs)
    }

    /// The same keys with another label style.
    pub fn with_glyphs(self, glyphs: Glyphs) -> Keymap {
        Keymap { glyphs, ..self }
    }

    pub fn mouse_mods(&self) -> Modifiers {
        self.mouse
    }

    /// `Ctrl` / `⌘`: for "… click" and "… + wheel" in Settings.
    pub fn mouse_label(&self) -> String {
        mods_label(self.mouse, self.glyphs)
    }

    /// The press belongs to the app in a terminal even when no action takes it.
    pub fn reserved(&self, m: Modifiers) -> bool {
        self.reserved.iter().any(|r| m.contains(*r))
    }

    pub fn chords(&self, a: Action) -> &[Chord] {
        &self.chords[a as usize]
    }

    /// Replaces the action's chords (an override from the config or the editor).
    pub fn set(&mut self, a: Action, chords: Vec<Chord>) {
        self.chords[a as usize] = chords;
    }

    /// Every pair of chords one press would match in a shared context. The table tests keep
    /// the presets free of them; the editor refuses one and a config loader drops it.
    pub fn conflicts(&self) -> Vec<Conflict> {
        let bound: Vec<(Action, Chord)> = ALL
            .iter()
            .zip(&self.chords)
            .flat_map(|(a, cs)| cs.iter().map(move |c| (*a, *c)))
            .collect();
        let mut out = Vec::new();
        for (i, &(a, x)) in bound.iter().enumerate() {
            for &(b, y) in &bound[i + 1..] {
                if a == b || !x.overlaps(y) {
                    continue;
                }
                // overlapping chords agree on Ctrl, Alt and Cmd: both or neither fire in a terminal
                let shared = a.ctxs().iter().find(|c| {
                    b.ctxs().contains(c) && (**c != Ctx::Terminal || x.leaves_agent_keys())
                });
                if let Some(&ctx) = shared {
                    out.push(Conflict {
                        a,
                        b,
                        chord: x,
                        ctx,
                    });
                }
            }
        }
        out
    }

    /// The label of an action's first chord, for hints; "" when it has none.
    pub fn label(&self, a: Action) -> String {
        self.chords(a)
            .first()
            .map_or(String::new(), |c| c.label(self.glyphs))
    }

    /// One label for a pair like previous / next: `Alt ↑↓` when the modifiers agree.
    pub fn pair_label(&self, a: Action, b: Action) -> String {
        match (self.chords(a).first(), self.chords(b).first()) {
            (Some(x), Some(y)) if x.mods == y.mods => {
                format!("{}{}", x.label(self.glyphs), y.key_label(self.glyphs))
            }
            _ => [self.label(a), self.label(b)].join(" / "),
        }
    }

    /// Every chord of the action, for the Settings list: `Ctrl Tab · Ctrl PgDn`.
    pub fn labels(&self, a: Action) -> String {
        let all: Vec<String> = self
            .chords(a)
            .iter()
            .map(|c| c.label(self.glyphs))
            .collect();
        all.join(" · ")
    }

    /// The `?` sheet: the B4 groups in table order with their (key, what) rows.
    pub fn sheet(&self) -> Vec<(&'static str, Vec<(String, &'static str)>)> {
        use Group::*;
        [Nav, Selected, Peek, Pr, App]
            .into_iter()
            .map(|g| {
                let rows = ALL.iter().filter(|a| a.group() == g);
                (
                    g.title(),
                    rows.map(|a| (self.label(*a), a.what())).collect(),
                )
            })
            .collect()
    }

    /// The modifiers held for `SessionByNumber`: the rail shows the numbers.
    pub fn digit_mods(&self) -> Option<Modifiers> {
        self.chords(SessionByNumber).first().map(|c| c.mods)
    }

    /// True if the press is one of the action's chords, wherever it listens.
    pub fn is(&self, a: Action, key: &Key, typed: &Key, m: Modifiers) -> bool {
        self.chords(a)
            .iter()
            .any(|c| c.matches(key, typed, m).is_some())
    }

    /// The action for a key press.
    pub fn hit(&self, key: &Key, typed: &Key, m: Modifiers, ctx: Ctx) -> Option<Hit> {
        self.hits(key, typed, m, ctx).next()
    }

    /// Every action this key press matches; the table tests check there is at most one.
    pub(super) fn hits<'a>(
        &'a self,
        key: &'a Key,
        typed: &'a Key,
        m: Modifiers,
        ctx: Ctx,
    ) -> impl Iterator<Item = Hit> + 'a {
        ALL.iter()
            .zip(&self.chords)
            .filter(move |(a, _)| a.ctxs().contains(&ctx))
            .flat_map(move |(a, chords)| {
                chords.iter().filter_map(move |c| {
                    if ctx == Ctx::Terminal && !c.leaves_agent_keys() {
                        return None;
                    }
                    let n = c.matches(key, typed, m)?;
                    Some(Hit { action: *a, n })
                })
            })
    }
}
