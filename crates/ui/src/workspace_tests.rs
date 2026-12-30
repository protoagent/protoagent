use super::*;

fn tabs(ws: &Workspace) -> Vec<Vec<&str>> {
    let g = ws.area(Win::Main).expect("a group is open");
    let mut v: Vec<(Pane, Vec<&str>)> = (g.grid.iter())
        .map(|(p, grp)| (*p, grp.tabs.iter().map(|k| k.id.as_str()).collect()))
        .collect();
    v.sort_by_key(|(p, _)| format!("{p:?}"));
    v.into_iter().map(|(_, t)| t).collect()
}

/// Dropped tabs: centre joins a group, an edge makes a group on that side, a lone tab
/// beside itself stays, and the group it left closes when empty.
#[test]
fn groups_take_dropped_tabs() {
    let p = ProjectKey::local("/p");
    let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
    let mut ws = Workspace::default();
    ws.open(&p, &a, None);
    ws.open(&p, &b, None);
    let left = ws.locate(&a).expect("a is open").0;
    // b to the left edge of its own group: a new group left of it
    assert!(!ws.place(&p, &b, left, Zone::Left));
    assert_eq!(tabs(&ws).concat(), ["a", "b"]);
    let g = ws.area(Win::Main).expect("groups");
    let (bp, _) = ws.locate(&b).expect("b is open");
    assert!(matches!(g.grid.layout(), pane_grid::Node::Split { a, .. }
        if matches!(**a, pane_grid::Node::Pane(x) if x == bp.pane)));
    assert_eq!(ws.focused_key(), Some(&b));
    // the lone b beside itself: nothing moves
    assert!(!ws.place(&p, &b, bp, Zone::Bottom));
    assert_eq!(ws.area(Win::Main).expect("groups").grid.len(), 2);
    // b into a's group: its own group closes
    ws.place(&p, &b, left, Zone::Center);
    assert_eq!(tabs(&ws), [vec!["a", "b"]]);
    assert_eq!(ws.focused_key(), Some(&b));
    // a session not open yet: a new terminal on the right edge
    assert!(ws.place(&p, &c, left, Zone::Right));
    assert_eq!(ws.focused_key(), Some(&c));
    assert_eq!(ws.area(Win::Main).expect("groups").grid.len(), 2);
}

/// A group moves to another window with its terminals; sessions there are found, focused
/// and saved; closing that window gives its tabs back to the main one.
#[test]
fn groups_move_between_windows() {
    let p = ProjectKey::local("/p");
    let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
    let mut ws = Workspace::default();
    ws.open(&p, &a, None);
    ws.open(&p, &b, Some(Axis::Vertical));
    ws.open(&p, &c, None);
    let (at, _) = ws.locate(&b).expect("b is open");
    let os = Win::Os(iced::window::Id::unique());
    let grp = ws.take_group(at).expect("b's group");
    ws.adopt(os, grp);
    assert_eq!(ws.panes_in(Win::Main).len(), 1);
    assert_eq!(ws.locate(&c).map(|(at, _)| at.win), Some(os));
    assert_eq!(ws.focused_key(), Some(&c), "the moved group has the focus");
    assert_eq!(ws.terms.len(), 3, "terminals kept");
    ws.focus_window(Win::Main);
    assert_eq!(ws.focused_key(), Some(&a));
    assert_eq!(ws.save().len(), 2, "a tab entry per window");
    assert_eq!(ws.all_panes().len(), 2);
    // saved and restored: the window's groups get a window of their own again
    let saved = ws.save();
    assert_eq!(
        saved.iter().map(|t| t.window).collect::<Vec<_>>(),
        [false, true]
    );
    let mut back = Workspace::default();
    let again = Win::Os(iced::window::Id::unique());
    back.restore(&saved, 0, |_, _, _| true, || again);
    assert_eq!(back.locate(&b).map(|(at, _)| at.win), Some(again));
    assert_eq!(back.locate(&a).map(|(at, _)| at.win), Some(Win::Main));
    ws.merge_into_main(os);
    assert_eq!(ws.area(os).map(|_| ()), None);
    let main = ws.area(Win::Main).expect("main");
    let tabs: Vec<&str> = (main.grid.iter())
        .flat_map(|(_, g)| g.tabs.iter().map(|k| k.id.as_str()))
        .collect();
    assert_eq!(tabs, ["a", "b", "c"]);
    // the last tab of a window closes its groups; the focus goes back to main
    let grp = ws.take_group(ws.focus_at().expect("focus")).expect("group");
    ws.adopt(os, grp);
    assert!(ws.area(Win::Main).is_none() && ws.win == os);
    ws.open(&p, &a, None);
    assert_eq!(ws.win, os, "opening goes to the focused window");
}

