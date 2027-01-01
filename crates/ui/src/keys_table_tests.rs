use super::*;
use iced::keyboard::key::{Code, Named, Physical};
use iced::keyboard::{Key, Modifiers};
use Action::*;

const CTXS: [Ctx; 5] = [InTerm, InScreen, InQueue, InPeek, InPr];

/// The Linux keys with Linux labels, whatever OS runs the tests.
fn linux() -> Keymap {
    Keymap::linux().with_glyphs(Glyphs::Words)
}

fn ch(s: &str) -> Key {
    Key::Character(s.into())
}

fn at(key: Key, m: Modifiers, ctx: Ctx) -> Option<Hit> {
    linux().hit(&key, &key, m, ctx)
}

/// Every key and modifier combination worth probing.
fn probes() -> Vec<(Key, Modifiers)> {
    let mut keys: Vec<Key> = "abcdefghijklmnopqrstuvwxyz0123456789?,./=-+"
        .chars()
        .map(|c| ch(&c.to_string()))
        .collect();
    for n in NAMED {
        keys.push(Key::Named(n.1));
    }
    let mods = [
        Modifiers::empty(),
        Modifiers::CTRL,
        Modifiers::ALT,
        Modifiers::SHIFT,
        Modifiers::LOGO,
        Modifiers::CTRL | Modifiers::SHIFT,
        Modifiers::CTRL | Modifiers::ALT,
        Modifiers::ALT | Modifiers::SHIFT,
        Modifiers::LOGO | Modifiers::SHIFT,
    ];
    keys.into_iter()
        .flat_map(|k| mods.map(|m| (k.clone(), m)))
        .collect()
}

