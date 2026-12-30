//! Layout commands on the editor groups (VS Code's "View: Editor Layout" and "Move Editor into
//! Group"): presets that rebuild the grid, even sizes, focusing a group by number, moving the
//! shown tab between groups. One list (`commands`) feeds the palette and the tab menu; the
//! workspace runs them (`Workspace::run`).

use crate::workspace::Group;
use iced::widget::pane_grid::{Axis, Configuration};

/// A grid shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// one group holding every tab
    Single,
    /// side by side
    Columns(usize),
    /// one above the other
    Rows(usize),
    /// two by two
    Grid,
}

impl Preset {
    /// The presets the palette offers.
    pub const ALL: &'static [Preset] = &[
        Preset::Single,
        Preset::Columns(2),
        Preset::Columns(3),
        Preset::Rows(2),
        Preset::Grid,
    ];

    pub fn label(self) -> String {
        match self {
            Preset::Single => "Layout: single group".into(),
            Preset::Columns(n) => format!("Layout: {n} columns"),
            Preset::Rows(n) => format!("Layout: {n} rows"),
            Preset::Grid => "Layout: grid 2×2".into(),
        }
    }

    /// How many groups the shape has.
    pub fn slots(self) -> usize {
        match self {
            Preset::Single => 1,
            Preset::Columns(n) | Preset::Rows(n) => n.max(1),
            Preset::Grid => 4,
        }
    }

    /// The grid of `groups` in this shape; `groups` comes from `deal`, so it has at most
    /// `slots` entries and at least one.
    pub fn config(self, groups: Vec<Group>) -> Option<Configuration<Group>> {
        match self {
            Preset::Grid if groups.len() == 4 => {
                let mut g = groups.into_iter();
                let mut pair = || line(Axis::Vertical, g.by_ref().take(2).collect());
                let (top, bottom) = (pair()?, pair()?);
                Some(split(Axis::Horizontal, 0.5, top, bottom))
            }
            // fewer groups than four: a row of them
            Preset::Grid | Preset::Single | Preset::Columns(_) => line(Axis::Vertical, groups),
            Preset::Rows(_) => line(Axis::Horizontal, groups),
        }
    }
}

fn split(
    axis: Axis,
    ratio: f32,
    a: Configuration<Group>,
    b: Configuration<Group>,
) -> Configuration<Group> {
    Configuration::Split {
        axis,
        ratio,
        a: Box::new(a),
        b: Box::new(b),
    }
}

/// Groups along one axis, even: the first takes 1/n, the rest share the remainder.
fn line(axis: Axis, mut groups: Vec<Group>) -> Option<Configuration<Group>> {
    if groups.len() <= 1 {
        return groups.pop().map(Configuration::Pane);
    }
    let n = groups.len();
    let rest = groups.split_off(1);
    let first = Configuration::Pane(groups.pop()?);
    Some(split(axis, 1.0 / n as f32, first, line(axis, rest)?))
}

/// Fit `groups` (in reading order) into `slots`: extra groups join the last slot; missing
/// ones are made of tabs split off the fullest group (its last tab that is not shown), while
/// a group has two tabs to give. Every group keeps its shown tab.
pub fn deal(mut groups: Vec<Group>, slots: usize) -> Vec<Group> {
    let slots = slots.max(1);
    while groups.len() > slots {
        let Some(extra) = groups.pop() else { break };
        if let Some(last) = groups.last_mut() {
            last.tabs.extend(extra.tabs);
            last.preview = last.preview.take().or(extra.preview);
        }
    }
    while groups.len() < slots {
        let Some(full) = (groups.iter_mut())
            .filter(|g| g.tabs.len() > 1)
            .max_by_key(|g| g.tabs.len())
        else {
            break;
        };
        let i = if full.active == full.tabs.len() - 1 {
            full.tabs.len() - 2
        } else {
            full.tabs.len() - 1
        };
        let tab = full.tabs.remove(i);
        if full.active > i {
            full.active -= 1;
        }
        if full.preview.as_ref() == Some(&tab) {
            full.preview = None;
        }
        groups.push(Group::new(tab));
    }
    groups
}

/// A layout command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    Arrange(Preset),
    /// every split at the share its groups give it
    EvenSizes,
    /// focus the nth group in reading order (0-based)
    Focus(usize),
    /// move the shown tab into the nth group (0-based); `n` = the group count makes a new
    /// group right of the focused one
    MoveTab(usize),
}

