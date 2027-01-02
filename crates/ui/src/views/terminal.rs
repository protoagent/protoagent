use super::*;
use crate::workspace::{At, Win};
use components::{btn, edge, fit, icon_btn_s, surface, t, Kind, SessionView};
use theme::{
    CANVAS, FG, FG_3, LINE, LINE_2, OVERLAY, R_L, SANS, SP1, SP2, SP3, TERM_BG, T_BODY, T_META,
};

/// Pane header height (b4.html `.phd .sr.h`), enlarged slightly for `MARK_HEAD` (28px).
const HEAD_H: f32 = 48.0;
/// Left accent bar width on colour-tagged terminal pane headers.
const HEAD_ACCENT_W: f32 = 3.0;
/// Side inset of the pane header: the name and the buttons keep off the pane's edges.
const HEAD_PAD: f32 = SP3;

// ═══ terminal ═══

/// A window's groups (`Win`): the main window's terminal screen, or a group's own window.
pub(super) fn terminals(app: &App, win: Win) -> El<'_> {
    let ws = &app.ws;
    let Some(groups) = ws.area(win) else {
        return loading();
    };

    // ——— groups ———
    let grid = iced::widget::pane_grid(&groups.grid, move |pane, grp, _maximized| {
        let focused = pane == groups.focus;
        let pane = At { win, pane };
        let Some(id) = grp.key() else {
            return iced::widget::pane_grid::Content::new(loading());
        };
        let body = match ws.terms.get(id) {
            Some(t) => pane_body(app, t),
            None if id.is_files() => super::files::panel(app),
            None if id.is_pr() => super::pr_viewer::panel(app, id),
            None if id.is_settings() => super::settings::settings(app, app.settings_page),
            None if id.is_config() => config_pane(app, id),
            None if id.is_project() => project_pane(app, id),
            None if id.is_run() => run_pane(app, id),
            None => loading(),
        };
        // a lone pane has no outline (b4) unless its session waits (`wait_ring`); in a split
        // the focused one is lifted (`OVERLAY` header + `LINE_2` border)
        let solo = groups.grid.len() == 1;
        let (head_bg, line) = if focused && !solo {
            (OVERLAY, LINE_2)
        } else {
            (CANVAS, LINE)
        };
        let ring = view_of(app, id).and_then(|v| components::wait_ring(v.state));
        let outline = ring.unwrap_or(if solo { TERM_BG } else { line });
        // square groups: their tab strips are flat (VS Code's)
        let radius = 0.0;
        // always stacked, so the terminal keeps its widget state when a drag starts
        let body = iced::widget::stack![body, drop_zones(app, pane)];
        iced::widget::pane_grid::Content::new(body)
            .title_bar(
                iced::widget::pane_grid::TitleBar::new(group_head(
                    app, pane, grp, focused, head_bg,
                ))
                // the bar's bottom edge is the line under the header
                .style(move |_| container::Style {
                    border: iced::Border {
                        radius: iced::border::Radius::default().top(radius),
                        ..edge(line, 0.0)
                    },
                    ..surface(head_bg, line, 0.0)
                }),
            )
            .style(move |_| surface(TERM_BG, outline, radius))
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .spacing(SP2)
    .on_click(move |m| Msg::Pane(PaneMsg::Clicked(At { win, pane: m })))
    .on_drag(move |m| Msg::Pane(PaneMsg::Dragged(win, m)))
    .on_resize(10, move |m| Msg::Pane(PaneMsg::Resized(win, m)));

    // no tab strip and no margin: the room goes to the terminal; tabs switch on keys
    container(grid)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| surface(CANVAS, CANVAS, 0.0))
        .into()
}

/// While a tab or a rail session is dragged: five zones over a group (VS Code's), the centre
/// adds a tab, an edge splits; the hovered one shows where the session lands.
fn drop_zones<'a>(app: &'a App, pane: At) -> El<'a> {
    use crate::workspace::Zone;
    if let crate::app::FileDrag::Active {
        node, paths, over, ..
    } = &app.files.drag
    {
        let hovered = *over == Some(pane);
        let same_node = app
            .ws
            .get(pane)
            .and_then(|g| g.key())
            .is_some_and(|s| s.node == *node);
        let content: El = if hovered {
            let label = if !same_node {
                "Different node".to_string()
            } else if paths.len() > 1 {
                format!("Drop to insert {} paths", paths.len())
            } else {
                "Drop to insert path".to_string()
            };
            container(components::boxed(
                container(t(label, T_BODY, FG)).padding([SP1, SP3]),
                OVERLAY,
                LINE_2,
                R_L,
            ))
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(move |_| surface(theme::DROP, if same_node { FG_3 } else { LINE }, R_L))
            .into()
        } else {
            container(space::horizontal())
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        };
        return iced::widget::mouse_area(content)
            .interaction(iced::mouse::Interaction::Grabbing)
            .on_enter(Msg::Files(crate::FilesMsg::DropHover(pane)))
            .on_exit(Msg::Files(crate::FilesMsg::DropLeave(pane)))
            .on_release(Msg::Files(crate::FilesMsg::DropOnPane(pane)))
            .into();
    }
    if app.dragged().is_none() {
        return space::horizontal().into();
    }
    let zone = |z: Zone, w: u16, h: u16| -> El<'a> {
        iced::widget::mouse_area(
            container(space::horizontal())
                .width(Length::FillPortion(w))
                .height(Length::FillPortion(h)),
        )
        .interaction(iced::mouse::Interaction::Grabbing)
        .on_enter(Msg::Pane(PaneMsg::DropHover(pane, z)))
        .on_exit(Msg::Pane(PaneMsg::DropLeave(pane, z)))
        .on_release(Msg::Pane(PaneMsg::Drop(pane, z)))
        .into()
    };
    let zones = iced::widget::column![
        zone(Zone::Top, 1, 1),
        row![
            zone(Zone::Left, 1, 1),
            zone(Zone::Center, 2, 1),
            zone(Zone::Right, 1, 1),
        ]
        .height(Length::FillPortion(2)),
        zone(Zone::Bottom, 1, 1),
    ];
    let Some((_, over)) = app.tab_drag.over.filter(|(p, _)| *p == pane) else {
        return zones.into();
    };
    if let Zone::Tab(_) = over {
        // the strip shows it (`group_tab`)
        return zones.into();
    }
    // the half (or the whole) the session will take; neutral, like a selection
    let fill = || {
        container(space::horizontal())
            .width(Length::Fill)
            .height(Length::Fill)
    };
    let shade = || -> El<'a> { fill().style(|_| surface(theme::DROP, FG_3, R_L)).into() };
    let gap = || -> El<'a> { fill().into() };
    let preview: El = match over {
        Zone::Center | Zone::Tab(_) => shade(),
        Zone::Left => row![shade(), gap()].into(),
        Zone::Right => row![gap(), shade()].into(),
        Zone::Top => iced::widget::column![shade(), gap()].into(),
        Zone::Bottom => iced::widget::column![gap(), shade()].into(),
    };
    iced::widget::stack![container(preview).padding(SP1), zones].into()
}

