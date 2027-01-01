//! What the app can do and where it listens: `Group`, `Ctx`, `Action` and its preset chords.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Nav,
    Selected,
    Peek,
    Pr,
    App,
    Window,
    Panes,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Nav => "Navigate",
            Group::Selected => "Selected session",
            Group::Peek => "Peek",
            Group::Pr => "Pull requests",
            Group::App => "App",
            Group::Window => "Window",
            Group::Panes => "Panes and tabs",
        }
    }
}

/// Where the key was pressed: decides which actions listen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ctx {
    /// A terminal has the keys: a chord without Ctrl, Alt or Cmd is never the app's.
    Terminal,
    /// Any other screen.
    Screen,
    /// The queue overlay.
    Queue,
    /// The peek overlay.
    Peek,
    /// The PR screen: the keys act on its selected row.
    Pr,
}

pub(super) use Ctx::{
    Peek as InPeek, Pr as InPr, Queue as InQueue, Screen as InScreen, Terminal as InTerm,
};

pub(super) const EVERYWHERE: &[Ctx] = &[InTerm, InScreen, InQueue, InPeek, InPr];
/// Off in the terminal: the agent owns the key there.
pub(super) const OFF_TERMINAL: &[Ctx] = &[InScreen, InQueue, InPeek, InPr];
/// Acts on the selected session: in peek and on a PR row the focused thing owns the key.
pub(super) const ON_SCREEN: &[Ctx] = &[InScreen, InQueue];
/// Acts on what lies under an overlay (panes, tabs), so an overlay takes it.
pub(super) const NO_OVERLAY: &[Ctx] = &[InTerm, InScreen, InPr];

/// Declares `Action`, `ALL` in table order and the config ids from one list, so an action
/// cannot be missing from `ALL` (it would never get chords) or lack an id.
macro_rules! actions {
    ($($variant:ident = $id:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Action {
            $($variant,)*
        }

        /// Table order: the `?` sheet and Settings list actions in it. `ALL[a as usize] == a`.
        pub const ALL: &[Action] = &[$(Action::$variant,)*];

        impl Action {
            /// The name in the config (`ui.json`, `keys.bind`): stable, never rename one.
            pub fn id(self) -> &'static str {
                match self {
                    $(Action::$variant => $id,)*
                }
            }

            pub fn from_id(id: &str) -> Option<Action> {
                ALL.iter().copied().find(|a| a.id() == id)
            }
        }
    };
}

actions! {
    SessionPrev = "session_prev",
    SessionNext = "session_next",
    SessionByNumber = "session_by_number",
    NextNeedsMe = "next_needs_me",
    PrevNeedsMe = "prev_needs_me",
    Queue = "queue",
    SessionPrs = "session_prs",
    OpenPeek = "open_peek",
    OpenTerminal = "open_terminal",
    ToggleInspector = "toggle_inspector",
    Close = "close",
    PickAnswer = "pick_answer",
    SendReply = "send_reply",
    Merge = "merge",
    Review = "review",
    SendCiLog = "send_ci_log",
    OpenPr = "open_pr",
    NewTerminal = "new_terminal",
    NewSession = "new_session",
    Projects = "projects",
    Search = "search",
    StartRun = "start_run",
    KeySheet = "key_sheet",
    OpenSettings = "open_settings",
    ToggleRail = "toggle_rail",
    ToggleFiles = "toggle_files",
    ZoomIn = "zoom_in",
    ZoomOut = "zoom_out",
    ZoomReset = "zoom_reset",
    WindowZoomIn = "window_zoom_in",
    WindowZoomOut = "window_zoom_out",
    WindowZoomReset = "window_zoom_reset",
    SplitRight = "split_right",
    SplitDown = "split_down",
    ClosePane = "close_pane",
    CloseSession = "close_session",
    TabNext = "tab_next",
    TabPrev = "tab_prev",
    FocusLeft = "focus_left",
    FocusRight = "focus_right",
    FocusUp = "focus_up",
    FocusDown = "focus_down",
    SessionNextGlobal = "session_next_global",
    SessionPrevGlobal = "session_prev_global",
    Copy = "copy",
    Paste = "paste",
}

pub(super) const COUNT: usize = ALL.len();

use Action::*;

