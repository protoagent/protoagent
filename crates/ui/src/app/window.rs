//! Window and OS integration: clipboard, URLs, screenshots (PROTOAGENT_UI_SHOT), restarting the UI.

use crate::*;

/// Puts text on the system clipboard. The `arboard::Clipboard` lives as long as the app: on
/// X11/XWayland its owner serves the text, and dropping the last one loses it without a
/// clipboard manager (GNOME Wayland has none).
pub(crate) fn set_clipboard(text: String) -> bool {
    static CB: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);
    let mut cb = CB.lock().unwrap();
    if cb.is_none() {
        *cb = arboard::Clipboard::new().ok();
    }
    cb.as_mut().is_some_and(|c| c.set_text(text).is_ok())
}

/// Puts local file paths on the OS clipboard (`NSURL` on macOS, `text/uri-list` on Linux) so
/// they can be pasted directly into Finder, file managers, or other apps.
pub(crate) fn set_clipboard_files(paths: &[std::path::PathBuf]) -> bool {
    static CB: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);
    let mut cb = CB.lock().unwrap();
    if cb.is_none() {
        *cb = arboard::Clipboard::new().ok();
    }
    cb.as_mut()
        .is_some_and(|c| c.set().file_list(paths).is_ok())
}

/// A screenshot spec's project: `@<node>:<path>` on a node, else a local path.
fn shot_key(spec: &str) -> ProjectKey {
    match spec.strip_prefix('@').and_then(|r| r.split_once(':')) {
        Some((node, path)) => ProjectKey {
            node: NodeId::new(node),
            path: path.into(),
        },
        None => ProjectKey::local(spec),
    }
}

/// Window and OS messages, `Msg::Window`.
#[derive(Debug, Clone)]
pub enum WindowMsg {
    CopyText(String, &'static str),
    OpenUrl(String),
    /// A file on a node: copied here over ssh, then opened (`OpenUrl`).
    OpenRemote(NodeId, String),
    FetchFailed(String),
    ShotNow,
    ShotTake,
    Shot(iced::window::Screenshot),
    RestartUi,
    /// the window's close button: the tunnels end first (`daemon::drop_tunnels`)
    Close,
    /// the main window opened at start
    MainOpened(iced::window::Id),
    /// a group's window opened (`App::move_to_new_window`)
    Opened(iced::window::Id),
    /// a window's close button (`App::window_close`)
    CloseRequested(iced::window::Id),
    /// a window got the OS focus
    Focused(iced::window::Id),
    /// Drag the main window from the unified macOS titlebar.
    Drag,
    /// contextual zoom in/out for the focused window (tab if terminal/feed/editor, else window)
    ZoomFocused(i32),
    /// contextual zoom reset for the focused window
    ZoomResetFocused,
    /// zoom a specific OS window's UI scale
    ZoomWindow(crate::workspace::Win, i32),
    /// reset a specific OS window's UI scale back to `prefs.scale`
    ZoomResetWindow(crate::workspace::Win),
    /// Ctrl/Cmd + mouse wheel or trackpad scroll delta for zoom
    ZoomWheel(iced::window::Id, iced::mouse::ScrollDelta),
    /// check GitHub Releases for a newer version (`force` bypasses the 1h cache)
    CheckUpdate(bool),
    UpdateChecked(
        Result<Option<protoagent_core::update::ReleaseInfo>, String>,
        bool,
    ),
    /// download and install the available release, then restart the UI
    ApplyUpdate,
    UpdateApplied(Result<protoagent_core::update::UpdateOutcome, String>),
}

impl WindowMsg {
    /// Opens `url` in the context of `node`: `file://` URLs on a remote node are fetched via
    /// [`WindowMsg::OpenRemote`], and local `file://` URLs are decoded to plain paths so `open` /
    /// `xdg-open` handle spaces and ignore `#L...` fragments.
    pub fn open_on(node: &NodeId, url: String) -> Self {
        if let Some(path) = protoagent_core::extract::file_url_path(&url) {
            if !node.is_local() {
                return Self::OpenRemote(node.clone(), path);
            }
            return Self::OpenUrl(path);
        }
        Self::OpenUrl(url)
    }
}

impl App {
    /// Shuts down active local LSP server processes and SSH tunnels right before exiting.
    pub(crate) fn shutdown_before_exit(&mut self) {
        self.files.editor.shutdown_lsp();
        crate::daemon::drop_tunnels();
    }

