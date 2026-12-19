//! OS windows (VS Code's auxiliary windows): the main window, and windows a group was moved to.
//! Such a window shows only its groups (`views::terminal::window_view`). The workspace owns
//! the groups (`workspace::Win`); this keeps which OS windows are open and keeps them in step
//! with it (`sync_windows`): a window whose groups are gone closes, a closed one gives its
//! tabs back to the main window.

use crate::workspace::{At, Group, Win};
use crate::*;
use iced::window;

#[derive(Debug, Clone)]
enum PendingWindow {
    MoveGroup(At),
    OpenTab(SessionKey),
}

#[derive(Debug, Default)]
pub struct OsWindows {
    /// the main window, once open
    pub main: Option<window::Id>,
    /// the other windows that are open
    pub open: std::collections::BTreeSet<window::Id>,
    /// the OS window that currently has keyboard focus
    pub focused: Win,
    /// groups or tabs waiting for their window to open, by the window
    pending: std::collections::BTreeMap<window::Id, PendingWindow>,
}

impl OsWindows {
    /// The workspace's name for an OS window.
    pub fn win(&self, id: window::Id) -> Win {
        if Some(id) == self.main {
            Win::Main
        } else {
            Win::Os(id)
        }
    }
}

/// A group's window: the main window's size, its own title.
pub(crate) fn settings() -> window::Settings {
    window::Settings {
        size: iced::Size::new(900.0, 640.0),
        exit_on_close_request: false,
        ..crate::app::window_settings()
    }
}

impl App {
    /// The main window at start.
    pub(crate) fn open_main() -> Task<Msg> {
        let (_, open) = window::open(crate::app::window_settings());
        open.map(|id| Msg::Window(WindowMsg::MainOpened(id)))
    }

    /// Open a window for the group at `at`; it moves in once the window is there.
    pub(crate) fn move_to_new_window(&mut self, at: At) -> Task<Msg> {
        self.tab_drag.menu = None;
        let (id, open) = window::open(settings());
        self.os.pending.insert(id, PendingWindow::MoveGroup(at));
        open.map(|id| Msg::Window(WindowMsg::Opened(id)))
    }

    /// Open `session` in a reusable auxiliary OS window without touching the main window's
    /// active screen. If already open in an auxiliary window, focuses and raises that window.
    /// If open in the main window, detaches only that tab into a new auxiliary window.
    pub(crate) fn open_tab_in_window(&mut self, session: SessionKey) -> Task<Msg> {
        if let Some((at, idx)) = self.ws.locate(&session) {
            if let Win::Os(win_id) = at.win {
                self.ws.activate(at, idx);
                return window::gain_focus(win_id);
            }
            self.ws.close_session(&session);
            self.screen_after_move();
        }
        if self
            .os
            .pending
            .values()
            .any(|p| matches!(p, PendingWindow::OpenTab(k) if k == &session))
        {
            return Task::none();
        }
        let (id, open) = window::open(settings());
        self.os.pending.insert(id, PendingWindow::OpenTab(session));
        open.map(|id| Msg::Window(WindowMsg::Opened(id)))
    }

    /// `window_opened` for a window the test made up: `window::open` needs a running event loop.
    #[cfg(test)]
    pub(crate) fn window_opened_for_test(&mut self, id: window::Id, at: At) -> Task<Msg> {
        self.os.pending.clear();
        self.os.pending.insert(id, PendingWindow::MoveGroup(at));
        self.window_opened(id)
    }

    /// Opens an auxiliary window for `session` in tests without a running event loop.
    #[cfg(test)]
    pub(crate) fn open_tab_window_for_test(
        &mut self,
        id: window::Id,
        session: SessionKey,
    ) -> Task<Msg> {
        if let Some((at, idx)) = self.ws.locate(&session) {
            if matches!(at.win, Win::Os(_)) {
                self.ws.activate(at, idx);
                return Task::none();
            }
            self.ws.close_session(&session);
            self.screen_after_move();
        }
        self.os.pending.insert(id, PendingWindow::OpenTab(session));
        self.window_opened(id)
    }

    /// A window opened: the group or tab waiting for it moves in; without one it closes again.
    pub(crate) fn window_opened(&mut self, id: window::Id) -> Task<Msg> {
        self.os.open.insert(id);
        match self.os.pending.remove(&id) {
            Some(PendingWindow::MoveGroup(at)) => {
                if let Some(grp) = self.ws.take_group(at) {
                    self.ws.adopt(Win::Os(id), grp);
                    self.os.focused = Win::Os(id);
                    self.screen_after_move();
                    Task::none()
                } else {
                    self.sync_windows()
                }
            }
            Some(PendingWindow::OpenTab(session)) => {
                self.ws.adopt(Win::Os(id), Group::new(session));
                self.os.focused = Win::Os(id);
                Task::none()
            }
            None => self.sync_windows(),
        }
    }

    /// The main window lost its last group to another window: it shows what it showed before
    /// the terminals.
    fn screen_after_move(&mut self) {
        if self.screen == Screen::Terminal && self.ws.area(Win::Main).is_none() {
            self.screen = Screen::Home;
        }
    }

    /// A window's close button: the main one quits the app, another gives its tabs back.
    pub(crate) fn window_close(&mut self, id: window::Id) -> Task<Msg> {
        match self.os.win(id) {
            Win::Main => Task::done(Msg::Window(WindowMsg::Close)),
            win => {
                self.ws.merge_into_main(win);
                self.os.open.remove(&id);
                if self.os.focused == win {
                    self.os.focused = Win::Main;
                }
                window::close(id)
            }
        }
    }

    /// A window got the OS focus: its focused group takes the keys.
    pub(crate) fn window_focused(&mut self, id: window::Id) {
        let win = self.os.win(id);
        self.os.focused = win;
        self.ws.focus_window(win);
    }

    /// Close the windows whose groups are gone (their last tab closed or moved away).
    pub(crate) fn sync_windows(&mut self) -> Task<Msg> {
        let gone: Vec<window::Id> = (self.os.open.iter())
            .filter(|id| !self.os.pending.contains_key(id))
            .filter(|id| self.ws.area(Win::Os(**id)).is_none())
            .copied()
            .collect();
        for id in &gone {
            self.os.open.remove(id);
            if self.os.focused == Win::Os(*id) {
                self.os.focused = Win::Main;
            }
        }
        Task::batch(gone.into_iter().map(window::close))
    }

    /// The title of a window: a group's window names its shown session (or active editor file).
    pub(crate) fn window_title(&self, id: window::Id) -> String {
        match self.os.win(id) {
            Win::Main => "protoagent".into(),
            win => match (self.ws.area(win))
                .and_then(|g| g.grid.get(g.focus))
                .and_then(|grp| grp.key())
            {
                Some(k) if k == &SessionKey::files() => match self.files.editor.active_tab() {
                    Some(tab) => format!("{} — protoagent", tab.name),
                    None => "Files — protoagent".into(),
                },
                Some(k) => format!("{} — protoagent", self.name_of(k)),
                None => "protoagent".into(),
            },
        }
    }
}