/// Tab strip height.
const TAB_H: f32 = 34.0;

/// A group's title bar: its tab strip and the shown session's header.
fn group_head<'a>(
    app: &'a App,
    pane: At,
    grp: &'a crate::workspace::Group,
    focused: bool,
    head_bg: iced::Color,
) -> El<'a> {
    let Some(key) = grp.key() else {
        return space::horizontal().into();
    };
    let strip =
        iced::widget::responsive(move |size| tab_strip(app, pane, grp, focused, size.width));
    let strip = container(strip).height(TAB_H);
    // the file browser and PR viewer have their own headers: no session header
    if key.is_tool_tab() {
        return strip.into();
    }
    // edge-to-edge header so colour coding aligns cleanly beneath the tab strip
    let head = pane_head_with_bg(app, key, head_bg);
    let mut col = iced::widget::column![strip, head];
    if let Some(err) = app.ws.terms.get(key).and_then(|t| t.resume_err.as_deref()) {
        col = col.push(components::err_bar(err));
    }
    col.into()
}

/// The strip's sizes: a tab's chrome (the drop bar, padding, state mark, gaps, close button),
/// its name's range, a hidden-tabs counter.
const STRIP: crate::strip::Metrics = crate::strip::Metrics {
    chrome: 2.0 + 2.0 * SP3 + theme::MARK + 2.0 * SP2 + theme::H_CTL_S + 1.0,
    name_min: 48.0,
    name_max: 180.0,
    more: 28.0,
};