impl Cmd {
    /// Its name among `groups` groups.
    pub fn label(self, groups: usize) -> String {
        match self {
            Cmd::Arrange(p) => p.label(),
            Cmd::EvenSizes => "Layout: even group sizes".into(),
            Cmd::Focus(n) => format!("Focus group {}", n + 1),
            Cmd::MoveTab(n) if n >= groups => "Move tab to a new group".into(),
            Cmd::MoveTab(n) => format!("Move tab to group {}", n + 1),
        }
    }
}

/// The commands that do something with `groups` groups, the `focus`ed one at that index.
pub fn commands(groups: usize, focus: usize) -> Vec<Cmd> {
    if groups == 0 {
        return Vec::new();
    }
    let mut v: Vec<Cmd> = Preset::ALL.iter().map(|&p| Cmd::Arrange(p)).collect();
    if groups > 1 {
        v.push(Cmd::EvenSizes);
        v.extend((0..groups).filter(|&n| n != focus).map(Cmd::Focus));
    }
    v.extend((0..=groups).filter(|&n| n != focus).map(Cmd::MoveTab));
    v
}

/// How many groups a subtree lines up along `axis`: the weight even sizes share by.
pub fn span(node: &iced::widget::pane_grid::Node, axis: Axis) -> usize {
    use iced::widget::pane_grid::Node;
    match node {
        Node::Pane(_) => 1,
        Node::Split {
            axis: a,
            a: x,
            b: y,
            ..
        } if *a == axis => span(x, axis) + span(y, axis),
        Node::Split { a: x, b: y, .. } => span(x, axis).max(span(y, axis)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionKey;

    fn group(ids: &[&str], active: usize) -> Group {
        let tabs: Vec<SessionKey> = ids.iter().map(|i| SessionKey::local(*i)).collect();
        let history = tabs.get(active).cloned().into_iter().collect();
        Group {
            tabs,
            active,
            preview: None,
            history,
        }
    }

    fn ids(gs: &[Group]) -> Vec<Vec<&str>> {
        gs.iter()
            .map(|g| g.tabs.iter().map(|k| k.id.as_str()).collect())
            .collect()
    }

    #[test]
    fn deal_merges_extra_groups_into_the_last_slot() {
        let gs = deal(
            vec![group(&["a"], 0), group(&["b"], 0), group(&["c"], 0)],
            2,
        );
        assert_eq!(ids(&gs), [vec!["a"], vec!["b", "c"]]);
        let gs = deal(gs, 1);
        assert_eq!(ids(&gs), [vec!["a", "b", "c"]]);
    }

    #[test]
    fn deal_splits_the_fullest_group_keeping_shown_tabs() {
        let gs = deal(vec![group(&["a", "b", "c"], 2), group(&["d"], 0)], 4);
        assert_eq!(ids(&gs), [vec!["c"], vec!["d"], vec!["b"], vec!["a"]]);
        assert_eq!(gs[0].active, 0, "the shown tab stays");
        let gs = deal(vec![group(&["a"], 0)], 3);
        assert_eq!(ids(&gs), [vec!["a"]], "nothing to give");
    }

    #[test]
    fn presets_build_their_shape() {
        use iced::widget::pane_grid::State;
        let four = || {
            (0..4)
                .map(|i| group(&[["a", "b", "c", "d"][i]], 0))
                .collect()
        };
        let grid = State::with_configuration(Preset::Grid.config(four()).expect("a grid"));
        assert_eq!(grid.len(), 4);
        assert_eq!(span(grid.layout(), Axis::Vertical), 2);
        assert_eq!(span(grid.layout(), Axis::Horizontal), 2);
        let cols =
            State::with_configuration(Preset::Columns(3).config(deal(four(), 3)).expect("cols"));
        assert_eq!(span(cols.layout(), Axis::Vertical), 3);
        assert_eq!(span(cols.layout(), Axis::Horizontal), 1);
    }

    #[test]
    fn commands_skip_what_does_nothing() {
        assert!(commands(0, 0).is_empty());
        let one = commands(1, 0);
        assert!(!one.contains(&Cmd::EvenSizes) && !one.contains(&Cmd::Focus(0)));
        assert!(one.contains(&Cmd::MoveTab(1)), "a new group to the right");
        let three = commands(3, 1);
        assert!(three.contains(&Cmd::Focus(0)) && !three.contains(&Cmd::Focus(1)));
        assert!(!three.contains(&Cmd::MoveTab(1)));
    }
}