    pub(crate) fn handle_window(&mut self, msg: WindowMsg) -> Task<Msg> {
        match msg {
            WindowMsg::CopyText(s, label) => {
                let ok = set_clipboard(s);
                self.push_event(if ok { label } else { "clipboard unavailable" }, None);
                Task::none()
            }
            WindowMsg::OpenUrl(url) => {
                if !url.is_empty() {
                    let _ = protoagent_sys::open_url(&url);
                    self.push_event(&format!("open {url}"), None);
                }
                Task::none()
            }
            WindowMsg::OpenRemote(node, path) => {
                let host = self.node_target(&node);
                let root = self.prefs.remote_cache();
                let days = self.prefs.remote_cache_days;
                let dest = root
                    .join(node.to_string())
                    .join(path.trim_start_matches('/'));
                self.push_event(&format!("fetching {path} from {node}…"), None);
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            if days > 0 {
                                let age = std::time::Duration::from_secs(u64::from(days) * 86400);
                                prune(&root, std::time::SystemTime::now(), age);
                            }
                            fetch_remote(&node, &host, &path, &dest)
                        })
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()))
                    },
                    |r| match r {
                        Ok(local) => Msg::Window(WindowMsg::OpenUrl(local)),
                        Err(e) => Msg::Window(WindowMsg::FetchFailed(e)),
                    },
                )
            }
            WindowMsg::FetchFailed(e) => {
                self.push_event(&e, None);
                Task::none()
            }

            WindowMsg::ShotNow => {
                // PROTOAGENT_UI_SHOT_DO: state before taking the screenshot (palette, tab, modal)
                // the specs name the local node's paths and ids; `@<node>:<path>` a node's
                let pre = match std::env::var("PROTOAGENT_UI_SHOT_DO").as_deref() {
                    Ok("palette") => Task::done(Msg::Palette(PaletteMsg::Open)),
                    Ok("resources") => {
                        Task::done(Msg::View(ViewMsg::InspectorTab(InspectorTab::Resources)))
                    }
                    Ok("activity") => {
                        Task::done(Msg::View(ViewMsg::InspectorTab(InspectorTab::Activity)))
                    }
                    Ok("compact") => Task::done(Msg::Pref(PrefMsg::ToggleDensity)),
                    Ok("settings") => Task::done(Msg::Modal(ModalMsg::OpenSettings)),
                    Ok("shortcuts") => Task::done(Msg::Modal(ModalMsg::OpenSettings)).chain(
                        Task::done(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::Shortcuts))),
                    ),
                    Ok("about") => Task::done(Msg::Modal(ModalMsg::OpenSettings)).chain(
                        Task::done(Msg::Modal(ModalMsg::SettingsGo(SettingsPage::About))),
                    ),
                    Ok("queue") => Task::done(Msg::Queue(QueueMsg::Toggle)),
                    // `queue:<path>`: the queue once that project is loaded (its runs count)
                    Ok(d) if d.starts_with("queue:") => Task::done(Msg::Nav(NavMsg::OpenProject(
                        shot_key(&d["queue:".len()..]),
                    )))
                    .chain(Task::done(Msg::Queue(QueueMsg::Toggle))),
                    Ok("keys") => Task::done(Msg::Modal(ModalMsg::ToggleKeys)),
                    Ok("launch") => Task::done(Msg::View(ViewMsg::OpenLaunch)),
                    Ok(d) if d.starts_with("peek:") => Task::done(Msg::Queue(QueueMsg::Peek(
                        SessionKey::local(&d["peek:".len()..]),
                    ))),
                    // fleet: `node:<id>`, `menu:<id>`, `remove:<id>`, `add[:<host>]` (tests
                    // it), `new`
                    Ok(d) if d.starts_with("node:") || d.starts_with("menu:") => {
                        let open = Task::done(Msg::Fleet(FleetMsg::Open(NodeId::new(&d[5..]))));
                        match d.starts_with("menu:") {
                            true => open.chain(Task::done(Msg::Fleet(FleetMsg::Menu(true)))),
                            false => open,
                        }
                    }
                    Ok(d) if d.starts_with("remove:") => {
                        let id = NodeId::new(&d["remove:".len()..]);
                        Task::done(Msg::Fleet(FleetMsg::Open(id.clone())))
                            .chain(Task::done(Msg::Fleet(FleetMsg::Remove(id))))
                    }
                    Ok("add") => Task::done(Msg::Fleet(FleetMsg::AddOpen)),
                    Ok(d) if d.starts_with("add:") => {
                        let host = d["add:".len()..].to_string();
                        Task::done(Msg::Fleet(FleetMsg::AddOpen))
                            .chain(Task::done(Msg::Fleet(FleetMsg::AddHost(host))))
                            .chain(Task::done(Msg::Fleet(FleetMsg::AddTest)))
                    }
                    Ok("new") => Task::done(Msg::Fleet(FleetMsg::NewOpen)),
                    // `trust:<path>#<pipeline>`: Run on the Pipelines tab, the daemon asks to trust
                    Ok(d) if d.starts_with("trust:") => {
                        let (path, name) = d["trust:".len()..].split_once('#').unwrap_or(("", ""));
                        Task::done(Msg::Run(RunMsg::Task(crate::app::TaskMsg::Set(
                            "fixture task".into(),
                        ))))
                        .chain(Task::done(Msg::Run(RunMsg::Start {
                            project: shot_key(path),
                            pipeline: name.into(),
                            trust: false,
                        })))
                    }
                    // `pipelines:<path>[#<pipeline>]`: the Pipelines tab on that pipeline
                    Ok(d) if d.starts_with("pipelines:") => {
                        let spec = &d["pipelines:".len()..];
                        let (path, name) = spec.split_once('#').unwrap_or((spec, ""));
                        Task::done(Msg::Nav(NavMsg::OpenProject(shot_key(path))))
                            .chain(Task::done(Msg::View(ViewMsg::ProjectTab(
                                ProjectTab::Pipelines,
                            ))))
                            .chain(Task::done(Msg::Run(RunMsg::Select(name.into()))))
                    }
                    Ok(d) if d.starts_with("roles:") || d.starts_with("history:") => {
                        let (tab, path) = d.split_once(':').unwrap_or((d, ""));
                        if tab == "roles" {
                            Task::done(Msg::Nav(NavMsg::OpenProject(shot_key(path)))).chain(
                                Task::done(Msg::View(ViewMsg::ProjectTab(ProjectTab::Roles))),
                            )
                        } else {
                            Task::done(Msg::Nav(NavMsg::OpenProject(shot_key(path))))
                                .chain(Task::done(Msg::View(ViewMsg::ProjectTab(
                                    ProjectTab::Sessions,
                                ))))
                                .chain(Task::done(Msg::View(ViewMsg::SessionFilter(
                                    SessionFilter::History,
                                ))))
                        }
                    }
                    // `prs:<path>#<id>`: the PR screen of a session
                    Ok(d) if d.starts_with("prs:") => {
                        let (path, id) = d["prs:".len()..].split_once('#').unwrap_or(("", ""));
                        Task::done(Msg::Pr(PrMsg::Open {
                            project: ProjectKey::local(path),
                            session: SessionKey::local(id),
                        }))
                    }
                    // `run:<path>#<run id>`: the screen a run row opens
                    Ok(d) if d.starts_with("run:") => {
                        let (path, id) = d["run:".len()..].split_once('#').unwrap_or(("", ""));
                        Task::done(Msg::Nav(NavMsg::OpenProject(shot_key(path)))).chain(Task::done(
                            Msg::View(ViewMsg::OpenRun(shot_key(path), id.into())),
                        ))
                    }
                    // `role:<path>[#<role id>]`: the role editor, a new role without an id
                    Ok(d) if d.starts_with("role:") => {
                        let spec = &d["role:".len()..];
                        let (path, id) = spec.split_once('#').unwrap_or((spec, ""));
                        Task::done(Msg::Role(RoleMsg::Edit {
                            project: ProjectKey::local(path),
                            role: (!id.is_empty()).then(|| id.to_string()),
                        }))
                    }
                    Ok("select") => {
                        // select line 2 and highlight the link on line 4 (as Ctrl+hover)
                        if let Some(t) = self.ws.focused() {
                            let mut sh = t.shared.lock().unwrap();
                            sh.select_span(2, 2, 30);
                            sh.hover_link = sh.link_at(4, 30);
                        }
                        Task::none()
                    }
                    Ok("delete") => {
                        if let Some((p, a)) = self.inspected() {
                            self.modal = Some(modal::Kind::Delete {
                                project: p.key(),
                                session: p.key().session(&a.id),
                                name: a.name.clone(),
                            });
                        }
                        Task::none()
                    }
                    // `term:<path>#<id>[,<id>…]`: open those sessions' terminals, one tab each
                    Ok(d) if d.starts_with("term:") => {
                        let (path, ids) = d["term:".len()..].split_once('#').unwrap_or(("", ""));
                        let project = shot_key(path);
                        Task::batch(ids.split(',').map(|id| {
                            Task::done(Msg::Session(SessionMsg::OpenTerminal {
                                project: project.clone(),
                                session: project.session(id),
                            }))
                        }))
                    }
                    // `project:<path>[#<assignment id>]`: open a project (and select a session);
                    // `activity:<path>#<id>`: the same on the inspector's Activity tab
                    Ok(d) if d.starts_with("project:") || d.starts_with("activity:") => {
                        let (kind, spec) = d.split_once(':').unwrap_or((d, ""));
                        let (path, id) = spec.split_once('#').unwrap_or((spec, ""));
                        let project = shot_key(path);
                        let open = Task::done(Msg::Nav(NavMsg::OpenProject(project.clone())));
                        if id.is_empty() {
                            open
                        } else {
                            // select once the project has loaded (it resets the selection)
                            let session = project.session(id);
                            open.chain(Task::perform(
                                async {
                                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await
                                },
                                move |_| Msg::Session(SessionMsg::Select { project, session }),
                            ))
                            .chain(match kind {
                                "activity" => Task::done(Msg::View(ViewMsg::InspectorTab(
                                    InspectorTab::Activity,
                                ))),
                                _ => Task::none(),
                            })
                        }
                    }
                    _ => Task::none(),
                };
                // take screenshot after redrawing with the new state
                pre.chain(Task::perform(
                    async {
                        let ms = std::env::var("PROTOAGENT_UI_SHOT_WAIT")
                            .ok()
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(600);
                        tokio::time::sleep(std::time::Duration::from_millis(ms)).await
                    },
                    |_| Msg::Window(WindowMsg::ShotTake),
                ))
            }
            WindowMsg::RestartUi => {
                self.save_ui_sync();
                // the new process restores tabs from ui.json; agents live in the daemon
                match std::env::current_exe().and_then(|exe| {
                    use std::os::unix::process::CommandExt;
                    std::process::Command::new(installed(exe))
                        .process_group(0)
                        .spawn()
                }) {
                    Ok(_) => {
                        self.shutdown_before_exit();
                        iced::exit()
                    }
                    Err(e) => {
                        self.push_event(&format!("restart UI: {e}"), None);
                        Task::none()
                    }
                }
            }
            WindowMsg::ShotTake => (self.os.main)
                .map_or_else(Task::none, iced::window::screenshot)
                .map(|m| Msg::Window(WindowMsg::Shot(m))),
            WindowMsg::Shot(s) => {
                if let Ok(path) = std::env::var("PROTOAGENT_UI_SHOT") {
                    save_ppm(&path, &s);
                }
                self.save_ui_sync();
                self.shutdown_before_exit();
                iced::exit()
            }
            WindowMsg::MainOpened(id) => {
                self.os.main = Some(id);
                if protoagent_sys::IS_MACOS {
                    iced::window::run(id, |win| {
                        if let Ok(handle) = win.window_handle() {
                            if let raw_window_handle::RawWindowHandle::AppKit(h) = handle.as_raw() {
                                // SAFETY: `iced::window::run` invokes this callback on the main
                                // thread with a live `NSView` handle for the open window.
                                unsafe {
                                    protoagent_sys::configure_macos_titlebar(h.ns_view.as_ptr());
                                }
                            }
                        }
                    })
                    .discard()
                } else {
                    Task::none()
                }
            }
            WindowMsg::Opened(id) => self.window_opened(id),
            WindowMsg::CloseRequested(id) => self.window_close(id),
            WindowMsg::Focused(id) => {
                self.window_focused(id);
                Task::none()
            }
            WindowMsg::Drag => {
                let Some(id) = self.os.main else {
                    return Task::none();
                };
                if is_titlebar_double_click(
                    &mut self.os.last_titlebar_press,
                    std::time::Instant::now(),
                ) {
                    iced::window::toggle_maximize(id)
                } else {
                    iced::window::drag(id)
                }
            }
            WindowMsg::ZoomFocused(delta) => {
                self.zoom_in_window(self.os.focused, delta);
                Task::none()
            }
            WindowMsg::ZoomResetFocused => {
                self.reset_zoom_in_window(self.os.focused);
                Task::none()
            }
            WindowMsg::ZoomWindow(win, delta) => {
                self.zoom_window(win, delta);
                Task::none()
            }
            WindowMsg::ZoomResetWindow(win) => {
                self.reset_window_zoom(win);
                Task::none()
            }
            WindowMsg::ZoomWheel(id, delta) => {
                if self.keys.zoom_wheel_win != Some(id) {
                    self.keys.zoom_wheel_accum.reset();
                    self.keys.zoom_wheel_win = Some(id);
                }
                let steps = match delta {
                    iced::mouse::ScrollDelta::Lines { y, .. } => {
                        if !y.is_finite() || y.abs() < 0.01 {
                            0
                        } else {
                            self.keys.zoom_wheel_accum.reset();
                            if y > 0.0 {
                                1
                            } else {
                                -1
                            }
                        }
                    }
                    iced::mouse::ScrollDelta::Pixels { y, .. } => self
                        .keys
                        .zoom_wheel_accum
                        .push(y / protoagent_ui_lib::scroll::ZOOM_WHEEL_PX),
                };
                if steps != 0 {
                    let win = self.os.win(id);
                    self.zoom_in_window(win, steps);
                }
                Task::none()
            }
            WindowMsg::Close => {
                self.save_ui_sync();
                self.shutdown_before_exit();
                iced::exit()
            }
            WindowMsg::CheckUpdate(force) => {
                if self.update.busy {
                    return Task::none();
                }
                self.update.busy = true;
                if force {
                    self.update.note = Some("Checking for updates…".into());
                }
                perform(
                    move || {
                        protoagent_core::update::check_latest_cached(
                            protoagent_protocol::VERSION,
                            force,
                        )
                        .map_err(|e| format!("{e:#}"))
                    },
                    move |r| Msg::Window(WindowMsg::UpdateChecked(r, force)),
                )
            }
            WindowMsg::UpdateChecked(res, manual) => {
                self.update.busy = false;
                match res {
                    Ok(Some(rel)) => {
                        self.update.note = None;
                        let is_new =
                            self.update.available.as_ref().map(|r| &r.tag) != Some(&rel.tag);
                        if is_new {
                            self.push_event(&format!("update available: {}", rel.tag), None);
                        }
                        self.update.available = Some(rel);
                    }
                    Ok(None) => {
                        self.update.available = None;
                        if manual {
                            self.update.note = Some("Up to date".into());
                            self.push_event(
                                &format!("up to date ({})", protoagent_protocol::VERSION),
                                None,
                            );
                        }
                    }
                    Err(e) => {
                        if manual {
                            self.update.note = Some(format!("Update check failed: {e}"));
                            self.push_event(&format!("update check failed: {e}"), None);
                        }
                    }
                }
                Task::none()
            }
            WindowMsg::ApplyUpdate => {
                if self.update.busy {
                    return Task::none();
                }
                let tag = self.update.available.as_ref().map(|r| r.tag.clone());
                self.update.busy = true;
                self.update.note = Some("Downloading update…".into());
                perform(
                    move || {
                        protoagent_core::update::apply_update(tag.as_deref())
                            .map_err(|e| format!("{e:#}"))
                    },
                    |r| Msg::Window(WindowMsg::UpdateApplied(r)),
                )
            }
            WindowMsg::UpdateApplied(res) => {
                self.update.busy = false;
                match res {
                    Ok(protoagent_core::update::UpdateOutcome::Updated { tag }) => {
                        self.update.available = None;
                        self.update.note = Some(format!("Updated to {tag}, restarting…"));
                        self.push_event(&format!("updated to {tag}"), None);
                        Task::done(Msg::Window(WindowMsg::RestartUi))
                    }
                    Ok(protoagent_core::update::UpdateOutcome::UpToDate(v)) => {
                        self.update.available = None;
                        self.update.note = Some(format!("Already up to date ({v})"));
                        Task::none()
                    }
                    Ok(protoagent_core::update::UpdateOutcome::Manual { command, reason }) => {
                        let _ = set_clipboard(command.clone());
                        self.update.note = Some(format!("{reason} — copied: {command}"));
                        self.push_event(&format!("run: {command}"), None);
                        Task::none()
                    }
                    Err(e) => {
                        self.update.note = Some(format!("Update failed: {e}"));
                        self.push_event(&format!("update failed: {e}"), None);
                        Task::none()
                    }
                }
            }
        }
    }
}