enum TabItem<'a> {
    Real { index: usize, key: &'a SessionKey },
    Preview { key: &'a SessionKey },
}

impl<'a> TabItem<'a> {
    fn key(&self) -> &'a SessionKey {
        match self {
            TabItem::Real { key, .. } | TabItem::Preview { key } => key,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabVisual {
    Normal,
    Lifted,
    Departing,
}

struct TabMeta<'a> {
    item: TabItem<'a>,
    view: Option<SessionView>,
    name: String,
    font: iced::Font,
    preview: bool,
}

/// A group's tabs in `width` (`strip::Layout`): the names shrink to fit (VS Code's "shrink");
/// past the minimum the strip scrolls by the pixel (wheel, touchpad), the active tab kept in
/// view; counters over the ends say how many are hidden (a click brings the next one forward).
pub(crate) fn tab_strip<'a>(
    app: &'a App,
    pane: At,
    grp: &'a crate::workspace::Group,
    focused: bool,
    width: f32,
) -> El<'a> {
    let dragged = app.dragged();
    let external_preview = match (dragged, app.tab_drag.over) {
        (Some(d), Some((p, crate::workspace::Zone::Tab(slot))))
            if p == pane && !grp.tabs.contains(d) =>
        {
            Some((d, slot.min(grp.tabs.len())))
        }
        _ => None,
    };
    let strip = app.strip_tabs(grp);
    let mut items: Vec<TabItem<'a>> = strip
        .visible
        .iter()
        .copied()
        .map(|index| TabItem::Real {
            index,
            key: &grp.tabs[index],
        })
        .collect();
    if let Some((key, slot)) = external_preview {
        let clamped = slot.min(items.len());
        items.insert(clamped, TabItem::Preview { key });
    }
    let parked_pill: Option<(f32, El<'a>)> = if strip.parked_count > 0 {
        if let Some(first_node) = strip.parked_nodes.first() {
            let label = format!("{} offline", strip.parked_count);
            let single_node = strip.parked_nodes.len() == 1;
            let glyph_w = if single_node {
                super::fleet::node_glyph_width(app, first_node, 12.0)
            } else {
                theme::MARK
            };
            let pill_w = SP2 * 2.0
                + if glyph_w > 0.0 { glyph_w + SP1 } else { 0.0 }
                + components::text_width(&label, T_META, SANS)
                + SP2;
            let mut inner = row![].spacing(SP1).align_y(Alignment::Center);
            if single_node {
                if let Some(g) = super::fleet::node_glyph(app, first_node, 12.0, FG_3) {
                    inner = inner.push(g);
                }
            } else {
                inner = inner.push(components::node_mark(components::NodeTone::Quiet));
            }
            inner = inner.push(t(label, T_META, FG_3));
            let chip = container(components::area(
                container(inner)
                    .padding([theme::SP_S, SP2])
                    .style(|_| surface(theme::RAISED, theme::LINE, theme::R_M)),
                false,
                Msg::Fleet(crate::FleetMsg::Open(first_node.clone())),
            ))
            .height(TAB_H)
            .padding(Padding::from([0.0, SP1]))
            .align_y(Alignment::Center)
            .into();
            Some((pill_w, chip))
        } else {
            None
        }
    } else {
        None
    };
    let layout_width = (width - parked_pill.as_ref().map_or(0.0, |(w, _)| *w)).max(0.0);
    let metas: Vec<TabMeta<'a>> = items
        .into_iter()
        .map(|item| {
            let k = item.key();
            let view = view_of(app, k);
            let preview = app.ws.is_preview(k);
            let (name, font) = tab_label_from_view(app, k, view.as_ref(), preview);
            TabMeta {
                item,
                view,
                name,
                font,
                preview,
            }
        })
        .collect();
    let names: Vec<(f32, f32, f32)> = metas
        .iter()
        .map(|meta| {
            let k = meta.item.key();
            let cut = components::cut(&meta.name, STRIP.name_min, T_BODY, meta.font);
            let glyph = super::fleet::node_glyph_width(app, &k.node, theme::ICON_BTN_S);
            let extra = if glyph > 0.0 { SP2 + glyph } else { 0.0 };
            (
                components::text_width(&meta.name, T_BODY, meta.font),
                components::text_width(&cut, T_BODY, meta.font),
                extra,
            )
        })
        .collect();
    let lay = Arc::new(crate::strip::Layout::new(STRIP, layout_width, &names));
    let active_slot = metas
        .iter()
        .position(|m| matches!(m.item, TabItem::Real { index, .. } if index == grp.active))
        .unwrap_or(0);
    let reveal_slot = active_slot.min(metas.len().saturating_sub(1));
    let offset = app
        .strips
        .offset_with_slot(&pane, &lay, active_slot, reveal_slot);
    let waits = |r: std::ops::Range<usize>| {
        metas[r].iter().find_map(|meta| {
            meta.view
                .as_ref()
                .and_then(|v| components::wait_ring(v.state))
        })
    };
    let real_index = |slot: usize| match metas.get(slot).map(|m| &m.item) {
        Some(TabItem::Real { index, .. }) => *index,
        _ => slot.min(grp.tabs.len().saturating_sub(1)),
    };
    let more = |count: usize, left: bool, to: usize| -> El<'a> {
        if count == 0 {
            return space::horizontal().width(0).into();
        }
        let label = if left {
            format!("‹{count}")
        } else {
            format!("{count}›")
        };
        // a hidden tab that waits for the user colours its side's counter
        let fg = waits(lay.hidden(offset, left)).unwrap_or(FG_3);
        components::area(
            container(t(label, T_META, fg))
                .width(STRIP.more)
                .height(TAB_H)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(|_| surface(CANVAS, iced::Color::TRANSPARENT, 0.0)),
            false,
            Msg::Pane(PaneMsg::ActivateTab(pane, real_index(to))),
        )
        .into()
    };
    let in_strip = app.tab_drag.in_strip();
    let build_tabs = |range: std::ops::Range<usize>| {
        let iter = metas[range].iter().map(|meta| match meta.item {
            TabItem::Real { index, key } => {
                let visual = if in_strip == Some(pane) && dragged == Some(key) {
                    TabVisual::Lifted
                } else if in_strip.is_some_and(|p| p != pane) && dragged == Some(key) {
                    TabVisual::Departing
                } else {
                    TabVisual::Normal
                };
                group_tab(
                    app,
                    pane,
                    index,
                    meta,
                    index == grp.active,
                    focused,
                    lay.name,
                    visual,
                )
            }
            TabItem::Preview { .. } => tab_face(
                app,
                meta,
                false,
                focused,
                lay.name,
                TabVisual::Lifted,
                false,
            ),
        });
        row![].extend(iter).spacing(1.0).height(TAB_H)
    };
    let body: El<'a> = if !lay.overflows() {
        let tabs = build_tabs(0..metas.len());
        crate::w::clip(tabs)
            .width(Length::Fill)
            .height(TAB_H)
            .offset_x(0.0)
            .into()
    } else {
        // Render only the visible slice and shift by the remainder past its first edge.
        let vis = lay.visible(offset);
        let local_offset = lay
            .edges
            .get(vis.start)
            .map_or(0.0, |edge| (offset - edge).max(0.0));
        let tabs = build_tabs(vis);
        let slid = crate::w::clip(tabs)
            .width(Length::Fill)
            .height(TAB_H)
            .offset_x(local_offset);
        let (left, right) = (lay.hidden(offset, true), lay.hidden(offset, false));
        let ends = row![
            more(left.len(), true, left.end.saturating_sub(1)),
            space::horizontal().width(Length::Fill),
            more(right.len(), false, right.start),
        ];
        iced::widget::stack![slid, ends].into()
    };
    let mut area = iced::widget::mouse_area(body);
    if lay.overflows() {
        let scroll_lay = Arc::clone(&lay);
        // the wheel (either axis) scrolls the strip
        area = area.on_scroll(move |d| {
            // a wheel notch is `WHEEL_STEP` px, a touchpad sends its own pixels
            let (x, y) = match d {
                iced::mouse::ScrollDelta::Lines { x, y } => {
                    (x * crate::strip::WHEEL_STEP, y * crate::strip::WHEEL_STEP)
                }
                iced::mouse::ScrollDelta::Pixels { x, y } => (x, y),
            };
            // down or left moves the window right
            let v = if y != 0.0 { y } else { x };
            Msg::Pane(PaneMsg::TabScroll(
                pane,
                (*scroll_lay).clone(),
                active_slot,
                -v,
            ))
        });
    }
    if dragged.is_some() {
        let drag_lay = Arc::clone(&lay);
        let layout_gen = app.tab_drag.layout_gen;
        // Omit `on_enter`: in iced_widget 0.14 `on_enter` suppresses `on_move` on the entry frame.
        area = area
            .interaction(iced::mouse::Interaction::Grabbing)
            .on_move(move |pt| {
                Msg::Pane(PaneMsg::StripDrag {
                    pane,
                    layout: Arc::clone(&drag_lay),
                    offset,
                    local_x: pt.x,
                    layout_gen,
                })
            })
            .on_exit(Msg::Pane(PaneMsg::StripLeave(pane)))
            .on_release(Msg::Pane(PaneMsg::StripRelease(pane)));
    }
    if let Some((_, pill)) = parked_pill {
        return row![container(area).width(Length::Fill), pill]
            .height(TAB_H)
            .align_y(Alignment::Center)
            .into();
    }
    area.into()
}

/// Renders a project's `Config` tab (`:config:<path>`) inside a workspace pane.
fn config_pane<'a>(app: &'a App, key: &SessionKey) -> El<'a> {
    let Some(project) = key.config_project() else {
        return loading();
    };
    match app.states.get(&project) {
        Some(st) => super::project::config::panel(app, st),
        None => loading(),
    }
}

/// Renders a project workspace tab (`:project:<path>`) inside a workspace pane.
fn project_pane<'a>(app: &'a App, key: &SessionKey) -> El<'a> {
    let Some(project) = key.project_key() else {
        return loading();
    };
    match app.states.get(&project) {
        Some(st) => super::project(app, st),
        None => loading(),
    }
}

/// Renders a pipeline run workspace tab (`:run:<run_id>::<path>`) inside a workspace pane.
fn run_pane<'a>(app: &'a App, key: &SessionKey) -> El<'a> {
    let Some((project, run_id)) = key.run_key() else {
        return loading();
    };
    match app.states.get(&project) {
        Some(st) => super::run::run_screen(app, st, &run_id),
        None => loading(),
    }
}

