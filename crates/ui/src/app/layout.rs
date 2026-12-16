//! Window layout: which side panels are open, their widths, dragging their borders.

use crate::*;

/// Layout messages, `Msg::Layout`.
#[derive(Debug, Clone)]
pub enum LayoutMsg {
    ToggleRail,
    ToggleInspector,
    /// Some(true): dragging the left panel border, Some(false): the right, None: released
    PanelDrag(Option<bool>),
    /// Dragging the file browser split divider.
    /// the cursor moved while a border is dragged
    Resize(iced::Point),
    WindowResized(f32),
}

/// Side panels and the window width; `ui.json` keeps the open flags and the widths.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub rail_open: bool,
    pub inspector_open: bool,
    /// left panel width and whether its border is being dragged
    pub rail_w: f32,
    pub insp_w: f32,
    pub panel_drag: Option<bool>,
    pub window_w: f32,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            rail_open: true,
            inspector_open: true,
            rail_w: views::RAIL_W,
            insp_w: views::INSPECTOR_W,
            panel_drag: None,
            window_w: 1440.0,
        }
    }
}

impl App {
    pub(crate) fn handle_layout(&mut self, msg: LayoutMsg) -> Task<Msg> {
        let l = &mut self.layout;
        match msg {
            LayoutMsg::ToggleRail => l.rail_open = !l.rail_open,
            LayoutMsg::ToggleInspector => l.inspector_open = !l.inspector_open,
            LayoutMsg::WindowResized(w) => l.window_w = w,
            LayoutMsg::Resize(p) => match l.panel_drag {
                Some(true) => l.rail_w = p.x.clamp(160.0, 520.0),
                Some(false) => l.insp_w = (l.window_w - p.x).clamp(220.0, 640.0),
                None => {}
            },
            LayoutMsg::PanelDrag(side) => {
                l.panel_drag = side;
                // the shell's mouse release: a project drag released outside any header is
                // cancelled, a session drag ends (its order is saved on the next Tick)
                self.rail.drag.proj = None;
                self.rail.drag.proj_drop = None;
                self.rail.drag.sess = None;
                self.tab_drag.tab = None;
                self.tab_drag.over = None;
                self.tab_drag.menu = None;
                self.tab_drag.at = None;
                self.files.drag = super::files::FileDrag::Idle;
                self.files.editor.dragging_divider = None;
            }
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each `LayoutMsg` changes `App::layout` alone; of `ui.json`, only the layout keys.
    #[test]
    fn layout_msgs_touch_only_the_layout() {
        use LayoutMsg::*;
        type Change = fn(&mut app::Layout);
        let at = |x| Resize(iced::Point::new(x, 0.0));
        let cases: [(Vec<LayoutMsg>, Change); 6] = [
            (vec![ToggleRail], |l| l.rail_open = false),
            (vec![ToggleInspector], |l| l.inspector_open = false),
            (vec![WindowResized(1000.0)], |l| l.window_w = 1000.0),
            (vec![PanelDrag(Some(true))], |l| l.panel_drag = Some(true)),
            (
                vec![PanelDrag(Some(true)), at(300.0), PanelDrag(None)],
                |l| l.rail_w = 300.0,
            ),
            (
                vec![PanelDrag(Some(false)), at(1040.0), PanelDrag(None)],
                |l| l.insp_w = 400.0,
            ),
        ];
        for (msgs, change) in cases {
            let mut app = App::default();
            let before = app.ui_state();
            let mut want = app.layout.clone();
            change(&mut want);
            for m in &msgs {
                let _ = app.update(Msg::Layout(m.clone()));
            }
            assert_eq!(app.layout, want, "{msgs:?}");
            let ui = app.ui_state();
            let rest = UiState {
                rail_open: before.rail_open,
                inspector_open: before.inspector_open,
                rail_w: before.rail_w,
                insp_w: before.insp_w,
                ..ui
            };
            assert_eq!(rest, before, "{msgs:?}");
        }
    }
}
