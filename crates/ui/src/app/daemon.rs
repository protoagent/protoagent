//! Daemon state: the periodic file tick, pushed session list, daemon start/restart, index sync.

use crate::*;

impl App {
    pub(crate) fn handle_daemon(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Tick => {
                // мигание остановилось (простой) — курсор не должен застыть погашенным
                self.cursor_steady();
                self.daemon_stale = client::daemon_stale();
                // watch frames can be 5 s apart when nothing changes; the tick catches silence
                self.notify_transitions();
                self.refresh_working();
                let sessions = self.sessions.clone();
                let mut tasks = vec![perform(
                    || termw::prof::timed("load_home", || data::load_home(sessions)),
                    Msg::HomeLoaded,
                )];
                if let Some(p) = self.current_project_path() {
                    tasks.push(self.refresh(p));
                }
                if let Some((p, _)) = &self.selected {
                    if Some(p) != self.current_project_path().as_ref() {
                        tasks.push(self.refresh(p.clone()));
                    }
                }
                Task::batch(tasks)
            }
            Msg::Sessions(list) => {
                self.daemon_ok = list.is_some();
                self.sessions = list.unwrap_or_default();
                self.track_rates();
                self.notify_transitions();
                for st in self.states.values_mut() {
                    st.set_sessions(&self.sessions);
                }
                self.refresh_working();
                Task::none()
            }
            Msg::HomeLoaded(h) => {
                self.daemon_ok = h.daemon_ok;
                self.home = h;
                Task::none()
            }
            Msg::Sync => {
                match protoagent_core::store::index_reconcile() {
                    Ok((kept, dropped)) => self.push_event(
                        &format!(
                            "index synced with project folders: {kept} kept, {dropped} dropped"
                        ),
                        None,
                    ),
                    Err(e) => self.push_event(&format!("sync: {e}"), None),
                }
                Task::none()
            }
            Msg::StartDaemon => perform(
                || {
                    client::connect_or_spawn()
                        .map(|_| "daemon started · sessions resume on start".to_string())
                },
                |r| Msg::DaemonReady(r.map_err(|e| format!("{e:#}"))),
            ),
            Msg::RestartDaemon => {
                self.push_event(
                    "restarting daemon… running sessions resume with the same id",
                    None,
                );
                perform(
                    || {
                        client::restart_daemon()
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
                self.daemon_stale = client::daemon_stale();
                let sessions = self.sessions.clone();
                let mut tasks = vec![perform(|| data::load_home(sessions), Msg::HomeLoaded)];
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