/// A tab's leading 14px icon: session state mark for agent tabs, or a distinct chrome icon for
/// every tool tab and active project section.
fn tab_icon<'a>(
    app: &'a App,
    key: &SessionKey,
    view: Option<&SessionView>,
    fg: iced::Color,
) -> El<'a> {
    if let Some(v) = view {
        return components::state_mark(v.state);
    }
    let svg = if key.is_files() {
        components::ICON_FILES
    } else if key.is_pr() {
        components::ICON_PR
    } else if key.is_settings() {
        components::ICON_GEAR
    } else if key.is_config() {
        components::ICON_SLIDERS
    } else if app.open_run_for(key).is_some() {
        components::ICON_PIPELINE
    } else if let Some(pk) = key.project_key() {
        match app.project_tab_of(&pk) {
            crate::ProjectTab::Sessions => components::ICON_FOLDER,
            crate::ProjectTab::Roles => components::ICON_ROLES,
            crate::ProjectTab::Pipelines => components::ICON_PIPELINE,
            crate::ProjectTab::Config => components::ICON_SLIDERS,
        }
    } else {
        components::ICON_FILE
    };
    components::icon(svg, theme::ICON_BTN_S, fg)
}

/// A tab's name and its font from a precomputed view: a preview tab's is italic.
fn tab_label_from_view(
    app: &App,
    key: &SessionKey,
    view: Option<&SessionView>,
    preview: bool,
) -> (String, iced::Font) {
    let name = if key.is_files() {
        let dot = if app.files.editor.is_any_dirty() {
            " ●"
        } else {
            ""
        };
        format!("{}{dot}", app.tab_title(key))
    } else if key.is_tool_tab() {
        app.tab_title(key)
    } else {
        view.map_or_else(|| app.tab_title(key), |v| v.name.clone())
    };
    let font = if preview { theme::SANS_ITALIC } else { SANS };
    (name, font)
}

/// The face of a tab (shared by real tabs and spliced cross-group/rail preview tabs so their
/// layout widths match pixel-for-pixel).
fn tab_face<'a>(
    app: &'a App,
    meta: &TabMeta<'a>,
    on: bool,
    focused: bool,
    room: f32,
    visual: TabVisual,
    interactive_close: bool,
) -> El<'a> {
    let key = meta.item.key();
    let v = meta.view.as_ref();
    let preview = meta.preview;
    let name = components::cut(&meta.name, room, T_BODY, meta.font);
    // a preview tab (the next rail click replaces it): its name dimmed and italic (VS Code's)
    let fg = match visual {
        TabVisual::Lifted => FG,
        TabVisual::Departing => FG_3,
        TabVisual::Normal => match (on, preview) {
            (true, true) => theme::FG_2,
            (true, false) => FG,
            (false, _) => FG_3,
        },
    };
    let mark: El = tab_icon(app, key, v, fg);
    let label: El = if preview {
        iced::widget::text(name)
            .size(T_BODY)
            .font(theme::SANS_ITALIC)
            .color(fg)
            .into()
    } else {
        t(name, T_BODY, fg).into()
    };
    // a remote session: the node's glyph before the name (offline state lives on the pill & header)
    let mut r = row![mark].spacing(SP2).align_y(Alignment::Center);
    if let Some(g) = super::fleet::node_glyph(app, &key.node, theme::ICON_BTN_S, fg) {
        r = r.push(g);
    }
    r = r.push(label);
    // every tab closes; the shown one's cross is brighter
    let close_msg = if interactive_close {
        Msg::Pane(PaneMsg::Close(Some(key.clone())))
    } else {
        Msg::Noop
    };
    r = r.push(icon_btn_s(components::ICON_CLOSE, Kind::Quiet, close_msg));
    let face = container(r)
        .height(TAB_H)
        .padding([0.0, SP3])
        .align_y(Alignment::Center);
    let accent = if focused { FG } else { FG_3 };
    let waiting = v.and_then(|v| components::wait_ring(v.state));
    // VS Code's tabs: the shown one takes the terminal's ground and a top line, bright in the
    // focused group; a colour tag tints tabs opaquely so split-pane focus (`OVERLAY`) does not
    // wash it out and adjacent same-coloured tabs stay distinct; a lifted tab sits on RAISED
    // (or its active tag tint) with a bright top line, departing dims away.
    let (bg, line) = match visual {
        TabVisual::Lifted => (
            app.tab_color(key)
                .and_then(|c| theme::tab_tag_bg(c, true))
                .unwrap_or(theme::RAISED),
            FG,
        ),
        TabVisual::Departing => (CANVAS, CANVAS),
        TabVisual::Normal => {
            let bg = app
                .tab_color(key)
                .and_then(|c| theme::tab_tag_bg(c, on))
                .unwrap_or(if on { TERM_BG } else { CANVAS });
            let line = match (on, waiting) {
                (true, _) => accent,
                (false, Some(w)) => w,
                (false, None) => bg,
            };
            (bg, line)
        }
    };
    // keep the 2px left inset (`STRIP.chrome` counts it) while letting the top line span flush
    let content = row![space::horizontal().width(2), face];
    crate::w::tab_box(content, bg, line)
}

/// One tab: the session's state mark, its name, a close button on the shown one.
#[allow(clippy::too_many_arguments)]
fn group_tab<'a>(
    app: &'a App,
    pane: At,
    i: usize,
    meta: &TabMeta<'a>,
    on: bool,
    focused: bool,
    room: f32,
    visual: TabVisual,
) -> El<'a> {
    let key = meta.item.key();
    let preview = meta.preview;
    let body = tab_face(app, meta, on, focused, room, visual, true);
    let mut tab = iced::widget::mouse_area(body)
        .on_press(Msg::Pane(PaneMsg::TabPress(pane, i)))
        .on_middle_press(Msg::Pane(PaneMsg::Close(Some(key.clone()))))
        .on_double_click(Msg::Pane(PaneMsg::PinTab(pane, i)))
        .on_right_press(Msg::Pane(PaneMsg::TabMenu(Some((pane, i)))));
    if app.dragged().is_some() {
        tab = tab.interaction(iced::mouse::Interaction::Grabbing);
    }
    let menu = (app.tab_drag.menu == Some((pane, i))).then(|| tab_menu(app, pane, i, key, preview));
    crate::w::popover(tab, menu, Msg::Pane(PaneMsg::TabMenu(None)))
}

