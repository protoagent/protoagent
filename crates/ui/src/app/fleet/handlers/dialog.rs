//! Keys shared by the fleet dialogs, and the tunnel-restored toast.

use super::*;

impl App {
    /// Keys shared by the fleet dialogs (Move, Enter) and closing a dialog.
    pub(in crate::app::fleet) fn handle_dialog_keys(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
            FleetMsg::Move(d) => match &self.fl.dialog {
                Some(Dialog::Add(a)) => {
                    let n = a.suggestions.len() as i32;
                    let mut i = a.sel.map_or(-1, |i| i as i32);
                    // skip hosts that are nodes already
                    for _ in 0..n {
                        i = (i + d).rem_euclid(n);
                        if !self.is_node(&a.suggestions[i as usize].0) {
                            return self.handle_fleet(FleetMsg::AddPick(i as usize));
                        }
                    }
                }
                Some(Dialog::NewSession {
                    setup: Some(at), ..
                }) => {
                    let n = self.setup_rows().len() as i32;
                    let to = ((*at as i32).min(n - 1) + d).clamp(0, n - 1) as usize;
                    if let Some(Dialog::NewSession { setup, .. }) = &mut self.fl.dialog {
                        *setup = Some(to);
                    }
                }
                Some(Dialog::NewSession { filter, sel, .. }) => {
                    // unreachable nodes stay visible but are skipped
                    let live: Vec<usize> = (self.new_session_rows(filter).iter().enumerate())
                        .filter(|(_, w)| w.live)
                        .map(|(i, _)| i)
                        .collect();
                    let at = live.iter().position(|i| i == sel).map_or(-1, |p| p as i32);
                    let to = (at + d).clamp(0, live.len() as i32 - 1);
                    if let Some(&i) = usize::try_from(to).ok().and_then(|t| live.get(t)) {
                        return self.handle_fleet(FleetMsg::NewPick(i));
                    }
                }
                Some(Dialog::Projects {
                    filter,
                    sel,
                    create: None,
                }) => {
                    let n = self.project_dialog_rows(filter).len() as i32;
                    if n > 0 {
                        let to = (*sel as i32 + d).clamp(0, n - 1) as usize;
                        return self.handle_fleet(FleetMsg::ProjectsPick(to));
                    }
                }
                _ => {}
            },
            FleetMsg::Enter => match &self.fl.dialog {
                Some(Dialog::Add(a)) if matches!(a.result, Some(Ok(_))) => {
                    return self.handle_fleet(FleetMsg::AddSave)
                }
                Some(Dialog::Add(_)) => return self.handle_fleet(FleetMsg::AddTest),
                Some(Dialog::Look { .. }) => return self.handle_fleet(FleetMsg::LookSave),
                Some(Dialog::Remove(id)) => {
                    let id = id.clone();
                    return self.handle_fleet(FleetMsg::RemoveConfirm(id));
                }
                Some(Dialog::NewSession { .. }) => return self.handle_fleet(FleetMsg::NewStart),
                Some(Dialog::Projects {
                    create: Some(form), ..
                }) => {
                    if form.new_folder.is_some() {
                        return self.handle_fleet(FleetMsg::ProjectNewFolderCreate);
                    }
                    let typed = form.path_input.trim();
                    if !typed.is_empty()
                        && !form.browser.path.is_empty()
                        && typed != tilde_for(&form.browser.path, &form.node)
                    {
                        return self.handle_fleet(FleetMsg::ProjectPathSubmit);
                    }
                    return self.handle_fleet(FleetMsg::ProjectCreateSubmit);
                }
                Some(Dialog::Projects { create: None, .. }) => {
                    return self.handle_fleet(FleetMsg::ProjectsOpenSelected)
                }
                None => {}
            },
            FleetMsg::DialogClose => self.fl.dialog = None,
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }

    /// The tunnel-restored toast.
    pub(in crate::app::fleet) fn handle_fleet_toast(&mut self, msg: FleetMsg) -> Task<Msg> {
        match msg {
            FleetMsg::Restored(session, skipped) => {
                if !session.node.is_local() {
                    let mut text = format!("Back on {} · screen restored", session.node);
                    if skipped > 0 {
                        let mb = skipped as f64 / 1024.0 / 1024.0;
                        text += &format!(", {mb:.1} MB of output skipped");
                    }
                    self.fl.toast = Some((text, TOAST_TICKS));
                }
            }
            FleetMsg::ToastClose => self.fl.toast = None,
            _ => unreachable!("handle_fleet routes only this group here"),
        }
        Task::none()
    }
}
