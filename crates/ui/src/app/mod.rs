//! `App::handle` split by domain: each module handles its group of `Msg` variants.

mod config;
mod daemon;
#[cfg(test)]
pub(crate) use daemon::SAFETY_TICKS;
mod drag;
pub mod favicon;
pub use favicon::host as favicon_host;
mod files;
mod fleet;
pub use fleet::{NodeClientFilter, NodeConfigStatus, NodeLoad};
mod gh;
pub use gh::gh_problem_title;
mod keys;
pub(crate) use keys::is_project_search_chord;
mod launch;
mod layout;
mod modal;
mod nav;
mod palette;
mod panes;
mod pr_viewer;
mod prs;
mod roles;
mod runs;
mod sessions;
mod subscription;
#[cfg(test)]
pub(crate) use subscription::tick_interval;
pub(crate) mod term;
mod ui_state;
mod view;
mod window;
pub(crate) mod windows;
pub(crate) use windows::OsWindows;

pub(crate) use config::{ConfigMsg, ConfigSection, ConfigUi, NewTemplateKind};
pub(crate) use daemon::{DaemonMsg, NodeView};
pub(crate) use drag::{DragMsg, RailUi};
pub(crate) use files::{
    can_format_config, open_url_msg, DiffOverlay, DiffViewMode, EditorDivider, EditorMsg, FileDrag,
    FilesMsg, FilesUi, InlineAction, OpenFileTab, ReturnDest, TabBody, TextDoc, ThumbKey,
};
#[cfg(test)]
pub(crate) use files::{lock_editor_focus, LoadedFile};
#[cfg(test)]
pub(crate) use fleet::FolderBrowser;
pub(crate) use fleet::{
    AddNode, Dialog, FleetMsg, FleetUi, NewProjectForm, ADD_INPUT, LOOK_INPUT, NEW_INPUT,
    PROJECTS_INPUT, PROJECT_NAME_INPUT, PROJECT_NEW_FOLDER_INPUT,
};
pub(crate) use gh::Gh;
pub(crate) use keys::{hotkey_list, KeysMsg, KeysUi, Rebind};
pub(crate) use launch::LaunchUi;
pub(crate) use layout::{Layout, LayoutMsg};
pub(crate) use modal::ModalMsg;
pub(crate) use nav::NavMsg;
#[cfg(test)]
pub(crate) use nav::STATES_MAX;
pub(crate) use palette::PaletteMsg;
pub(crate) use panes::PaneMsg;
pub(crate) use panes::TabDrag;
pub(crate) use pr_viewer::{
    FileDiffLoad, ImageDiffMode, JobLogLoad, PrTabState, PrViewerMsg, PrViewerTab, PrViewerUi,
};
pub(crate) use prs::{PrMenuAt, PrMsg, PrsUi};
pub(crate) use roles::{has_settings_arg, RoleMsg, RolesUi};
pub(crate) use runs::{
    known_profiles, task_editor_id, toml_path, OverTab, RunFilter, RunMsg, RunsUi, TaskMsg,
};
pub(crate) use sessions::{ensure_listed, ensure_unless_failed, step, SessionMsg};
pub(crate) use term::TermMsg;
pub(crate) use view::{InspectorUi, MenuAt, ViewMsg};
pub(crate) use window::{window_settings, WindowMsg};