/// A tab's right-click menu: keep a preview, close it, the others, or the whole group.
fn tab_menu<'a>(app: &App, pane: At, i: usize, key: &SessionKey, preview: bool) -> El<'a> {
    let item = |l: &str, m: Msg| -> El<'a> {
        components::area(
            container(t(l.to_string(), T_BODY, FG)).padding([SP1, SP2]),
            false,
            m,
        )
        .width(Length::Fill)
        .into()
    };
    let mut c = iced::widget::column![].width(224).spacing(1);
    if preview {
        c = c.push(item("Keep open", Msg::Pane(PaneMsg::PinTab(pane, i))));
    }
    c = c
        .push(item(
            "Close others",
            Msg::Pane(PaneMsg::CloseOthers(pane, i)),
        ))
        .push(item("Close all", Msg::Pane(PaneMsg::CloseGroup(pane))))
        .push(item(
            "Move group to a new window",
            Msg::Pane(PaneMsg::ToNewWindow(pane)),
        ));
    // the tab's moves (`arrange::commands`): to the other groups, or a new one
    let panes = app.ws.panes_in(pane.win);
    let here = panes.iter().position(|p| *p == pane).unwrap_or(0);
    let moves = crate::arrange::commands(panes.len(), here)
        .into_iter()
        .filter(|c| matches!(c, crate::arrange::Cmd::MoveTab(_)));
    for cmd in moves {
        let m = Msg::Pane(PaneMsg::Layout(Some((pane, i)), cmd));
        c = c.push(item(&cmd.label(panes.len()), m));
    }
    if !key.is_tool_tab() {
        c = c
            .push(container(components::hline()).padding([SP1, 0.0]))
            .push(super::project::color_dots(key, app.tab_color(key)));
    }
    components::boxed(c, OVERLAY, LINE, R_L).padding(SP1).into()
}

/// The dragged session's chip under the cursor (VS Code's drag image): its state mark and
/// name; nothing while no session is dragged.
/// In window `win`: the ghost shows only in the window under the cursor.
pub(crate) fn drag_ghost<'a>(app: &'a App, win: Win) -> El<'a> {
    if app.tab_drag.in_strip().is_some() {
        return space::horizontal().width(0).into();
    }
    let (Some(key), Some((id, at))) = (app.dragged(), app.tab_drag.at) else {
        return space::horizontal().width(0).into();
    };
    if app.os.win(id) != win {
        return space::horizontal().width(0).into();
    }
    let v = view_of(app, key);
    let (name, _) = tab_label_from_view(app, key, v.as_ref(), false);
    let mark: El = tab_icon(app, key, v.as_ref(), theme::FG_2);
    let chip = row![
        mark,
        t(components::cut(&name, 220.0, T_BODY, SANS), T_BODY, FG)
    ]
    .spacing(SP2)
    .align_y(Alignment::Center);
    let chip = components::boxed(container(chip).padding([SP1, SP2]), OVERLAY, LINE_2, R_L);
    // below-right of the pointer, so the drop zone under it stays visible
    iced::widget::pin(chip)
        .x(at.x + SP3)
        .y(at.y + SP3)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// The row model of the session, None when no node lists it (yet).
fn view_of(app: &App, session: &SessionKey) -> Option<SessionView> {
    if let Some((p, a)) = app.find(session) {
        let v = adapt::session_view(a, p.info_of(&a.id), p.dot_status(a), Some(p), None);
        return Some(v);
    }
    // its project not loaded yet (a node's tunnel was down): the rail's copy of the session,
    // so the header names it instead of showing a bare id
    let n = app.node(&session.node);
    let a = (n.home.cards.iter())
        .flat_map(|c| &c.assignments)
        .find(|a| a.id == session.id)?;
    let v = adapt::session_view(a, n.live.info_of(&a.id), n.live.dot_status(a), None, None);
    Some(v)
}

/// The header note of an exited session; a failed one is read-only (`key_resumes`).
fn exit_note(status: &str, code: i32) -> String {
    let reason = protoagent_protocol::format_exit_reason(code);
    if crate::termworker::key_resumes(status) {
        format!("{status} ({reason}) — press any key to resume")
    } else {
        format!("{status} ({reason}) — read-only")
    }
}

/// Pane header: the session's Header row; right: resources, or the connection when not live.
/// Restart, split, close, pin and copy id live in the palette; split and close also on keys.
#[cfg(test)]
pub(crate) fn pane_head<'a>(app: &'a App, key: &'a SessionKey) -> El<'a> {
    pane_head_with_bg(app, key, CANVAS)
}

/// Padding inside the compact project / node chips in the terminal pane header.
const CHIP_PAD: [f32; 2] = [1.0, 6.0];

/// Resolve the project name and node host for a session header.
fn session_origin<'a>(app: &'a App, key: &SessionKey) -> (&'a str, String) {
    let found = app.find(key).map(|(p, _)| p);
    let project = found
        .map(|p| p.info.name.as_str())
        .filter(|n| !n.is_empty())
        .or_else(|| app.session_ref(key).map(|(c, _)| c.name.as_str()))
        .or_else(|| {
            found.and_then(|p| {
                std::path::Path::new(&p.path)
                    .file_name()
                    .and_then(|n| n.to_str())
            })
        })
        .unwrap_or("");
    let node = app.node_host(&key.node);
    (project, node)
}

/// Small neutral metadata chip for project / node in the terminal pane header.
fn meta_chip<'a>(content: El<'a>) -> El<'a> {
    container(content)
        .padding(CHIP_PAD)
        .style(|_| container::Style {
            background: Some(theme::BTN_BG.into()),
            border: edge(theme::LINE_2, theme::R_S),
            ..Default::default()
        })
        .into()
}