/// The path to relaunch: after `install.sh` replaces the binary, Linux reports the running one
/// as `<path> (deleted)`; the new build sits at `<path>`.
fn installed(exe: std::path::PathBuf) -> std::path::PathBuf {
    match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(p) => p.into(),
        None => exe,
    }
}

/// Window RGBA screenshot → dependency-free PPM (P6); converted to PNG externally.
fn save_ppm(path: &str, s: &iced::window::Screenshot) {
    let (w, h) = (s.size.width as usize, s.size.height as usize);
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    for px in s.rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&px[..3]);
    }
    let _ = std::fs::write(path, out);
}

const TITLEBAR_DOUBLE_CLICK_WINDOW: std::time::Duration = std::time::Duration::from_millis(400);

/// Returns `true` when `now` completes a double-click on the titlebar drag area.
/// Clears the stored timestamp on match so a third rapid click starts a fresh sequence.
fn is_titlebar_double_click(
    prev: &mut Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    if prev.is_some_and(|t| now.saturating_duration_since(t) <= TITLEBAR_DOUBLE_CLICK_WINDOW) {
        *prev = None;
        true
    } else {
        *prev = Some(now);
        false
    }
}

pub fn window_settings(unified_titlebar: bool) -> iced::window::Settings {
    let _ = unified_titlebar;
    iced::window::Settings {
        size: iced::Size::new(1440.0, 900.0),
        icon: iced::window::icon::from_file_data(include_bytes!("../../assets/icon.png"), None)
            .ok(),
        // a close request ends the tunnels before the exit (`WindowMsg::Close`)
        exit_on_close_request: false,
        // Wayland app_id = the .desktop file name: the dock shows its name and icon
        #[cfg(target_os = "linux")]
        platform_specific: iced::window::settings::PlatformSpecific {
            application_id: "protoagent".into(),
            ..Default::default()
        },
        #[cfg(target_os = "macos")]
        platform_specific: iced::window::settings::PlatformSpecific {
            title_hidden: unified_titlebar,
            titlebar_transparent: unified_titlebar,
            fullsize_content_view: unified_titlebar,
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn titlebar_double_click_sequence() {
        use std::time::{Duration, Instant};

        let mut prev = None;
        let t0 = Instant::now();
        assert!(!super::is_titlebar_double_click(&mut prev, t0));
        assert!(!super::is_titlebar_double_click(
            &mut prev,
            t0 + Duration::from_millis(500)
        ));
        assert!(super::is_titlebar_double_click(
            &mut prev,
            t0 + Duration::from_millis(750)
        ));
        // Third rapid click starts a fresh sequence instead of toggling again.
        assert!(!super::is_titlebar_double_click(
            &mut prev,
            t0 + Duration::from_millis(900)
        ));
    }

    /// Removes a test's temp dir when the test ends, failed assertions included.
    struct RmDir(std::path::PathBuf);
    impl Drop for RmDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    use super::installed;

    /// A daemon that reports its capabilities without `read_file` is not asked for the file:
    /// the download falls back to `ssh cat` without a request it would reject (#625).
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn download_skips_the_request_a_daemon_lacks() {
        use protoagent_protocol::{read_json, write_json, Hello, HelloAck, Response};
        let dir = std::env::temp_dir().join(format!("pa-caps-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let _rm = RmDir(dir.clone());
        let sock = dir.join("d.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let _: Hello = read_json(&mut s).expect("hello");
            let ack = HelloAck {
                proto: protoagent_protocol::PROTO_VERSION,
                server: "new".into(),
                caps: Some(vec![protoagent_protocol::cap::LINEAR.into()]),
            };
            write_json(&mut s, &ack).expect("ack");
            // any request that arrives is one the client should have skipped
            if let Ok::<serde_json::Value, _>(req) = read_json(&mut s) {
                let err = Response {
                    id: req["id"].as_u64().unwrap_or(0),
                    error: Some("read_file was asked of a daemon that lacks it".into()),
                    ..Default::default()
                };
                let _ = write_json(&mut s, &err);
            }
        });
        let mut conn = protoagent_protocol::client::Connection::connect_to(&sock).expect("connect");
        let mut out = std::fs::File::create(dir.join("out")).expect("out");
        let got = super::read_unless_lacking(&mut conn, "/f", &mut out).expect("read");
        assert_eq!(got, None);
    }

    #[test]
    fn relaunch_runs_the_replaced_binary() {
        let p = |s: &str| std::path::PathBuf::from(s);
        assert_eq!(installed(p("/bin/ui (deleted)")), p("/bin/ui"));
        assert_eq!(installed(p("/bin/ui")), p("/bin/ui"));
    }

    #[test]
    fn open_on_routes_remote_file_urls_to_open_remote() {
        use super::WindowMsg;
        let remote = crate::NodeId::new("alf");
        match WindowMsg::open_on(&remote, "file:///home/mike/a%20b.png#L10".into()) {
            WindowMsg::OpenRemote(n, p) => {
                assert_eq!(n, remote);
                assert_eq!(p, "/home/mike/a b.png");
            }
            other => panic!("expected OpenRemote, got {other:?}"),
        }
        match WindowMsg::open_on(
            &crate::NodeId::local(),
            "file:///home/mike/a%20b.png#L10".into(),
        ) {
            WindowMsg::OpenUrl(p) => assert_eq!(p, "/home/mike/a b.png"),
            other => panic!("expected OpenUrl, got {other:?}"),
        }
        match WindowMsg::open_on(&remote, "https://example.com/x".into()) {
            WindowMsg::OpenUrl(u) => assert_eq!(u, "https://example.com/x"),
            other => panic!("expected OpenUrl, got {other:?}"),
        }
    }
}

/// Copies the node's file `path` to `dest`; the local path of the copy (`open` and `xdg-open`
/// take a path, a `file://` URL would need percent-encoding). The node's daemon serves it over
/// the tunnel the window already has; a daemon from before `ReadFile`: `ssh <host> cat`.
fn fetch_remote(
    node: &NodeId,
    host: &str,
    path: &str,
    dest: &std::path::Path,
) -> Result<String, String> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    let part = std::path::PathBuf::from(part);
    let r = std::fs::File::create(&part)
        .map_err(|e| format!("{}: {e}", part.display()))
        .and_then(|mut f| {
            let read = crate::daemon::Daemon::for_node(node)
                .connect()
                .and_then(|mut c| read_unless_lacking(&mut c, path, &mut f));
            match read {
                Ok(Some(_)) => Ok(()),
                Ok(None) => ssh_cat(host, path, f),
                Err(e) if protoagent_protocol::is_unknown_request(&e) => ssh_cat(host, path, f),
                Err(e) => Err(format!("{e:#}")),
            }
        })
        .and_then(|()| {
            std::fs::rename(&part, dest).map_err(|e| format!("{}: {e}", dest.display()))
        });
    match r {
        Ok(()) => Ok(dest.display().to_string()),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(format!("fetch {path} failed: {e}"))
        }
    }
}

/// Reads `path` over the daemon connection into `out`; `Ok(None)`: the daemon lacks ReadFile,
/// copy over ssh.
fn read_unless_lacking(
    c: &mut protoagent_protocol::client::Connection,
    path: &str,
    out: &mut std::fs::File,
) -> anyhow::Result<Option<u64>> {
    // None: the daemon lacks ReadFile, copy over ssh
    if c.lacks(protoagent_protocol::cap::READ_FILE) {
        return Ok(None);
    }
    c.read_file(path, out).map(Some)
}

/// `ssh <host> cat <path>` into `out`, for a node daemon without `ReadFile`. Not scp: its SFTP
/// mode (OpenSSH 9+) passes the quoted path to no shell, so the quotes became part of the name.
fn ssh_cat(host: &str, path: &str, out: std::fs::File) -> Result<(), String> {
    let r = protoagent_core::client::nodes::ssh()
        .args(["--", host])
        .arg(format!("cat -- {}", remote_arg(path)))
        .stdout(out)
        .output()
        .map_err(|e| format!("ssh: {e}"))?;
    match r.status.success() {
        true => Ok(()),
        false => Err(String::from_utf8_lossy(&r.stderr).trim().to_string()),
    }
}

/// Deletes files under `dir` last modified more than `age` before `now`, then the folders
/// left empty. Errors are skipped: a file in use stays for the next pass.
fn prune(dir: &std::path::Path, now: std::time::SystemTime, age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let Ok(meta) = e.metadata() else { continue };
        let p = e.path();
        if meta.is_dir() {
            prune(&p, now, age);
            let _ = std::fs::remove_dir(&p); // fails while not empty
        } else if meta
            .modified()
            .is_ok_and(|m| now.duration_since(m).is_ok_and(|d| d > age))
        {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// `path` quoted for the remote shell `ssh` runs the command in (spaces, `$`, quotes).
fn remote_arg(path: &str) -> String {
    format!("'{}'", path.replace('\'', r"'\''"))
}

#[cfg(test)]
mod fetch_tests {
    #[test]
    fn remote_arg_quotes_for_the_shell() {
        assert_eq!(super::remote_arg("/tmp/a b.png"), "'/tmp/a b.png'");
        assert_eq!(super::remote_arg("/tmp/it's"), r"'/tmp/it'\''s'");
    }

    #[test]
    fn prune_drops_old_files_and_empty_dirs() {
        use std::time::{Duration, SystemTime};
        let root = std::env::temp_dir().join(format!("pa-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("n/a")).expect("temp dir");
        std::fs::write(root.join("n/a/x.png"), b"x").expect("temp file");
        let day = Duration::from_secs(86400);
        super::prune(&root, SystemTime::now(), day);
        assert!(root.join("n/a/x.png").exists(), "a fresh copy stays");
        super::prune(&root, SystemTime::now() + 2 * day, day);
        assert!(!root.join("n").exists(), "an old copy and its folders go");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn background_and_manual_update_checks_manage_note_and_events() {
        use crate::{App, Msg, WindowMsg};

        let mut app = App::default();
        let _ = app.update(Msg::Window(WindowMsg::CheckUpdate(false)));
        assert!(app.update.busy);
        assert!(app.update.note.is_none());

        let rel = protoagent_core::update::ReleaseInfo {
            tag: "v9.9.9".into(),
            version: "9.9.9".into(),
            url: "https://github.com/protoagent/protoagent/releases/tag/v9.9.9".into(),
        };
        let _ = app.update(Msg::Window(WindowMsg::UpdateChecked(
            Ok(Some(rel.clone())),
            false,
        )));
        assert!(!app.update.busy);
        assert_eq!(app.update.available.as_ref(), Some(&rel));
        assert_eq!(app.events.len(), 1);
        assert_eq!(app.events[0].text, "update available: v9.9.9");

        // Repeat background check for the same release does not duplicate the event.
        let _ = app.update(Msg::Window(WindowMsg::UpdateChecked(Ok(Some(rel)), false)));
        assert_eq!(app.events.len(), 1);

        // Manual check sets note and emits status feedback.
        let _ = app.update(Msg::Window(WindowMsg::CheckUpdate(true)));
        assert_eq!(app.update.note.as_deref(), Some("Checking for updates…"));
        let _ = app.update(Msg::Window(WindowMsg::UpdateChecked(Ok(None), true)));
        assert!(app.update.available.is_none());
        assert_eq!(app.update.note.as_deref(), Some("Up to date"));
        assert_eq!(app.events.len(), 2);
        assert!(app.events[1].text.starts_with("up to date ("));
    }
}
