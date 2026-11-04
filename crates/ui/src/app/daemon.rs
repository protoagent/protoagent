//! Daemon state: the periodic file tick, pushed session list, daemon start/restart, index sync.

use crate::*;

impl App {
    pub(crate) fn handle_daemon(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Tick => {
                self.daemon_stale = self.daemon.stale();
                let (d, sessions) = (self.daemon.clone(), self.sessions.clone());
                let mut tasks = vec![perform(
                    move || termw::prof::timed("load_home", || data::load_home(&d, sessions)),
                    Msg::HomeLoaded,
                )];
                if let Some(p) = self.current_project() {
                    tasks.push(self.refresh(p.path));
                }
                if let Some((p, _)) = &self.selected {
                    if Some(p) != self.current_project().as_ref() {
                        tasks.push(self.refresh(p.path.clone()));
                    }
                }
                Task::batch(tasks)
            }
            Msg::Sessions(list) => {
                self.daemon_ok = list.is_some();
                self.sessions = list.unwrap_or_default();
                self.notify_transitions();
                for st in self.states.values_mut().chain([&mut self.live]) {
                    st.set_sessions(&self.sessions);
                }
                Task::none()
            }
            Msg::HomeLoaded(h) => {
                self.daemon_ok = h.daemon_ok;
                self.home = h;
                Task::none()
            }
            Msg::StartDaemon => {
                let d = self.daemon.clone();
                perform(
                    move || {
                        d.connect_or_start()
                            .map(|_| "daemon started · sessions resume on start".to_string())
                    },
                    |r| Msg::DaemonReady(r.map_err(|e| format!("{e:#}"))),
                )
            }
            Msg::RestartDaemon => {
                self.push_event(
                    "restarting daemon… running sessions resume with the same id",
                    None,
                );
                let d = self.daemon.clone();
                perform(
                    move || {
                        d.restart()
                            .map(|_| "daemon updated · sessions resumed".to_string())
                    },
                    |r| Msg::DaemonReady(r.map_err(|e| format!("{e:#}"))),
                )
            }
            Msg::DaemonReady(r) => {
                match r {
                    Ok(m) => {
                        self.daemon_ok = true;
                        self.push_event(&m, None);
                    }
                    Err(e) => {
                        self.daemon_ok = false;
                        self.push_event(&format!("daemon: {e}"), None);
                    }
                }
                self.daemon_stale = self.daemon.stale();
                let (d, sessions) = (self.daemon.clone(), self.sessions.clone());
                let mut tasks = vec![perform(
                    move || data::load_home(&d, sessions),
                    Msg::HomeLoaded,
                )];
                // UI открывается там, где был: вкладки с панелями, затем экран
                if let Some(ui) = self.restore.take() {
                    tasks.extend(self.restore_ui(ui));
                }
                Task::batch(tasks)
            }

            _ => Task::none(),
        }
    }
}