fn pane_head_with_bg<'a>(app: &'a App, key: &'a SessionKey, base_bg: iced::Color) -> El<'a> {
    let id = key.id.as_str();
    let tag_idx = app.tab_color(key);
    let tag_rgb = tag_idx.and_then(theme::tag_color);
    let (project_name, node_host) = session_origin(app, key);
    let head: El = match view_of(app, key) {
        Some(v) => {
            // Variant C exited headers: stopped shows a quiet Resume button with tooltip,
            // failed shows Read-only + primary Restart; non-live states keep status text.
            // Remote node details live on the clickable node chip in the subtitle.
            let right: Option<El> = match app.ws.terms.get(key).map(|t| (&t.project, &t.conn)) {
                Some((_, Conn::Connected)) => None,
                Some((project, Conn::Exited { status, .. })) => {
                    let action = Msg::Session(SessionMsg::Restart {
                        project: project.clone(),
                        session: key.clone(),
                    });
                    if crate::termworker::key_resumes(status) {
                        let tip = components::boxed(
                            container(t(
                                "Resume session (or press any key)",
                                theme::T_CAP,
                                theme::FG_2,
                            ))
                            .padding([SP1, SP2]),
                            OVERLAY,
                            LINE_2,
                            theme::R_M,
                        );
                        Some(
                            iced::widget::tooltip(
                                btn("Resume", Kind::Normal, true, None, action),
                                tip,
                                iced::widget::tooltip::Position::Bottom,
                            )
                            .gap(SP1)
                            .snap_within_viewport(true)
                            .into(),
                        )
                    } else {
                        Some(
                            row![
                                t("Read-only", T_META, FG_3),
                                btn("Restart", Kind::Primary, true, None, action),
                            ]
                            .spacing(SP2)
                            .align_y(Alignment::Center)
                            .into(),
                        )
                    }
                }
                Some((_, Conn::Lost)) => Some(t("reconnecting…", T_BODY, FG_3).into()),
                _ => Some(t("connecting…", T_BODY, FG_3).into()),
            };
            let stopped_sig = match app.ws.terms.get(key).map(|t| &t.conn) {
                Some(Conn::Exited { status, code })
                    if v.state == crate::data::SessionState::Stopped
                        && crate::termworker::key_resumes(status) =>
                {
                    protoagent_protocol::exit_signal_name(*code)
                }
                _ => None,
            };

            let mark = components::state_mark_sized(v.state, theme::MARK_HEAD);
            let sub = theme::T_CAP;
            let mut cap = row![components::state_word_at(v.state, v.state.label(), sub)]
                .spacing(6.0)
                .align_y(Alignment::Center);
            if !v.age.is_empty() {
                cap = cap.push(t(v.age.clone(), sub, FG_3));
            }
            if let Some(sig) = stopped_sig {
                cap = cap.push(t(format!("· {sig}"), sub, FG_3));
            }
            if !v.why.is_empty() {
                cap = cap.push(fit(v.why.clone(), sub, theme::FG_2, SANS));
            }
            if !project_name.is_empty() {
                cap = cap.push(meta_chip(t(project_name, sub, theme::FG_2).into()));
            }
            if !node_host.is_empty() {
                let mut nr = row![].spacing(4.0).align_y(Alignment::Center);
                if let Some(g) = super::fleet::node_glyph(app, &key.node, 11.0, FG_3) {
                    nr = nr.push(g);
                }
                nr = nr.push(t(node_host, sub, FG_3).font(theme::MONO));
                if let Some(w) = super::fleet::where_text(app, &key.node) {
                    nr = nr.push(t(w, sub, FG_3));
                }
                let node_el: El = if !key.node.is_local() {
                    let btn: El = iced::widget::button(nr)
                        .padding(CHIP_PAD)
                        .style(|_, s| {
                            let hot = matches!(
                                s,
                                iced::widget::button::Status::Hovered
                                    | iced::widget::button::Status::Pressed
                            );
                            iced::widget::button::Style {
                                background: Some(
                                    (if hot { theme::HOVER } else { theme::BTN_BG }).into(),
                                ),
                                border: edge(theme::LINE_2, theme::R_S),
                                ..Default::default()
                            }
                        })
                        .on_press(Msg::Fleet(crate::FleetMsg::Open(key.node.clone())))
                        .into();
                    super::fleet::node_tooltip(
                        app,
                        &key.node,
                        btn,
                        iced::widget::tooltip::Position::Bottom,
                    )
                } else {
                    meta_chip(nr.into())
                };
                cap = cap.push(node_el);
            }
            let main = iced::widget::column![
                fit(v.name.clone(), theme::T_HEAD, FG, theme::SANS_SEMI),
                cap,
            ]
            .spacing(1.0);
            let mut r = row![mark, container(main).width(Length::Fill)]
                .spacing(SP3)
                .align_y(Alignment::Center);
            if let Some(x) = right {
                r = r.push(x);
            }
            r.into()
        }
        None => {
            let conn = match app.ws.terms.get(key).map(|t| &t.conn) {
                Some(Conn::Connected) => String::new(),
                Some(Conn::Exited { status, code }) => exit_note(status, *code),
                Some(Conn::Lost) => "reconnecting…".into(),
                _ => "connecting…".into(),
            };
            row![fit(id.to_string(), T_BODY, FG, SANS), t(conn, T_META, FG_3)]
                .spacing(SP3)
                .align_y(Alignment::Center)
                .into()
        }
    };
    let at = Some((key.clone(), crate::app::MenuAt::Head));
    let open = app.rail.row_menu == at;
    let menu = open.then(|| app.find(key)).flatten().map(|(p, a)| {
        let status = a.effective_status(&p.daemon_status);
        super::project::row_menu(app, p, a, &status, false)
    });
    let more = crate::w::popover(
        icon_btn_s(
            components::ICON_MORE,
            Kind::Quiet,
            Msg::View(ViewMsg::RowMenu(if open { None } else { at })),
        ),
        menu,
        Msg::View(ViewMsg::RowMenu(None)),
    );
    // Close and Delete sit on the header; the rest stays in the menu
    let acts = app.find(key).map(|(p, a)| {
        let (project, session) = (p.key(), p.key().session(&a.id));
        let close = Msg::Session(SessionMsg::Close {
            project: project.clone(),
            session: session.clone(),
        });
        let delete = Msg::Modal(ModalMsg::Delete {
            project,
            session,
            name: a.name.clone(),
        });
        row![
            icon_btn_s(components::ICON_CLOSE, Kind::Quiet, close),
            icon_btn_s(components::ICON_TRASH, Kind::Quiet, delete),
        ]
        .spacing(SP1)
    });
    let head = row![container(head).width(Length::Fill)]
        .push(acts)
        .push(more)
        .spacing(SP2)
        .align_y(Alignment::Center);
    let inner_bg = tag_idx
        .and_then(|c| theme::tab_head_bg(c, base_bg))
        .unwrap_or(base_bg);
    let bar = container(head)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding([0.0, HEAD_PAD])
        .align_y(Alignment::Center)
        .clip(true);
    match tag_rgb {
        Some(c) => {
            let accent = container(space::horizontal())
                .width(HEAD_ACCENT_W)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(c.into()),
                    ..Default::default()
                });
            container(row![accent, bar].align_y(Alignment::Center))
                .width(Length::Fill)
                .height(HEAD_H)
                .style(move |_| container::Style {
                    background: Some(inner_bg.into()),
                    ..Default::default()
                })
                .into()
        }
        None => container(bar)
            .width(Length::Fill)
            .height(HEAD_H)
            .style(move |_| container::Style {
                background: Some(inner_bg.into()),
                ..Default::default()
            })
            .into(),
    }
}