fn presets() -> [(&'static str, Keymap); 2] {
    [("linux", linux()), ("macos", Keymap::macos())]
}

#[test]
fn all_follows_the_enum_and_ids_are_unique() {
    for (i, a) in ALL.iter().enumerate() {
        assert_eq!(*a as usize, i, "{a:?}");
        let id = a.id();
        assert!(
            id.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
            "{id}"
        );
        assert_eq!(ALL.iter().filter(|b| b.id() == id).count(), 1, "{id}");
    }
}

#[test]
fn presets_have_no_conflicts() {
    for (name, k) in presets() {
        assert_eq!(k.conflicts(), [], "{name}");
    }
}

#[test]
fn conflicts_are_found() {
    let one = |a: Action, s: &str| {
        let mut k = linux();
        k.set(a, vec![Chord::parse(s).unwrap()]);
        k.conflicts()
    };
    let c = one(NewTerminal, "Ctrl+P");
    assert_eq!(c.len(), 1);
    assert_eq!((c[0].a, c[0].b), (NewTerminal, Search));
    // a digit chord covers every digit
    let c = one(NewTerminal, "Ctrl+5");
    assert_eq!((c[0].a, c[0].b), (SessionByNumber, NewTerminal));
    // Shift does not tell symbols apart
    let c = one(NewTerminal, "Shift+?");
    assert_eq!(
        (c[0].a, c[0].b, c[0].ctx),
        (NewTerminal, KeySheet, InScreen)
    );
    // Alt Up is a session step on screens and a pane move in the terminal: no overlap
    assert_eq!(one(SessionPrev, "Alt+Up"), []);
    // a plain chord never fires in the terminal, so it cannot clash there
    let c = one(Copy, "M");
    assert_eq!(c, []);
}

/// The structural check agrees with the presses it stands for.
#[test]
fn a_found_conflict_is_two_hits() {
    let mut k = linux();
    k.set(NewTerminal, vec![Chord::parse("Ctrl+P").unwrap()]);
    let p = ch("p");
    assert_eq!(k.hits(&p, &p, Modifiers::CTRL, InScreen).count(), 2);
}

#[test]
fn macos_moves_the_app_to_cmd() {
    let k = Keymap::macos();
    let cmd = |s: &str| Chord::parse(s).unwrap();
    assert_eq!(k.chords(NewTerminal), [cmd("Cmd+T")]);
    assert_eq!(k.chords(SessionByNumber), [cmd("Cmd+Digit")]);
    assert_eq!(k.chords(Copy), [cmd("Cmd+C")]);
    assert_eq!(k.chords(FocusUp), [cmd("Cmd+Alt+Up")]);
    // Ctrl stays the agent's, but for the tab keys every Mac app shares
    for a in ALL {
        let ctrl = k
            .chords(*a)
            .iter()
            .any(|c| c.mods.contains(Modifiers::CTRL));
        assert_eq!(ctrl, matches!(a, TabNext | TabPrev), "{a:?}");
    }
}

#[test]
fn every_preset_chord_parses_and_roundtrips() {
    for a in ALL {
        for s in a.linux() {
            let c = Chord::parse(s).unwrap();
            assert_eq!(Chord::parse(&c.to_config()), Ok(c), "{s}");
        }
    }
}

/// Every `NAMED` key parses, round-trips its config form and comes back from a press.
#[test]
fn every_named_key_roundtrips() {
    for (name, n, _) in NAMED {
        let c = Chord::parse(&format!("Ctrl+{name}")).unwrap();
        assert_eq!(Chord::parse(&c.to_config()), Ok(c), "{name}");
        let key = Key::Named(*n);
        assert_eq!(
            Chord::from_press(&key, &key, None, Modifiers::CTRL),
            Ok(Some(c)),
            "{name}"
        );
    }
    let del = Chord::parse("Ctrl+Delete").unwrap();
    assert_eq!(del.label(Glyphs::Words), "Ctrl Del");
    assert_eq!(del.label(Glyphs::Mac), "⌃⌦");
}

/// A function key fires in the terminal only with Ctrl, Alt or Cmd; plain, it is the
/// agent's and the editor warns.
#[test]
fn function_keys_in_the_terminal() {
    let mut k = Keymap::linux();
    let f5 = Key::Named(Named::F5);
    k.set(NewTerminal, vec![Chord::parse("Ctrl+F5").unwrap()]);
    let hit = k.hit(&f5, &f5, Modifiers::CTRL, Ctx::Terminal);
    assert_eq!(hit.map(|h| h.action), Some(NewTerminal));
    let plain = Chord::parse("F5").unwrap();
    k.set(NewTerminal, vec![plain]);
    assert_eq!(k.hit(&f5, &f5, Modifiers::empty(), Ctx::Terminal), None);
    assert!(k
        .warnings(NewTerminal, plain)
        .iter()
        .any(|w| w.contains("never fires in a terminal")));
}

/// Every preset chord of both presets comes back from a press of its keys.
#[test]
fn from_press_rebuilds_every_preset_chord() {
    for (name, k) in presets() {
        for a in ALL {
            for &c in k.chords(*a) {
                let key = match c.key {
                    KeyName::Char(c) => ch(&c.to_string()),
                    KeyName::Named(n) => Key::Named(n),
                    KeyName::Digit => ch("5"),
                };
                let got = Chord::from_press(&key, &key, None, c.mods)
                    .unwrap()
                    .unwrap();
                let want = match c.key {
                    KeyName::Digit => Chord {
                        key: KeyName::Char('5'),
                        ..c
                    },
                    _ => c,
                };
                assert_eq!(got, want, "{name} {a:?}");
                assert_eq!(Chord::parse(&got.to_config()), Ok(got));
            }
        }
    }
}

#[test]
fn from_press_forms() {
    let ctrl = Modifiers::CTRL;
    // a Russian layout: the T key's US letter
    let t = Key::Character("т".into());
    let latin = latin_key(&t, Physical::Code(Code::KeyT));
    assert_eq!(
        Chord::from_press(&t, &t, latin.as_ref(), ctrl),
        Ok(Some(Chord::parse("Ctrl+T").unwrap()))
    );
    // a modifier alone keeps the capture waiting; a key outside NAMED is refused
    assert_eq!(
        Chord::from_press(
            &Key::Named(Named::Control),
            &Key::Named(Named::Control),
            None,
            ctrl
        ),
        Ok(None)
    );
    let f13 = Key::Named(Named::F13);
    assert!(Chord::from_press(&f13, &f13, None, Modifiers::empty()).is_err());
    // Shift / gives ? without Shift, as the preset writes it
    let got = Chord::from_press(&ch("/"), &ch("?"), None, Modifiers::SHIFT);
    assert_eq!(got, Ok(Some(Chord::parse("?").unwrap())));
    assert!(SessionByNumber.takes_digit() && PickAnswer.takes_digit());
    assert!(!NewTerminal.takes_digit());
}

#[test]
fn editor_warnings() {
    let k = linux();
    let c = |s: &str| Chord::parse(s).unwrap();
    let has = |a: Action, s: &str, what: &str| k.warnings(a, c(s)).iter().any(|w| w.contains(what));
    // K4: a Ctrl chord in the terminal takes the key from the agent; Ctrl Shift is the app's
    assert!(has(
        NewTerminal,
        "Ctrl+R",
        "the agent will not get Ctrl R (one of its"
    ));
    assert!(k.warnings(NewTerminal, c("Ctrl+Shift+R")).is_empty());
    assert!(has(Copy, "M", "never fires in a terminal"));
    assert!(has(Search, "Ctrl+Shift+O", "the letter O"));
    // an action off the terminal: no K4
    assert!(k.warnings(Merge, c("Ctrl+R")).is_empty());
}

#[test]
fn parse_forms() {
    let c = |m, key| Ok(Chord { mods: m, key });
    let cs = Modifiers::CTRL | Modifiers::SHIFT;
    assert_eq!(Chord::parse("Ctrl+Shift+J"), c(cs, KeyName::Char('j')));
    assert_eq!(Chord::parse("ctrl+shift+j"), c(cs, KeyName::Char('j')));
    assert_eq!(
        Chord::parse("Cmd+T"),
        c(Modifiers::LOGO, KeyName::Char('t'))
    );
    assert_eq!(
        Chord::parse("Ctrl++"),
        c(Modifiers::CTRL, KeyName::Char('+'))
    );
    assert_eq!(
        Chord::parse("Alt+PageUp"),
        c(Modifiers::ALT, KeyName::Named(Named::PageUp))
    );
    assert_eq!(Chord::parse("?"), c(Modifiers::empty(), KeyName::Char('?')));
    assert!(Chord::parse("Hyper+T").is_err());
    assert!(Chord::parse("Ctrl+Banana").is_err());
    assert!(Chord::parse("").is_err());
}

#[test]
fn labels_keep_the_b4_look() {
    let k = linux();
    assert_eq!(k.label(NextNeedsMe), "Ctrl ⇧ J");
    assert_eq!(k.label(SessionByNumber), "Ctrl 1–9");
    assert_eq!(k.label(KeySheet), "?");
    assert_eq!(k.label(OpenSettings), "Ctrl ,");
    assert_eq!(k.pair_label(SessionPrev, SessionNext), "Alt ↑↓");
    assert_eq!(k.labels(TabNext), "Ctrl Tab · Ctrl PgDn");
}

fn cfg(preset: &str, bind: &[(&str, &[&str])]) -> KeysConfig {
    KeysConfig {
        preset: preset.into(),
        bind: bind
            .iter()
            .map(|(id, c)| (id.to_string(), c.iter().map(|s| s.to_string()).collect()))
            .collect(),
        ..Default::default()
    }
}

#[test]
fn config_overrides_the_preset() {
    let (k, w) = Keymap::from_config(&KeysConfig::default());
    assert_eq!((k, w), (Keymap::default(), vec![]));
    let (k, w) = Keymap::from_config(&cfg(
        "linux",
        &[
            ("new_terminal", &["Ctrl+G", "Ctrl+Shift+T"]),
            ("key_sheet", &[]),
        ],
    ));
    assert_eq!(w, Vec::<String>::new());
    let p = |s| Chord::parse(s).unwrap();
    assert_eq!(k.chords(NewTerminal), [p("Ctrl+G"), p("Ctrl+Shift+T")]);
    assert_eq!(k.chords(KeySheet), []);
    assert_eq!(k.chords(Search), Keymap::linux().chords(Search));
    let (k, _) = Keymap::from_config(&cfg("macos", &[]));
    assert_eq!(k.chords(NewTerminal), [p("Cmd+T")]);
}

#[test]
fn a_bad_entry_is_skipped_with_a_warning() {
    let (k, w) = Keymap::from_config(&cfg(
        "beos",
        &[
            ("teleport", &["Ctrl+X"]),
            ("search", &["Ctrl+Banana"]),
            ("toggle_rail", &["Ctrl+Shift+B"]),
        ],
    ));
    assert_eq!(w.len(), 3, "{w:?}");
    assert!(w[0].contains("beos") && w[1].contains("Banana") && w[2].contains("teleport"));
    // the good entry still applies, the bad one keeps the preset
    let p = |s| Chord::parse(s).unwrap();
    assert_eq!(k.chords(ToggleRail), [p("Ctrl+Shift+B")]);
    assert_eq!(k.chords(Search), Keymap::default().chords(Search));
}

#[test]
fn a_clashing_override_keeps_the_preset() {
    let (k, w) = Keymap::from_config(&cfg("linux", &[("new_terminal", &["Ctrl+P"])]));
    assert_eq!(k.chords(NewTerminal), Keymap::linux().chords(NewTerminal));
    assert_eq!(w.len(), 1);
    assert!(
        w[0].starts_with("new_terminal:") && w[0].contains("search"),
        "{w:?}"
    );
    // two overrides on one chord: the later in the table gives way
    let (k, w) = Keymap::from_config(&cfg(
        "linux",
        &[("new_terminal", &["Ctrl+G"]), ("toggle_rail", &["Ctrl+G"])],
    ));
    assert_eq!(k.chords(NewTerminal), [Chord::parse("Ctrl+G").unwrap()]);
    assert_eq!(k.chords(ToggleRail), Keymap::linux().chords(ToggleRail));
    assert_eq!(w.len(), 1);
    assert_eq!(k.conflicts(), []);
}

#[test]
fn swapping_two_keys_works() {
    let (k, w) = Keymap::from_config(&cfg(
        "linux",
        &[("new_terminal", &["Ctrl+P"]), ("search", &["Ctrl+T"])],
    ));
    assert_eq!(w, Vec::<String>::new());
    assert_eq!(k.chords(NewTerminal), [Chord::parse("Ctrl+P").unwrap()]);
    assert_eq!(k.chords(Search), [Chord::parse("Ctrl+T").unwrap()]);
}

#[test]
fn config_json_shape() {
    let c = cfg("macos", &[("new_terminal", &["Cmd+N"])]);
    let json = serde_json::to_string(&c).unwrap();
    assert_eq!(
        json,
        r#"{"preset":"macos","bind":{"new_terminal":["Cmd+N"]}}"#
    );
    assert_eq!(serde_json::from_str::<KeysConfig>(&json).unwrap(), c);
    assert_eq!(serde_json::to_string(&KeysConfig::default()).unwrap(), "{}");
}

#[test]
fn mouse_modifier_from_config() {
    let mouse = |m: &str| {
        let c = KeysConfig {
            mouse: m.into(),
            ..cfg("linux", &[])
        };
        Keymap::from_config(&c)
    };
    let (k, w) = mouse("Alt");
    assert!(w.is_empty(), "{w:?}");
    assert_eq!(k.mouse_mods(), Modifiers::ALT);
    assert_eq!(k.clone().with_glyphs(Glyphs::Words).mouse_label(), "Alt");
    assert_eq!(k.with_glyphs(Glyphs::Mac).mouse_label(), "⌥");
    let (k, w) = mouse("");
    assert!(w.is_empty());
    assert_eq!(k.mouse_mods(), Modifiers::CTRL);
    for bad in ["Hyper", "+"] {
        let (k, w) = mouse(bad);
        assert_eq!(k.mouse_mods(), Modifiers::CTRL, "{bad}");
        assert_eq!(w.len(), 1, "{bad}: {w:?}");
    }
    let (k, w) = mouse("Ctrl+Shift");
    assert_eq!(k.mouse_mods(), Modifiers::CTRL | Modifiers::SHIFT);
    assert!(w[0].contains("Shift drag"), "{w:?}");
}

#[test]
fn mac_labels_use_symbols() {
    let k = Keymap::macos().with_glyphs(Glyphs::Mac);
    assert_eq!(k.label(NewTerminal), "⌘T");
    assert_eq!(k.label(NextNeedsMe), "⇧⌘J");
    assert_eq!(k.label(FocusUp), "⌥⌘↑");
    assert_eq!(k.labels(TabNext), "⇧⌘] · ⌃Tab");
    assert_eq!(k.pair_label(SessionPrev, SessionNext), "⌥↑↓");
    assert_eq!(k.label(KeySheet), "?");
    assert_eq!(k.mouse_label(), "⌘");
    assert_eq!(linux().mouse_label(), "Ctrl");
}

/// The agent keeps Ctrl on a Mac; on Linux Ctrl Shift is the app's. Cmd / Super never
/// reaches the agent.
#[test]
fn reserved_modifiers() {
    let (l, m) = (linux(), Keymap::macos());
    let cs = Modifiers::CTRL | Modifiers::SHIFT;
    assert!(l.reserved(cs) && !m.reserved(cs));
    assert!(!l.reserved(Modifiers::CTRL) && !m.reserved(Modifiers::CTRL));
    assert!(l.reserved(Modifiers::LOGO) && m.reserved(Modifiers::LOGO | Modifiers::SHIFT));
}

#[test]
fn every_action_has_a_chord_and_a_context() {
    for a in ALL {
        assert!(!a.linux().is_empty(), "{a:?}");
        assert!(!a.ctxs().is_empty(), "{a:?}");
    }
}

#[test]
fn every_chord_matches_some_key() {
    let k = linux();
    for a in ALL {
        for &ctx in a.ctxs() {
            let found = probes()
                .into_iter()
                .any(|(key, m)| k.hit(&key, &key, m, ctx).map(|h| h.action) == Some(*a));
            assert!(found, "{a:?} in {ctx:?}");
        }
    }
}

#[test]
fn no_key_does_two_things_in_one_context() {
    for (name, k) in presets() {
        for ctx in CTXS {
            for (key, m) in probes() {
                let rows: Vec<_> = k.hits(&key, &key, m, ctx).collect();
                assert!(
                    rows.len() <= 1,
                    "{name}: {key:?} {m:?} in {ctx:?}: {rows:?}"
                );
            }
        }
    }
}

#[test]
fn letter_o_is_never_bound() {
    for (k, m) in probes() {
        if k == ch("o") {
            for ctx in CTXS {
                assert_eq!(at(k.clone(), m, ctx), None);
            }
        }
    }
}

#[test]
fn sheet_lists_the_b4_groups() {
    let s = linux().sheet();
    assert_eq!(s.len(), 5);
    assert!(s.iter().all(|(_, rows)| !rows.is_empty()));
    assert_eq!(s[0].0, "Navigate");
    assert_eq!(s[4].1.last(), Some(&("?".to_string(), "this list")));
}

#[test]
fn remapped_keys() {
    let h = |action, n| Some(Hit { action, n });
    let c = Modifiers::CTRL;
    let cs = Modifiers::CTRL | Modifiers::SHIFT;
    assert_eq!(at(ch("t"), c, InScreen), h(NewTerminal, 0));
    assert_eq!(at(ch("t"), c, InTerm), h(NewTerminal, 0));
    assert_eq!(at(ch("i"), c, InTerm), h(ToggleInspector, 0));
    assert_eq!(at(ch("p"), c, InScreen), h(Search, 0));
    assert_eq!(at(ch("0"), c, InScreen), h(ZoomReset, 0));
    assert_eq!(at(ch("9"), c, InScreen), h(SessionByNumber, 9));
    assert_eq!(at(ch("="), c, InTerm), h(ZoomIn, 0));
    assert_eq!(at(ch("+"), c, InTerm), h(ZoomIn, 0));
    assert_eq!(at(ch("-"), c, InTerm), h(ZoomOut, 0));
    assert_eq!(
        linux().hit(&ch("="), &ch("+"), cs, InTerm),
        h(WindowZoomIn, 0)
    );
    assert_eq!(
        linux().hit(&ch("-"), &ch("_"), cs, InTerm),
        h(WindowZoomOut, 0)
    );
    assert_eq!(
        linux().hit(&ch("0"), &ch(")"), cs, InTerm),
        h(WindowZoomReset, 0)
    );
    assert_eq!(at(ch("J"), cs, InTerm), h(NextNeedsMe, 0));
    for ctx in CTXS {
        assert_eq!(at(ch("Q"), cs, ctx), h(Queue, 0));
        assert_eq!(at(ch("P"), cs, ctx), h(SessionPrs, 0));
    }
    // a focused PR row or peek owns Enter
    let enter = || Key::Named(Named::Enter);
    assert_eq!(at(enter(), Modifiers::empty(), InPr), h(OpenPr, 0));
    assert_eq!(at(enter(), Modifiers::empty(), InPeek), h(SendReply, 0));
    // elsewhere Enter opens the selected session's terminal; in the terminal it is the agent's
    assert_eq!(
        at(enter(), Modifiers::empty(), InScreen),
        h(OpenTerminal, 0)
    );
    assert_eq!(at(enter(), Modifiers::empty(), InQueue), h(OpenTerminal, 0));
    assert_eq!(at(enter(), Modifiers::empty(), InTerm), None);
    // Esc still closes peek
    let esc = Key::Named(Named::Escape);
    assert_eq!(at(esc, Modifiers::empty(), InPeek), h(Close, 0));
    assert_eq!(at(ch("2"), Modifiers::empty(), InPeek), h(PickAnswer, 2));
    // `?` comes with Shift
    let k = linux();
    assert_eq!(
        k.hit(&ch("/"), &ch("?"), Modifiers::SHIFT, InScreen),
        h(KeySheet, 0)
    );
    // the old hotkeys: panes and tabs
    assert_eq!(at(ch("D"), cs, InTerm), h(SplitRight, 0));
    assert_eq!(at(ch("D"), cs, InScreen), None);
    let tab = || Key::Named(Named::Tab);
    assert_eq!(at(tab(), c, InScreen), h(TabNext, 0));
    assert_eq!(at(tab(), cs, InTerm), h(TabPrev, 0));
    assert_eq!(at(tab(), c, InPeek), None);
    assert_eq!(at(ch(","), c, InPr), h(OpenSettings, 0));
}

#[test]
fn terminal_keeps_agent_keys() {
    let alt = Modifiers::ALT;
    let up = || Key::Named(Named::ArrowUp);
    // Alt ↑↓ moves pane focus in the terminal, steps sessions elsewhere
    assert_eq!(
        at(up(), alt, InTerm),
        Some(Hit {
            action: FocusUp,
            n: 0
        })
    );
    assert_eq!(
        at(up(), alt, InScreen),
        Some(Hit {
            action: SessionPrev,
            n: 0
        })
    );
    for k in [ch("c"), ch("j")] {
        assert_eq!(at(k, Modifiers::CTRL, InTerm), None);
    }
    for k in [Key::Named(Named::Space), Key::Named(Named::Escape), ch("?")] {
        assert_eq!(at(k, Modifiers::empty(), InTerm), None);
    }
}

/// A rebound action without Ctrl, Alt or Cmd never takes a key from the agent.
#[test]
fn a_plain_chord_never_fires_in_the_terminal() {
    let mut k = linux();
    k.set(NewTerminal, vec![Chord::parse("T").unwrap()]);
    assert_eq!(k.hit(&ch("t"), &ch("t"), Modifiers::empty(), InTerm), None);
    assert_eq!(
        k.hit(&ch("t"), &ch("t"), Modifiers::empty(), InScreen),
        Some(Hit {
            action: NewTerminal,
            n: 0
        })
    );
}

#[test]
fn latin_key_only_for_non_latin_presses() {
    let t = Physical::Code(Code::KeyT);
    assert_eq!(latin_key(&ch("т"), t), Some(ch("t")));
    assert_eq!(latin_key(&ch("Т"), t), Some(ch("t")));
    assert_eq!(
        latin_key(&ch("б"), Physical::Code(Code::Comma)),
        Some(ch(","))
    );
    // a Latin layout keeps its letters: Dvorak's T key is not ours to rename
    assert_eq!(latin_key(&ch("y"), t), None);
    assert_eq!(
        latin_key(&Key::Named(Named::Enter), Physical::Code(Code::Enter)),
        None
    );
    assert_eq!(latin_key(&ch("ё"), Physical::Code(Code::F1)), None);
}

/// Super is a modifier like the others: Super T is not Ctrl T.
#[test]
fn modifiers_match_exactly() {
    let ct = Modifiers::CTRL | Modifiers::LOGO;
    assert_eq!(at(ch("t"), ct, InScreen), None);
    assert_eq!(
        at(ch("t"), Modifiers::CTRL | Modifiers::ALT, InScreen),
        None
    );
}

#[test]
fn close_pane_uses_ctrl_w_and_cmd_w() {
    let cmd_w = Chord::parse("Cmd+W").unwrap();
    assert_eq!(Keymap::macos().chords(ClosePane), [cmd_w]);
    assert_eq!(
        linux().hit(&ch("w"), &ch("w"), Modifiers::CTRL, InTerm),
        Some(Hit {
            action: ClosePane,
            n: 0
        })
    );
    assert_eq!(
        linux().hit(
            &ch("w"),
            &ch("w"),
            Modifiers::CTRL | Modifiers::SHIFT,
            InTerm
        ),
        Some(Hit {
            action: ClosePane,
            n: 0
        })
    );
    assert_eq!(
        Keymap::macos().hit(&ch("w"), &ch("w"), Modifiers::LOGO, InTerm),
        Some(Hit {
            action: ClosePane,
            n: 0
        })
    );
    // Ctrl+W stays the agent's on macOS
    assert_eq!(
        Keymap::macos().hit(&ch("w"), &ch("w"), Modifiers::CTRL, InTerm),
        None
    );
}

#[test]
fn close_session_defaults_and_config_override() {
    let p = |s: &str| Chord::parse(s).unwrap();
    let linux_map = linux();
    let mac_map = Keymap::macos().with_glyphs(Glyphs::Mac);

    assert_eq!(linux_map.chords(CloseSession), [p("Ctrl+Alt+W")]);
    assert_eq!(
        linux_map.chords(ClosePane),
        [p("Ctrl+W"), p("Ctrl+Shift+W")]
    );
    assert_eq!(mac_map.chords(CloseSession), [p("Cmd+Shift+W")]);
    assert_eq!(mac_map.label(CloseSession), "⇧⌘W");
    assert_eq!(mac_map.chords(ClosePane), [p("Cmd+W")]);
    assert_eq!(linux_map.conflicts(), []);
    assert_eq!(mac_map.conflicts(), []);

    let (rebound, warnings) =
        Keymap::from_config(&cfg("macos", &[("close_session", &["Cmd+Alt+W"])]));
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(rebound.chords(CloseSession), [p("Cmd+Alt+W")]);

    let (unbound, warnings) = Keymap::from_config(&cfg("linux", &[("close_session", &[])]));
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(unbound.chords(CloseSession), []);
}