/// Presets rebuild the grid around the same terminals; a tab moves between groups and into
/// a new one; even sizes share by group count.
#[test]
fn layout_commands() {
    use crate::arrange::{Cmd, Preset};
    let p = ProjectKey::local("/p");
    let [a, b, c, d] = ["a", "b", "c", "d"].map(SessionKey::local);
    let mut ws = Workspace::default();
    for k in [&a, &b, &c, &d] {
        ws.open(&p, k, None);
    }
    ws.run(Cmd::Arrange(Preset::Grid));
    assert_eq!(ws.panes().len(), 4);
    assert_eq!(ws.focused_key(), Some(&d), "the focused session stays");
    assert_eq!(ws.terms.len(), 4, "terminals kept");
    ws.run(Cmd::Arrange(Preset::Single));
    assert_eq!(tabs(&ws).concat().len(), 4);
    ws.run(Cmd::MoveTab(1));
    assert_eq!(ws.panes().len(), 2, "past the last group: a new one");
    ws.run(Cmd::Focus(0));
    let first = ws.focused_key().cloned().expect("focused");
    ws.run(Cmd::MoveTab(1));
    assert_eq!(
        ws.locate(&first).map(|(p, _)| p),
        ws.panes().get(1).copied()
    );
    ws.run(Cmd::Arrange(Preset::Columns(3)));
    ws.run(Cmd::EvenSizes);
    let g = ws.area(Win::Main).expect("groups");
    let pane_grid::Node::Split { ratio, .. } = g.grid.layout() else {
        panic!("a split");
    };
    assert!((ratio - 1.0 / 3.0).abs() < 1e-3);
}

/// A tab dropped on the strip lands before the tab under it; on its own place nothing moves
/// and a preview stays one.
#[test]
fn tabs_reorder() {
    let p = ProjectKey::local("/p");
    let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
    let mut ws = Workspace::default();
    for k in [&a, &b] {
        ws.open(&p, k, None);
    }
    ws.preview(&p, &c);
    let (pane, _) = ws.locate(&a).expect("a is open");
    ws.place(&p, &c, pane, Zone::Tab(2));
    assert!(ws.is_preview(&c), "dropped on itself: still a preview");
    ws.place(&p, &c, pane, Zone::Tab(0));
    assert_eq!(tabs(&ws), [vec!["c", "a", "b"]]);
    assert!(!ws.is_preview(&c), "a moved tab is kept");
    ws.place(&p, &c, pane, Zone::Tab(3));
    assert_eq!(tabs(&ws), [vec!["a", "b", "c"]]);
    ws.place(&p, &a, pane, Zone::Tab(2));
    assert_eq!(tabs(&ws), [vec!["b", "a", "c"]]);
    assert_eq!(ws.focused_key(), Some(&a));
}

#[test]
fn reorder_tab_and_restore_preview() {
    let p = ProjectKey::local("/p");
    let [a, b, c, d] = ["a", "b", "c", "d"].map(SessionKey::local);
    let mut ws = Workspace::default();
    for k in [&a, &b] {
        ws.open(&p, k, None);
    }
    ws.preview(&p, &c);
    let (pane, _) = ws.locate(&a).expect("a is open");
    // No-op guards
    assert!(!ws.reorder_tab(pane, 0, 0));
    assert!(!ws.reorder_tab(pane, 0, 10));
    assert!(!ws.reorder_tab(pane, 10, 0));
    // Move `a` right to index 2: c stays preview
    assert!(ws.reorder_tab(pane, 0, 2));
    assert_eq!(tabs(&ws), [vec!["b", "c", "a"]]);
    assert_eq!(ws.focused_key(), Some(&a));
    assert!(ws.is_preview(&c), "other tab's preview marker stays");
    // Move `a` left to index 0
    assert!(ws.reorder_tab(pane, 2, 0));
    assert_eq!(tabs(&ws), [vec!["a", "b", "c"]]);
    assert_eq!(ws.focused_key(), Some(&a));
    // Pin `c` then restore preview; absent session `d` is ignored
    ws.pin(&c);
    assert!(!ws.is_preview(&c));
    ws.restore_preview(pane, &d);
    assert!(!ws.is_preview(&d) && !ws.is_preview(&c));
    ws.restore_preview(pane, &c);
    assert!(ws.is_preview(&c));
}