/// the theme audit reads a `Color` return type followed by a brace as a colour literal
type Hue = iced::Color;

/// A resource figure against the warn line in settings: over it amber, over twice it red.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Heat {
    Cool,
    Warn,
    Alarm,
}

impl Heat {
    pub(crate) fn of(v: f32, warn: f32) -> Self {
        if v > 2.0 * warn {
            Heat::Alarm
        } else if v > warn {
            Heat::Warn
        } else {
            Heat::Cool
        }
    }

    pub(crate) fn color(self) -> Hue {
        match self {
            Heat::Alarm => theme::ERR_T,
            Heat::Warn => theme::WAIT_T,
            Heat::Cool => FG_3,
        }
    }
}

/// GB in a `mb()` label ("20.1 GB", "512 MB"); "—" counts as 0.
pub(crate) fn ram_gb(ram: &str) -> f32 {
    let num = |s: Option<&str>| s.and_then(|n| n.parse::<f32>().ok());
    num(ram.strip_suffix(" GB"))
        .or_else(|| num(ram.strip_suffix(" MB")).map(|m| m / 1024.0))
        .unwrap_or(0.0)
}

/// Returns cached [`ComposerDefaults`] for `t`, rebuilding only when
/// `(kind, agent, args, catalog_gen)` changes.
fn cached_composer_defaults(
    app: &App,
    t: &TermScreen,
    kind: protoagent_core::agent::AgentKind,
    a: &Assignment,
) -> Arc<super::feed::ComposerDefaults> {
    let catalog_gen = app.launch.catalog_gen;
    if let Some(cached) = t.composer_defaults_cache.lock().unwrap().as_ref() {
        if cached.kind == kind
            && cached.catalog_gen == catalog_gen
            && cached.agent == a.agent
            && cached.args == a.args
        {
            return Arc::clone(&cached.defaults);
        }
    }
    let defaults = Arc::new(app.composer_defaults_for_node(&t.session.node, kind, a));
    *t.composer_defaults_cache.lock().unwrap() = Some(crate::workspace::CachedComposerDefaults {
        kind,
        agent: a.agent.clone(),
        args: a.args.clone(),
        catalog_gen,
        defaults: Arc::clone(&defaults),
    });
    defaults
}

