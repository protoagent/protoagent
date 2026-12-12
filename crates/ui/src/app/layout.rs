//! Window layout: which side panels are open, their widths, dragging their borders.

use crate::*;

/// File browser dock beside the workspace: hidden or split. Full width is its own screen,
/// `Screen::Files`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilesDock {
    #[default]
    Closed,
    Split,
}

/// Layout messages, `Msg::Layout`.
#[derive(Debug, Clone)]
pub enum LayoutMsg {
    ToggleRail,
    ToggleInspector,
    /// Some(true) — тянем границу левой панели, Some(false) — правой, None — отпустили
    PanelDrag(Option<bool>),
    /// Dragging the file browser split divider.
    FilesDrag(bool),
    /// the cursor moved while a border is dragged
    Resize(iced::Point),
    WindowResized(f32),
}

/// Side panels and the window width; `ui.json` keeps the open flags and the widths.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub rail_open: bool,
    pub inspector_open: bool,
    /// ширина левой панели и идёт ли перетаскивание её границы
    pub rail_w: f32,
    pub insp_w: f32,
    pub files_w: f32,
    pub panel_drag: Option<bool>,
    pub files_drag: bool,
    pub window_w: f32,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            rail_open: true,
            inspector_open: true,
            rail_w: views::RAIL_W,
            insp_w: views::INSPECTOR_W,
            files_w: 460.0,
            panel_drag: None,
            files_drag: false,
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
            LayoutMsg::FilesDrag(on) => l.files_drag = on,
            LayoutMsg::Resize(p) => {
                if l.files_drag {
                    let left = if l.rail_open { l.rail_w + 5.0 } else { 0.0 };
                    l.files_w = (p.x - left).clamp(240.0, (l.window_w - left - 260.0).max(260.0));
                } else {
                    match l.panel_drag {
                        Some(true) => l.rail_w = p.x.clamp(160.0, 520.0),
                        Some(false) => l.insp_w = (l.window_w - p.x).clamp(220.0, 640.0),
                        None => {}
                    }
                }
            }
            LayoutMsg::PanelDrag(side) => {
                l.panel_drag = side;
                l.files_drag = false;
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
            }
        }
        Task::none()
    }
}