/// Rail clicks share one preview tab; an open, a drag or a double click keeps it; the
/// preview survives a save; "close others" leaves one tab.
#[test]
fn preview_tabs() {
    let p = ProjectKey::local("/p");
    let [a, b, c, d] = ["a", "b", "c", "d"].map(SessionKey::local);
    let mut ws = Workspace::default();
    assert!(ws.preview(&p, &a));
    assert!(ws.preview(&p, &b), "b replaces the previewed a");
    assert_eq!(tabs(&ws), [vec!["b"]]);
    assert!(!ws.terms.contains_key(&a), "a's terminal is closed");
    ws.pin(&b);
    ws.preview(&p, &c);
    assert_eq!(tabs(&ws), [vec!["b", "c"]]);
    assert!(ws.is_preview(&c) && !ws.is_preview(&b));
    assert!(!ws.preview(&p, &b), "open already: only comes forward");
    assert_eq!(ws.focused_key(), Some(&b));
    ws.open(&p, &d, None);
    assert!(!ws.is_preview(&d), "an explicit open is kept");
    let saved = ws.save();
    let mut back = Workspace::default();
    back.restore(&saved, 0, |_, _, _| true, || Win::Main);
    assert!(back.is_preview(&c), "the preview survives ui.json");
    let (pane, i) = ws.locate(&d).expect("d is open");
    ws.close_others(pane, i);
    assert_eq!(tabs(&ws), [vec!["d"]]);
}

#[test]
fn groups_open_split_move_and_close() {
    let p = ProjectKey::local("/p");
    let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
    let mut ws = Workspace::default();
    assert!(ws.open(&p, &a, None));
    assert!(ws.open(&p, &b, None), "a tab of the focused group");
    assert_eq!(tabs(&ws), [vec!["a", "b"]]);
    assert_eq!(ws.focused_key(), Some(&b));
    assert!(ws.open(&p, &c, Some(Axis::Vertical)), "a group beside");
    assert_eq!(tabs(&ws), [vec!["a", "b"], vec!["c"]]);
    assert_eq!(ws.focused_key(), Some(&c));
    // open again: its tab comes forward, nothing doubles
    assert!(!ws.open(&p, &a, None));
    assert_eq!(ws.focused_key(), Some(&a));
    assert!(ws.terms[&a].shared.lock().unwrap().focused);
    assert!(!ws.terms[&c].shared.lock().unwrap().focused);
    assert_eq!(ws.shown().count(), 2);
    // beside: a tab of another group moves into a new group, its terminal kept
    let kept = ws.terms[&b].shared.clone();
    let (cp, _) = ws.locate(&c).unwrap();
    ws.focus(cp);
    assert!(!ws.open(&p, &b, Some(Axis::Horizontal)));
    assert_eq!(tabs(&ws), [vec!["a"], vec!["c"], vec!["b"]]);
    assert!(Arc::ptr_eq(&kept, &ws.terms[&b].shared));
    // the only tab of the focused group does not split from itself
    assert!(!ws.open(&p, &b, Some(Axis::Vertical)));
    assert_eq!(ws.area(Win::Main).unwrap().grid.len(), 3);
    // closing the last tab closes its group; the last group empties the window
    ws.close_session(&b);
    assert_eq!(tabs(&ws), [vec!["a"], vec!["c"]]);
    ws.cycle_tab(1);
    ws.close_session(&a);
    ws.close_session(&c);
    assert!(ws.is_empty() && ws.terms.is_empty());
}

#[test]
fn groups_save_and_restore() {
    let p = ProjectKey::local("/p");
    let gpu = ProjectKey {
        node: NodeId::new("gpu"),
        path: "/r".into(),
    };
    let [a, b] = ["a", "b"].map(SessionKey::local);
    let r = gpu.session("r");
    let mut ws = Workspace::default();
    ws.open(&p, &a, None);
    ws.open(&p, &b, None);
    ws.open(&gpu, &r, Some(Axis::Vertical));
    ws.terms.get_mut(&a).unwrap().toggled = ["t1".to_string()].into();
    let saved = ws.save();
    assert_eq!(
        serde_json::to_value(&saved).unwrap(),
        serde_json::json!([{"layout": {"kind": "split", "vertical": true, "ratio": 0.5,
            "a": {"kind": "group", "active": 1, "tabs": [
                {"kind": "pane", "path": "/p", "id": "a", "toggled": ["t1"]},
                {"kind": "pane", "path": "/p", "id": "b"}]},
            "b": {"kind": "group", "active": 0, "tabs": [
                {"kind": "pane", "path": "/r", "id": "r", "node": "gpu"}]}},
            "focus": "r", "focus_node": "gpu"}])
    );
    let mut back = Workspace::default();
    let opened = back.restore(&saved, 0, |_, _, id| id != "a", || Win::Main);
    assert_eq!(opened, [(p.clone(), b.clone()), (gpu.clone(), r.clone())]);
    assert_eq!(tabs(&back), [vec!["b"], vec!["r"]], "a is gone");
    assert_eq!(back.focused_key(), Some(&r));
    let mut again = Workspace::default();
    again.restore(&saved, 0, |_, _, _| true, || Win::Main);
    assert!(again.terms[&a].toggled.contains("t1"));
    assert_eq!(again.save(), saved);
}

