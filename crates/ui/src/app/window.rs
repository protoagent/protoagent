//! Window and OS integration: clipboard, URLs, screenshots (PROTOAGENT_UI_SHOT), restarting the UI.

use crate::*;

impl App {
    pub(crate) fn handle_window(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::CopyText(s, label) => {
                let ok = arboard::Clipboard::new()
                    .and_then(|mut c| c.set_text(s))
                    .is_ok();
                self.push_event(if ok { label } else { "clipboard unavailable" }, None);
                Task::none()
            }
            Msg::OpenUrl(url) => {
                if !url.is_empty() {
                    let _ = std::process::Command::new("xdg-open")
                        .arg(&url)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn();
                    self.push_event(&format!("xdg-open {url}"), None);
                }
                Task::none()
            }

            Msg::ShotNow => {
                // PROTOAGENT_UI_SHOT_DO: состояние перед снимком (палитра, вкладка, модалка)
                let pre = match std::env::var("PROTOAGENT_UI_SHOT_DO").as_deref() {
                    Ok("palette") => Task::done(Msg::PaletteOpen),
                    Ok("resources") => Task::done(Msg::InspectorTab(InspectorTab::Resources)),
                    Ok("events") => Task::done(Msg::InspectorTab(InspectorTab::Events)),
                    Ok("compact") => Task::done(Msg::ToggleDensity),
                    Ok("settings") => Task::done(Msg::OpenSettings),
                    Ok("select") => {
                        // выделение строки 2 и подсветка ссылки строки 4 (как Ctrl+наведение)
                        if let Some(t) = self.ws.focused() {
                            use alacritty_terminal::index::{Column, Line, Point, Side};
                            use alacritty_terminal::selection::{Selection, SelectionType};
                            let mut sh = t.shared.lock().unwrap();
                            let mut sel = Selection::new(
                                SelectionType::Simple,
                                Point::new(Line(2), Column(2)),
                                Side::Left,
                            );
                            sel.update(Point::new(Line(2), Column(30)), Side::Right);
                            sh.term.selection = Some(sel);
                            sh.hover_link = sh.link_at(4, 30);
                            sh.gen += 1;
                        }
                        Task::none()
                    }
                    Ok("delete") => match self.inspected() {
                        Some((p, a)) => Task::done(Msg::ModalDelete {
                            path: p.path.clone(),
                            id: a.id.clone(),
                            name: a.name.clone(),
                        }),
                        None => Task::none(),
                    },
                    _ => Task::none(),
                };
                // снимок — после перерисовки с новым состоянием
                pre.chain(Task::perform(
                    async { tokio::time::sleep(std::time::Duration::from_millis(600)).await },
                    |_| Msg::ShotTake,
                ))
            }
            Msg::RestartUi => {
                data::save_ui_state(&self.ui_state());
                // новый процесс поднимет вкладки из ui.json; агенты живут в демоне
                match std::env::current_exe().and_then(|exe| {
                    use std::os::unix::process::CommandExt;
                    std::process::Command::new(exe).process_group(0).spawn()
                }) {
                    Ok(_) => iced::exit(),
                    Err(e) => {
                        self.push_event(&format!("restart UI: {e}"), None);
                        Task::none()
                    }
                }
            }
            Msg::ShotTake => iced::window::latest()
                .and_then(iced::window::screenshot)
                .map(Msg::Shot),
            Msg::Shot(s) => {
                if let Ok(path) = std::env::var("PROTOAGENT_UI_SHOT") {
                    save_ppm(&path, &s);
                }
                iced::exit()
            }
            _ => Task::none(),
        }
    }
}