impl Action {
    pub fn what(self) -> &'static str {
        match self {
            SessionPrev => "previous session",
            SessionNext => "next session",
            SessionByNumber => "session by number",
            NextNeedsMe => "next that needs you",
            PrevNeedsMe => "previous that needs you",
            Queue => "queue",
            SessionPrs => "pull requests of the session",
            OpenPeek => "peek",
            OpenTerminal => "open its terminal",
            ToggleInspector => "show / hide inspector",
            Close => "close",
            PickAnswer => "pick an answer",
            SendReply => "send the reply",
            Merge => "merge",
            Review => "review",
            SendCiLog => "send CI log to agent",
            OpenPr => "open",
            NewTerminal => "new terminal in this project",
            NewSession => "new session: agent and settings",
            Projects => "projects: open, browse or create",
            Search => "search",
            StartRun => "run the pipeline with the typed task",
            KeySheet => "this list",
            OpenSettings => "settings & shortcuts",
            ToggleRail => "show / hide sessions rail",
            ToggleFiles => "show / hide file browser",
            ZoomIn => "zoom in tab (or window)",
            ZoomOut => "zoom out tab (or window)",
            ZoomReset => "reset zoom of tab (or window)",
            WindowZoomIn => "zoom in window",
            WindowZoomOut => "zoom out window",
            WindowZoomReset => "reset window zoom",
            SplitRight => "split pane right",
            SplitDown => "split pane down",
            ClosePane => "close pane (agent keeps running)",
            CloseSession => "close session (stop & hide to History)",
            TabNext => "next tab",
            TabPrev => "previous tab",
            FocusLeft => "focus pane on the left",
            FocusRight => "focus pane on the right",
            FocusUp => "focus pane above",
            FocusDown => "focus pane below",
            SessionNextGlobal => "next session (terminal: open panes)",
            SessionPrevGlobal => "previous session (terminal: open panes)",
            Copy => "copy terminal selection",
            Paste => "paste into terminal",
        }
    }

    pub fn group(self) -> Group {
        match self {
            SessionPrev | SessionNext | SessionByNumber | NextNeedsMe | PrevNeedsMe | Queue
            | SessionPrs => Group::Nav,
            OpenPeek | OpenTerminal | ToggleInspector | Close => Group::Selected,
            PickAnswer | SendReply => Group::Peek,
            Merge | Review | SendCiLog | OpenPr => Group::Pr,
            NewTerminal | NewSession | Projects | Search | StartRun | KeySheet => Group::App,
            OpenSettings | ToggleRail | ToggleFiles | ZoomIn | ZoomOut | ZoomReset
            | WindowZoomIn | WindowZoomOut | WindowZoomReset => Group::Window,
            SplitRight | SplitDown | ClosePane | CloseSession | TabNext | TabPrev | FocusLeft
            | FocusRight | FocusUp | FocusDown | SessionNextGlobal | SessionPrevGlobal | Copy
            | Paste => Group::Panes,
        }
    }

    /// Where the action listens.
    pub fn ctxs(self) -> &'static [Ctx] {
        match self {
            SessionByNumber | NextNeedsMe | PrevNeedsMe | Queue | SessionPrs | ToggleInspector
            | NewTerminal | NewSession | Projects | Search | ZoomIn | ZoomOut | ZoomReset
            | WindowZoomIn | WindowZoomOut | WindowZoomReset => EVERYWHERE,
            SessionPrev | SessionNext | Close | KeySheet => OFF_TERMINAL,
            OpenPeek | OpenTerminal => ON_SCREEN,
            // the Pipelines tab; its editor reads the key itself, also in a workspace tab
            StartRun => &[InScreen],
            PickAnswer | SendReply => &[InPeek],
            Merge | Review | SendCiLog | OpenPr => &[InPr],
            OpenSettings | ToggleRail | ToggleFiles | TabNext | TabPrev | SessionNextGlobal
            | SessionPrevGlobal => NO_OVERLAY,
            SplitRight | SplitDown | ClosePane | CloseSession | FocusLeft | FocusRight
            | FocusUp | FocusDown | Copy | Paste => &[InTerm],
        }
    }

    /// The action takes a number (`Digit` chords): the editor changes only its modifiers.
    pub fn takes_digit(self) -> bool {
        parse_preset(self.linux())
            .iter()
            .any(|c| c.key == KeyName::Digit)
    }

    /// The Linux chords, in the config form (`Chord::parse`).
    pub(super) fn linux(self) -> &'static [&'static str] {
        match self {
            SessionPrev => &["Alt+Up"],
            SessionNext => &["Alt+Down"],
            SessionByNumber => &["Ctrl+Digit"],
            NextNeedsMe => &["Ctrl+Shift+J"],
            PrevNeedsMe => &["Ctrl+Shift+K"],
            Queue => &["Ctrl+Shift+Q"],
            SessionPrs => &["Ctrl+Shift+P"],
            OpenPeek => &["Space"],
            OpenTerminal => &["Enter"],
            ToggleInspector => &["Ctrl+I"],
            Close => &["Esc"],
            PickAnswer => &["Digit"],
            SendReply => &["Enter"],
            Merge => &["M"],
            Review => &["R"],
            SendCiLog => &["L"],
            OpenPr => &["Enter"],
            NewTerminal => &["Ctrl+T"],
            NewSession => &["Ctrl+N"],
            Projects => &["Ctrl+Shift+N"],
            Search => &["Ctrl+P"],
            StartRun => &["Ctrl+Enter"],
            KeySheet => &["?"],
            OpenSettings => &["Ctrl+,"],
            ToggleRail => &["Ctrl+B"],
            ToggleFiles => &["Ctrl+Shift+F"],
            ZoomIn => &["Ctrl+=", "Ctrl++"],
            ZoomOut => &["Ctrl+-"],
            ZoomReset => &["Ctrl+0"],
            WindowZoomIn => &["Ctrl+Shift+="],
            WindowZoomOut => &["Ctrl+Shift+-"],
            WindowZoomReset => &["Ctrl+Shift+0"],
            // Warp layout (Linux): Ctrl+Shift+D/E split, W closes the pane
            SplitRight => &["Ctrl+Shift+D"],
            SplitDown => &["Ctrl+Shift+E"],
            ClosePane => &["Ctrl+W", "Ctrl+Shift+W"],
            CloseSession => &["Ctrl+Alt+W"],
            TabNext => &["Ctrl+Tab", "Ctrl+PageDown"],
            TabPrev => &["Ctrl+Shift+Tab", "Ctrl+PageUp"],
            FocusLeft => &["Alt+Left"],
            FocusRight => &["Alt+Right"],
            FocusUp => &["Alt+Up"],
            FocusDown => &["Alt+Down"],
            SessionNextGlobal => &["Alt+Shift+Down"],
            SessionPrevGlobal => &["Alt+Shift+Up"],
            Copy => &["Ctrl+Shift+C"],
            Paste => &["Ctrl+Shift+V"],
        }
    }
}