/// ui.json of before groups: a tab per session (some split) becomes the first tab's
/// layout with the rest as tabs of its focused group; the active tab's focus comes forward.
#[test]
fn tabs_of_before_groups_merge() {
    let pane = |id: &str| SavedNode::Pane {
        path: "/p".into(),
        id: id.into(),
        node: String::new(),
        toggled: Vec::new(),
    };
    let tab = |layout, focus: &str| SavedTab {
        layout,
        focus: focus.into(),
        focus_node: String::new(),
        window: false,
    };
    let saved = [
        tab(
            SavedNode::Split {
                vertical: true,
                ratio: 0.5,
                a: Box::new(pane("a")),
                b: Box::new(pane("b")),
            },
            "b",
        ),
        tab(pane("c"), "c"),
        tab(pane("d"), "d"),
    ];
    let mut ws = Workspace::default();
    assert_eq!(ws.restore(&saved, 1, |_, _, _| true, || Win::Main).len(), 4);
    assert_eq!(tabs(&ws), [vec!["a"], vec!["b", "c", "d"]]);
    assert_eq!(ws.focused_key(), Some(&SessionKey::local("c")));
}

#[test]
fn shown_with_main_keeps_auxiliary_windows_when_main_hidden() {
    use std::collections::BTreeSet;

    let p = ProjectKey::local("/p");
    let [a, b, c, d] = ["a", "b", "c", "d"].map(SessionKey::local);
    let files = SessionKey::files();
    let mut ws = Workspace::default();
    ws.open(&p, &a, None);
    ws.open(&p, &b, None); // b active in Win::Main; a inactive
    ws.open(&p, &c, Some(Axis::Vertical));
    ws.open(&p, &d, None); // d active in split group; c inactive

    let (aux_at, _) = ws.locate(&d).expect("d is open");
    let grp = ws.take_group(aux_at).expect("aux group");
    let os = Win::Os(iced::window::Id::unique());
    ws.adopt(os, grp);
    ws.adopt(os, Group::new(files.clone()));

    let set = |it: Vec<&SessionKey>| it.into_iter().cloned().collect::<BTreeSet<_>>();
    assert_eq!(
        set(ws.shown_with_main(true).collect()),
        BTreeSet::from([b, d.clone(), files.clone()])
    );
    assert_eq!(
        set(ws.shown_with_main(false).collect()),
        BTreeSet::from([d, files])
    );
}

#[test]
fn close_active_tab_returns_to_previous_mru_tab() {
    let p = ProjectKey::local("/p");
    let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
    let mut ws = Workspace::default();
    ws.open(&p, &a, None);
    ws.open(&p, &b, None);
    ws.open(&p, &c, None);
    assert_eq!(ws.focused_key(), Some(&c));

    // A -> B -> C: closing C returns to B, closing B returns to A.
    let (pane, _) = ws.locate(&a).expect("a is open");
    ws.activate(pane, 0);
    ws.activate(pane, 1);
    ws.activate(pane, 2);
    ws.close_session(&c);
    assert_eq!(ws.focused_key(), Some(&b));
    ws.close_session(&b);
    assert_eq!(ws.focused_key(), Some(&a));
}

#[test]
fn close_active_tab_skips_unvisited_neighbor() {
    let p = ProjectKey::local("/p");
    let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
    let mut ws = Workspace::default();
    ws.open(&p, &a, None);
    ws.open(&p, &b, None);
    ws.open(&p, &c, None);

    // Activate A then C (skipping B): closing C returns to A, not B.
    let (pane, _) = ws.locate(&a).expect("a is open");
    ws.activate(pane, 0);
    ws.activate(pane, 2);
    ws.close_session(&c);
    assert_eq!(ws.focused_key(), Some(&a));
}

#[test]
fn close_inactive_tab_keeps_current_active_tab() {
    let p = ProjectKey::local("/p");
    let [a, b, c] = ["a", "b", "c"].map(SessionKey::local);
    let mut ws = Workspace::default();
    ws.open(&p, &a, None);
    ws.open(&p, &b, None);
    ws.open(&p, &c, None);

    // Active is C (index 2); close A (index 0) and B (shifted index 0).
    ws.close_session(&a);
    assert_eq!(ws.focused_key(), Some(&c));
    ws.close_session(&b);
    assert_eq!(ws.focused_key(), Some(&c));
}