/// Pane terminal: input goes directly to the agent TUI.
fn pane_body<'a>(app: &'a App, t: &'a TermScreen) -> El<'a> {
    let feed = app.shows_feed(&t.session);
    let found = app.find(&t.session);
    // the worker feeds only what the pane shows, once the app knows the session: before the
    // first snapshot a headless pane must not drop its feed
    if let Some((p, a)) = found {
        let feed_buf = {
            let mut s = t.shared.lock().unwrap();
            s.set_feed_view(feed);
            feed.then(|| std::sync::Arc::clone(&s.feed))
        };
        if let Some(feed_buf) = feed_buf {
            feed_buf.lock().unwrap().set_kind(p.resolved_kind(a));
        }
    }
    if feed {
        let busy = found.is_some_and(|(p, a)| {
            matches!(
                p.dot_status(a),
                crate::data::SessionState::Running | crate::data::SessionState::Waiting
            )
        });
        let kind = found.map_or(protoagent_core::agent::AgentKind::Generic, |(p, a)| {
            p.resolved_kind(a)
        });
        let defaults = found
            .map(|(_, a)| cached_composer_defaults(app, t, kind, a))
            .unwrap_or_default();
        let overlay_open = app.queue.overlay != crate::Overlay::Closed
            || app.modal.is_some()
            || app.palette.open
            || app.fl.dialog.is_some();
        let body = super::feed::feed_pane(
            t,
            busy,
            kind,
            &defaults,
            super::feed::FeedLook {
                font: app.tab_feed_font(&t.session),
                width: app.prefs.feed_width,
            },
            &app.keys.map,
            overlay_open,
        );
        return match super::fleet::hold(app, &t.session) {
            Some(h) => iced::widget::stack![body, h].into(),
            None => body,
        };
    }
    // fit the grid to the actual widget area; size is sent to the PTY via the worker
    let shared = Arc::clone(&t.shared);
    let id = t.session.clone();
    let ctrl_scroll = app.prefs.ctrl_scroll;
    let mouse_mods = app.keys.map.mouse_mods();
    let body = responsive(move |size| {
        let resized = shared.lock().unwrap().fit(size.width, size.height);
        if resized {
            crate::term_cmd(&id, crate::TermCmd::Wake);
        }
        let id = id.clone();
        // canvas defaults to 100×100 px — stretch to fill the area
        let canvas: El = iced::Element::new(
            iced::widget::canvas(TerminalWidget::new(
                Arc::clone(&shared),
                ctrl_scroll,
                mouse_mods,
            ))
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .map(move |m: TermWidgetMsg| Msg::Term(TermMsg::Widget(id.clone(), m)));
        if crate::termw::is_software_backend() {
            // tiny-skia ignores `shader` widgets; the canvas draws the grid directly
            return canvas;
        }
        // shader draws the grid; the canvas on top handles input, the hover link and the scrollbar
        let grid = iced::widget::shader(gpu::Grid {
            shared: Arc::clone(&shared),
        })
        .width(Length::Fill)
        .height(Length::Fill);
        iced::widget::stack![grid, canvas].into()
    });
    // the node's tunnel is down: the output freezes under the pane's own scrim
    if let Some(h) = super::fleet::hold(app, &t.session) {
        return iced::widget::stack![body, h].into();
    }
    // the grid runs to the pane's edge: no padding around the text
    body.into()
}

#[cfg(test)]
mod tests {
    use super::{exit_note, ram_gb, tab_label_from_view, Heat};
    use crate::data::{self, ProjectState};
    use crate::ids::{ProjectKey, SessionKey};
    use crate::{App, ProjectTab};

    #[test]
    fn heat_is_warn_over_the_line_alarm_over_twice() {
        assert_eq!(Heat::of(25.0, 25.0), Heat::Cool);
        assert_eq!(Heat::of(31.0, 25.0), Heat::Warn);
        assert_eq!(Heat::of(51.0, 25.0), Heat::Alarm);
    }

    #[test]
    fn ram_gb_reads_mb_labels() {
        assert_eq!(ram_gb("20.1 GB"), 20.1);
        assert_eq!(ram_gb("512 MB"), 0.5);
        assert_eq!(ram_gb("—"), 0.0);
    }

    #[test]
    fn a_failed_pane_does_not_offer_a_key() {
        assert_eq!(exit_note("failed", 1), "failed (1) — read-only");
        assert_eq!(exit_note("failed", -1), "failed (-1) — read-only");
        assert_eq!(exit_note("failed", -9), "failed (SIGKILL) — read-only");
        assert_eq!(exit_note("failed", 137), "failed (SIGKILL) — read-only");
        assert_eq!(exit_note("failed", -42), "failed (signal 42) — read-only");
        assert_eq!(
            exit_note("stopped", -1),
            "stopped (-1) — press any key to resume"
        );
        assert_eq!(
            exit_note("stopped", -2),
            "stopped (SIGINT) — press any key to resume"
        );
        assert_eq!(
            exit_note("stopped", 130),
            "stopped (SIGINT) — press any key to resume"
        );
        assert_eq!(
            exit_note("stopped", 0),
            "stopped (0) — press any key to resume"
        );
    }

    #[test]
    fn pipeline_tab_label_and_key() {
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../core/tests/fixtures/pipeline/run-running.json"
        );
        let run: protoagent_core::pipeline::Run =
            serde_json::from_str(&std::fs::read_to_string(dir).expect("fixture")).expect("run");
        let run_id = run.id.clone();

        let pk = ProjectKey::local("/proj");
        let mut p = ProjectState::default();
        p.info.name = "protoagent".into();
        p.run_files.insert(
            run_id.clone(),
            data::RunFiles {
                task: "feat(acp): wave 0b — AI control plane".into(),
                ..Default::default()
            },
        );
        p.runs.push(run);

        let mut app = App::default();
        app.states.insert(pk.clone(), p);

        let proj_key = SessionKey::project(&pk);
        let run_key = SessionKey::run(&pk, &run_id);

        // Plain project tab without an open run.
        assert_eq!(app.open_run_for(&proj_key), None);
        assert_eq!(
            tab_label_from_view(&app, &proj_key, None, false).0,
            "protoagent"
        );

        // Dedicated `:run:` tab always shows the run title and resolves as a pipeline tab.
        assert_eq!(
            app.open_run_for(&run_key),
            Some((pk.clone(), run_id.clone()))
        );
        assert_eq!(
            tab_label_from_view(&app, &run_key, None, false).0,
            "feat(acp): wave 0b — AI control plane"
        );

        // Project tab on Pipelines with an inline open run always shows the run title, even
        // when unfocused.
        app.runs.open_runs.insert(pk.clone(), run_id.clone());
        app.set_project_tab(pk.clone(), ProjectTab::Pipelines);
        assert_eq!(
            app.open_run_for(&proj_key),
            Some((pk.clone(), run_id.clone()))
        );
        assert_eq!(
            tab_label_from_view(&app, &proj_key, None, false).0,
            "feat(acp): wave 0b — AI control plane"
        );

        // Switching away from Pipelines restores the project tab name and key.
        app.set_project_tab(pk.clone(), ProjectTab::Sessions);
        assert_eq!(app.open_run_for(&proj_key), None);
        assert_eq!(
            tab_label_from_view(&app, &proj_key, None, false).0,
            "protoagent"
        );
    }

    #[test]
    fn tool_and_project_section_titles() {
        let pk = ProjectKey::local("/proj");
        let mut p = ProjectState::default();
        p.info.name = "protoagent".into();

        let pk_b = ProjectKey::local("/proj-b");
        let mut p_b = ProjectState::default();
        p_b.info.name = "other".into();

        let mut app = App::default();
        app.states.insert(pk.clone(), p);
        app.states.insert(pk_b.clone(), p_b);

        let files_key = SessionKey::files();
        let settings_key = SessionKey::settings();
        let config_key = SessionKey::config(&pk);
        let proj_key = SessionKey::project(&pk);
        let proj_b_key = SessionKey::project(&pk_b);
        let pr_key = crate::ids::PrKey {
            node: crate::ids::NodeId::local(),
            owner: "acme".into(),
            repo: "protoagent".into(),
            number: 42,
        };
        let pr_tab = SessionKey::pr(&pr_key);

        assert!(app.name_of(&files_key).starts_with("Files · "));
        assert_eq!(app.name_of(&settings_key), "Settings");
        assert_eq!(app.name_of(&config_key), "Config · protoagent");
        assert_eq!(app.name_of(&proj_key), "protoagent");
        assert_eq!(app.name_of(&pr_tab), "PR #42");

        for (tab, expected) in [
            (ProjectTab::Sessions, "protoagent"),
            (ProjectTab::Roles, "Roles · protoagent"),
            (ProjectTab::Pipelines, "Pipelines · protoagent"),
            (ProjectTab::Config, "Config · protoagent"),
        ] {
            app.set_project_tab(pk.clone(), tab);
            assert_eq!(
                tab_label_from_view(&app, &proj_key, None, false).0,
                expected
            );
            // A second project keeps its own tab independently.
            assert_eq!(
                tab_label_from_view(&app, &proj_b_key, None, false).0,
                "other"
            );
        }

        // Two projects can have independent sections and inline open runs simultaneously.
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../core/tests/fixtures/pipeline/run-running.json"
        );
        let mut run_b: protoagent_core::pipeline::Run =
            serde_json::from_str(&std::fs::read_to_string(dir).expect("fixture")).expect("run");
        let run_b_id = "run-b-1".to_string();
        run_b.id = run_b_id.clone();
        let st_b = app.states.get_mut(&pk_b).unwrap();
        st_b.run_files.insert(
            run_b_id.clone(),
            data::RunFiles {
                task: "second project run".into(),
                ..Default::default()
            },
        );
        st_b.runs.push(run_b);
        app.set_project_tab(pk.clone(), ProjectTab::Roles);
        app.set_project_tab(pk_b.clone(), ProjectTab::Pipelines);
        app.runs.open_runs.insert(pk_b.clone(), run_b_id.clone());
        assert_eq!(app.name_of(&proj_key), "Roles · protoagent");
        assert_eq!(app.name_of(&proj_b_key), "second project run");
        assert_eq!(app.open_run_for(&proj_key), None);
        assert_eq!(app.open_run_for(&proj_b_key), Some((pk_b, run_b_id)));
    }
}
