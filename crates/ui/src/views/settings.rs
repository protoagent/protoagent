//! Settings as a screen of its own (like Warp's settings tab): sections on the left, the open
//! one on the right. A section is a `SettingsPage` variant, its `label` and its `body` arm.

use super::*;
use crate::persist::{self, PrefMsg};
use crate::SettingsPage;
use components::{area, btn, hline, kbd, label, semi, surface, t, Kind};
use iced::widget::column;
use theme::{
    Density, FG, FG_2, FG_3, RAISED, R_L, SP1, SP2, SP3, SP4, SP5, SP_S, T_BODY, T_META, T_PAGE,
};

impl SettingsPage {
    /// Order of the section list.
    pub const ALL: [Self; 6] = [
        Self::General,
        Self::Appearance,
        Self::Terminal,
        Self::Editor,
        Self::Shortcuts,
        Self::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Terminal => "Terminal & Feed",
            Self::Editor => "Editor",
            Self::Shortcuts => "Keyboard shortcuts",
            Self::About => "About",
        }
    }
}

pub(super) fn settings(app: &App, page: SettingsPage) -> El<'_> {
    let mut nav = column![].spacing(SP1);
    for p in SettingsPage::ALL {
        if p == SettingsPage::Shortcuts {
            nav = nav.push(container(hline()).padding([SP1, SP2]));
        }
        let on = p == page;
        let c = if on { FG } else { FG_2 };
        let nav_icon = match p {
            SettingsPage::General => components::ICON_GEAR,
            SettingsPage::Appearance => components::ICON_SLIDERS,
            SettingsPage::Terminal => components::ICON_TERM,
            SettingsPage::Editor => components::ICON_FILE_CODE,
            SettingsPage::Shortcuts => components::ICON_KEYBOARD,
            SettingsPage::About => components::ICON_INFO,
        };
        let entry = area(
            container(
                row![components::icon(nav_icon, 13.0, c), t(p.label(), T_BODY, c)]
                    .spacing(SP2)
                    .align_y(Alignment::Center),
            )
            .padding([SP2, SP3])
            .width(Length::Fill),
            on,
            Msg::Modal(ModalMsg::SettingsGo(p)),
        )
        .width(Length::Fill);
        let bar = container(space::horizontal())
            .width(theme::SP_XS)
            .height(Length::Fill)
            .style(move |_| {
                surface(
                    if on { FG } else { iced::Color::TRANSPARENT },
                    iced::Color::TRANSPARENT,
                    0.0,
                )
            });
        nav = nav.push(iced::widget::stack![entry, bar]);
    }
    let body = match page {
        SettingsPage::General => general(app),
        SettingsPage::Appearance => appearance(app),
        SettingsPage::Terminal => terminal(app),
        SettingsPage::Editor => editor(app),
        SettingsPage::Shortcuts => shortcuts(app),
        SettingsPage::About => about(app),
    };
    let head = row![semi(page.label(), T_PAGE, FG)].align_y(Alignment::Center);
    row![
        container(nav).width(220).padding(SP3),
        components::vline(),
        components::scroll(
            container(
                column![head, hline(), body]
                    .spacing(SP4)
                    .max_width(680)
                    .width(Length::Fill),
            )
            .padding(Padding::from([SP5, SP5]))
            .width(Length::Fill),
        ),
    ]
    .height(Length::Fill)
    .into()
}

/// A setting: its name on the left, the control on the right.
fn line<'a>(name: impl Into<String>, control: impl Into<El<'a>>) -> El<'a> {
    row![t(name, T_BODY, FG_2), space::horizontal(), control.into()]
        .spacing(SP_S)
        .align_y(Alignment::Center)
        .into()
}

/// One button per value; the current one is primary.
fn choice<'a, V: PartialEq + Copy>(now: V, opts: &[(V, &str)], msg: impl Fn(V) -> Msg) -> El<'a> {
    let mut r = row![].spacing(SP_S);
    for (v, label) in opts {
        let kind = if *v == now {
            Kind::Primary
        } else {
            Kind::Normal
        };
        r = r.push(btn(label, kind, true, None, msg(*v)));
    }
    r.into()
}

fn toggle<'a>(on: bool, msg: Msg) -> El<'a> {
    let kind = if on { Kind::Primary } else { Kind::Normal };
    btn(if on { "on" } else { "off" }, kind, true, None, msg).into()
}

fn section<'a>(title: &str, rows: Vec<El<'a>>) -> El<'a> {
    let mut col = Column::new();
    let n = rows.len();
    for (i, r) in rows.into_iter().enumerate() {
        col = col.push(container(r).padding([SP2, SP4]));
        if i + 1 < n {
            col = col.push(hline());
        }
    }
    let card = container(col)
        .width(Length::Fill)
        .style(|_| surface(RAISED, theme::LINE, R_L));
    column![label(title), card].spacing(SP2).into()
}

// buttons match within 0.01: the stored values are these literals
fn snap_f64(v: f64, opts: &[f64]) -> f64 {
    opts.iter()
        .copied()
        .find(|x| (v - *x).abs() < 0.01)
        .unwrap_or(v)
}

fn snap_f32(v: f32, opts: &[f32]) -> f32 {
    opts.iter()
        .copied()
        .find(|x| (f64::from(v) - f64::from(*x)).abs() < 0.01)
        .unwrap_or(v)
}

fn general(app: &App) -> El<'_> {
    let navigation_rows = vec![line(
        "Open PR in built-in viewer",
        choice(
            app.prefs.pr_viewer_mod.as_str(),
            &[
                (
                    "alt",
                    if crate::MAC {
                        "Option + Click"
                    } else {
                        "Alt + Click"
                    },
                ),
                ("ctrl", "Ctrl + Click"),
            ],
            |m| Msg::Pref(PrefMsg::SetPrViewerMod(m.to_string())),
        ),
    )];
    let session_rows = vec![line(
        "Confirm before deleting a session",
        toggle(
            app.prefs.confirm_delete,
            Msg::Pref(PrefMsg::ToggleConfirmDelete),
        ),
    )];
    let alert_rows = vec![
        line(
            "CPU warning above",
            choice(
                app.prefs.cpu_warn,
                &[(10.0, "10%"), (25.0, "25%"), (50.0, "50%"), (75.0, "75%")],
                |x| Msg::Pref(PrefMsg::SetCpuWarn(x)),
            ),
        ),
        line(
            "RAM warning above",
            choice(
                app.prefs.ram_warn,
                &[(0.5, "0.5 GB"), (1.0, "1 GB"), (2.0, "2 GB"), (4.0, "4 GB")],
                |x| Msg::Pref(PrefMsg::SetRamWarn(x)),
            ),
        ),
    ];
    // snapshots pin the screen: the default sits in the OS temp folder, another path per OS
    let cache_default = if cfg!(test) {
        "/tmp/protoagent-remote".to_string()
    } else {
        app.prefs.remote_cache().display().to_string()
    };
    let cache_rows = vec![
        line(
            "Folder for files opened from nodes",
            iced::widget::text_input(&cache_default, &app.prefs.remote_cache_dir)
                .on_input(|d| Msg::Pref(PrefMsg::SetRemoteCacheDir(d)))
                .size(T_BODY)
                .font(theme::MONO)
                .width(280)
                .style(|_, s| components::input_style(s)),
        ),
        line(
            "Delete copies older than",
            choice(
                app.prefs.remote_cache_days,
                &[(1, "1 day"), (7, "7 days"), (30, "30 days"), (0, "Never")],
                |x| Msg::Pref(PrefMsg::SetRemoteCacheDays(x)),
            ),
        ),
    ];
    let feature_rows = vec![
        line(
            "Session summaries by Claude Haiku (about $0.003 each)",
            toggle(app.prefs.summaries, Msg::Pref(PrefMsg::ToggleSummaries)),
        ),
        line(
            "Desktop notifications (experimental)",
            toggle(app.prefs.notify, Msg::Pref(PrefMsg::ToggleNotify)),
        ),
        line(
            "Headless pipeline steps (feed view, permission prompts in queue)",
            toggle(
                app.prefs.headless_steps,
                Msg::Pref(PrefMsg::ToggleHeadlessSteps),
            ),
        ),
    ];
    let groups = [
        section("Navigation", navigation_rows),
        section("Sessions", session_rows),
        section("Resource warnings", alert_rows),
        section("Files from nodes", cache_rows),
        section("Features & experimental", feature_rows),
    ];
    Column::with_children(groups).spacing(SP4).into()
}

fn appearance(app: &App) -> El<'_> {
    let scale = snap_f64(app.prefs.scale, &[0.9, 1.0, 1.15, 1.3]);
    let dens = if app.prefs.density == Density::Compact {
        "compact"
    } else {
        "comfortable"
    };
    let interface_rows = vec![
        line(
            "Interface size",
            choice(
                scale,
                &[(0.9, "90%"), (1.0, "100%"), (1.15, "115%"), (1.3, "130%")],
                |x| Msg::Pref(PrefMsg::SetScale(x)),
            ),
        ),
        line(
            "Density",
            btn(
                dens,
                Kind::Normal,
                true,
                None,
                Msg::Pref(PrefMsg::ToggleDensity),
            ),
        ),
    ];
    let rail_rows = vec![
        line(
            "Hide projects without sessions in the rail",
            toggle(app.prefs.hide_empty, Msg::Pref(PrefMsg::ToggleHideEmpty)),
        ),
        line(
            "Second line with subagents and load",
            toggle(
                app.prefs.rail_details,
                Msg::Pref(PrefMsg::ToggleRailDetails),
            ),
        ),
    ];
    let groups = [
        section("Interface", interface_rows),
        section("Rail", rail_rows),
    ];
    Column::with_children(groups).spacing(SP4).into()
}

const SCROLLBACK_PRESETS: &[(usize, &str)] = &[
    (1_000, "1K"),
    (5_000, "5K"),
    (10_000, "10K"),
    (25_000, "25K"),
    (50_000, "50K"),
    (100_000, "100K"),
];

fn terminal(app: &App) -> El<'_> {
    let font = snap_f32(app.prefs.term_font, &[13.0, 14.0, 15.0, 16.0, 18.0]);
    let feed_font = snap_f32(app.prefs.feed_font, &[13.0, 14.0, 15.0, 16.0, 18.0]);
    let mut terminal_rows = vec![
        line(
            "Terminal font",
            choice(
                font,
                &[
                    (13.0, "13 px"),
                    (14.0, "14 px"),
                    (15.0, "15 px"),
                    (16.0, "16 px"),
                    (18.0, "18 px"),
                ],
                |x| Msg::Pref(PrefMsg::SetTermFont(x)),
            ),
        ),
        line(
            format!("{} + wheel, lines", app.keys.map.mouse_label()),
            choice(
                app.prefs.ctrl_scroll,
                &[(3, "3"), (5, "5"), (10, "10"), (20, "20"), (50, "50")],
                |x| Msg::Pref(PrefMsg::SetCtrlScroll(x)),
            ),
        ),
        line(
            "Scrollback lines",
            choice(app.prefs.scrollback, SCROLLBACK_PRESETS, |x| {
                Msg::Pref(PrefMsg::SetScrollback(x))
            }),
        ),
    ];
    // the Option key exists on a Mac only
    if crate::MAC {
        terminal_rows.push(line(
            "Option key as Meta in the terminal",
            toggle(
                app.prefs.option_as_meta,
                Msg::Pref(PrefMsg::ToggleOptionMeta),
            ),
        ));
    }
    let feed_rows = vec![
        line(
            "Feed font",
            choice(
                feed_font,
                &[
                    (13.0, "13 px"),
                    (14.0, "14 px"),
                    (15.0, "15 px"),
                    (16.0, "16 px"),
                    (18.0, "18 px"),
                ],
                |x| Msg::Pref(PrefMsg::SetFeedFont(x)),
            ),
        ),
        line(
            "Feed width",
            choice(
                app.prefs.feed_width,
                &[
                    (820.0, "820 px"),
                    (1100.0, "1100 px"),
                    (1400.0, "1400 px"),
                    (0.0, "Full"),
                ],
                |x| Msg::Pref(PrefMsg::SetFeedWidth(x)),
            ),
        ),
    ];
    let groups = [
        section("Terminal", terminal_rows),
        section("Feed", feed_rows),
    ];
    Column::with_children(groups).spacing(SP4).into()
}

fn editor(app: &App) -> El<'_> {
    let ed = &app.prefs.editor;
    let ed_font = snap_f32(ed.font_size, &[12.0, 13.0, 14.0, 15.0, 17.0]);
    let display_rows = vec![
        line(
            "Editor font size",
            choice(
                ed_font,
                &[
                    (12.0, "12 px"),
                    (13.0, "13 px"),
                    (14.0, "14 px"),
                    (15.0, "15 px"),
                    (17.0, "17 px"),
                ],
                |x| Msg::Pref(PrefMsg::SetEditorFont(x)),
            ),
        ),
        line(
            "Default Markdown view",
            choice(
                ed.md_default.as_str(),
                &[
                    ("preview", "Preview"),
                    ("split", "Split"),
                    ("source", "Source"),
                ],
                |m| Msg::Pref(PrefMsg::SetEditorMdDefault(m.to_string())),
            ),
        ),
        line(
            "Show whitespace characters",
            toggle(
                ed.show_whitespace,
                Msg::Pref(PrefMsg::ToggleEditorWhitespace),
            ),
        ),
        line(
            "Indent guides",
            toggle(
                ed.indent_guides,
                Msg::Pref(PrefMsg::ToggleEditorIndentGuides),
            ),
        ),
        line(
            "Sticky scroll headers",
            toggle(
                ed.sticky_scroll,
                Msg::Pref(PrefMsg::ToggleEditorStickyScroll),
            ),
        ),
        line(
            "Rainbow bracket pairs",
            toggle(
                ed.rainbow_brackets,
                Msg::Pref(PrefMsg::ToggleEditorRainbowBrackets),
            ),
        ),
    ];
    let behavior_rows = vec![
        line(
            "Indentation",
            choice(
                ed.indent.as_str(),
                &[
                    ("spaces_2", "2 spaces"),
                    ("spaces_4", "4 spaces"),
                    ("tabs", "Tabs"),
                ],
                |s| Msg::Pref(PrefMsg::SetEditorIndent(s.to_string())),
            ),
        ),
        line(
            "Vim mode by default",
            toggle(ed.vim_default, Msg::Pref(PrefMsg::ToggleEditorVimDefault)),
        ),
        line(
            "Local LSP servers (rust-analyzer, TS, pyright)",
            toggle(ed.lsp_enabled, Msg::Pref(PrefMsg::ToggleEditorLsp)),
        ),
    ];
    let groups = [
        section("Display", display_rows),
        section("Behavior & tools", behavior_rows),
    ];
    Column::with_children(groups).spacing(SP4).into()
}

fn shortcuts(app: &App) -> El<'_> {
    use crate::app::KeysMsg;
    use crate::keys_table::{Group, ALL};
    let keys = |m: KeysMsg| Msg::Keys(m);
    let bind = &app.prefs.keys.bind;
    let mut general_rows: Vec<El<'_>> = vec![
        line(
            "Preset",
            row![
                choice(
                    app.prefs.keys.preset.as_str(),
                    &[("", "This OS"), ("linux", "Linux"), ("macos", "macOS")],
                    move |p| keys(KeysMsg::Preset(p.to_string())),
                ),
                btn(
                    "Reset all",
                    Kind::Normal,
                    true,
                    None,
                    keys(KeysMsg::ResetAll),
                )
                .on_press_maybe((!bind.is_empty()).then_some(keys(KeysMsg::ResetAll))),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        ),
        line(
            "Link click / wheel modifier",
            choice(
                app.prefs.keys.mouse.as_str(),
                &[
                    ("", "Preset"),
                    ("Ctrl", "Ctrl"),
                    ("Alt", "Alt"),
                    ("Cmd", "Cmd"),
                ],
                move |m| keys(KeysMsg::Mouse(m.to_string())),
            ),
        ),
    ];
    for w in &app.keys.warnings {
        general_rows.push(t(format!("ui.json keys: {w}"), T_META, FG_2).into());
    }
    let mut secs: Vec<El<'_>> = vec![section("Keymap", general_rows)];
    let capturing = |a, slot| app.keys.rebinding == Some(crate::app::Rebind { action: a, slot });
    let groups = [
        Group::Nav,
        Group::Selected,
        Group::Peek,
        Group::Pr,
        Group::App,
        Group::Window,
        Group::Panes,
    ];
    for g in groups {
        let mut rows_in: Vec<El<'_>> = Vec::new();
        for &a in ALL.iter().filter(|a| a.group() == g) {
            let mut slots = row![].spacing(SP_S).align_y(Alignment::Center);
            for (i, chord) in app.keys.map.chords(a).iter().enumerate() {
                slots = slots.push(if capturing(a, Some(i)) {
                    btn(
                        "Press keys… (Esc cancels, ⌫ removes)",
                        Kind::Primary,
                        true,
                        None,
                        keys(KeysMsg::CancelCapture),
                    )
                } else {
                    btn(
                        &app.keys.map.chord_label(*chord),
                        Kind::Normal,
                        true,
                        None,
                        keys(KeysMsg::Capture(a, Some(i))),
                    )
                });
            }
            let add_el: El<'_> = if capturing(a, None) {
                btn(
                    "Press keys… (Esc cancels)",
                    Kind::Primary,
                    true,
                    None,
                    keys(KeysMsg::CancelCapture),
                )
                .into()
            } else {
                components::icon_btn_s(
                    components::ICON_PLUS,
                    Kind::Quiet,
                    keys(KeysMsg::Capture(a, None)),
                )
                .into()
            };
            slots = slots.push(add_el);
            if bind.contains_key(a.id()) {
                slots = slots.push(btn(
                    "Reset",
                    Kind::Quiet,
                    true,
                    None,
                    keys(KeysMsg::Reset(a)),
                ));
            }
            let mut entry = column![row![t(a.what(), T_BODY, FG), space::horizontal(), slots]
                .spacing(SP2)
                .align_y(Alignment::Center)]
            .spacing(SP1);
            if let Some(n) = app.keys.note.as_ref().filter(|n| n.action == a) {
                entry = entry.push(if n.refused {
                    let word = components::state_word_as(crate::data::SessionState::Error, &n.text);
                    if n.pending.is_some() {
                        row![
                            word,
                            space::horizontal(),
                            btn(
                                "Take over",
                                Kind::Normal,
                                true,
                                None,
                                keys(KeysMsg::TakeOver),
                            ),
                        ]
                        .spacing(SP2)
                        .align_y(Alignment::Center)
                        .into()
                    } else {
                        El::from(word)
                    }
                } else {
                    El::from(t(n.text.clone(), T_META, FG_3))
                });
            }
            rows_in.push(entry.into());
        }
        secs.push(section(g.title(), rows_in));
    }
    let other_rows: Vec<El<'_>> = crate::app::hotkey_list(&app.keys.map)
        .into_iter()
        .map(|(k, what)| {
            row![t(what, T_BODY, FG), space::horizontal(), kbd(&k)]
                .spacing(SP2)
                .align_y(Alignment::Center)
                .into()
        })
        .collect();
    secs.push(section("Other keys", other_rows));
    let path = tilde(&persist::ui_state_path().display().to_string());
    secs.push(t(format!("Stored in {path} → keys"), T_META, FG_3).into());
    Column::with_children(secs).spacing(SP4).into()
}

const AUTHOR_HANDLE: &str = "@mikeshukshin";
const AUTHOR_URL: &str = "https://github.com/mikeshukshin";

fn about<'a>(app: &'a App) -> El<'a> {
    // snapshots pin the screen: the version changes on every commit and release
    let version = if cfg!(test) {
        "0.0.0"
    } else {
        protoagent_protocol::VERSION
    };
    let repo_url = env!("CARGO_PKG_REPOSITORY");
    let repo_short = repo_url.strip_prefix("https://").unwrap_or(repo_url);
    let author = env!("CARGO_PKG_AUTHORS");
    let license = env!("CARGO_PKG_LICENSE");

    let icon = iced::widget::image(app_icon()).width(44).height(44);
    let hero = container(
        row![
            icon,
            column![
                semi("protoagent", theme::T_HEAD, FG),
                t(
                    "Native desktop manager for CLI coding agent sessions",
                    T_META,
                    FG_2,
                ),
            ]
            .spacing(SP1),
        ]
        .spacing(SP3)
        .align_y(Alignment::Center),
    )
    .padding([SP4, SP4])
    .width(Length::Fill)
    .style(|_| surface(RAISED, theme::LINE, R_L));

    let mut details = vec![
        line(
            "Author",
            row![
                t(author, T_BODY, FG),
                btn(
                    AUTHOR_HANDLE,
                    Kind::Normal,
                    true,
                    None,
                    Msg::Window(WindowMsg::OpenUrl(AUTHOR_URL.into())),
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        ),
        line(
            "Repository",
            row![
                components::id(repo_short, FG),
                components::icon_btn_s(
                    components::ICON_COPY,
                    Kind::Quiet,
                    Msg::Window(WindowMsg::CopyText(
                        repo_url.into(),
                        "repository URL copied",
                    )),
                ),
                btn(
                    "Open",
                    Kind::Normal,
                    true,
                    None,
                    Msg::Window(WindowMsg::OpenUrl(repo_url.into())),
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        ),
        line(
            "Version",
            row![
                components::id(version, FG),
                components::icon_btn_s(
                    components::ICON_COPY,
                    Kind::Quiet,
                    Msg::Window(WindowMsg::CopyText(version.into(), "version copied")),
                ),
                btn(
                    if app.update.busy {
                        "Checking…"
                    } else {
                        "Check for updates"
                    },
                    Kind::Normal,
                    true,
                    None,
                    Msg::Window(WindowMsg::CheckUpdate(true)),
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        ),
        line("License", t(license, T_BODY, FG)),
    ];
    if let Some(rel) = &app.update.available {
        let label = if app.update.busy {
            "Updating…".to_string()
        } else {
            format!("Update to {}", rel.tag)
        };
        details.push(line(
            "Update",
            row![
                t(format!("{} available", rel.tag), T_BODY, FG_2),
                btn(
                    &label,
                    Kind::Primary,
                    true,
                    None,
                    Msg::Window(WindowMsg::ApplyUpdate),
                ),
            ]
            .spacing(SP2)
            .align_y(Alignment::Center),
        ));
    } else if let Some(note) = &app.update.note {
        details.push(line("Update", t(note.clone(), T_BODY, FG_2)));
    }

    column![hero, section("Project", details)]
        .spacing(SP4)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollback_presets_are_ordered_clamped_and_include_default() {
        assert!(SCROLLBACK_PRESETS
            .iter()
            .any(|(n, _)| *n == persist::default_scrollback()));
        for &(lines, _) in SCROLLBACK_PRESETS {
            assert!(
                (500..=100_000).contains(&lines),
                "preset out of range: {lines}"
            );
        }
        for pair in SCROLLBACK_PRESETS.windows(2) {
            assert!(pair[0].0 < pair[1].0, "presets not strictly ascending");
        }
        for &(lines, _) in SCROLLBACK_PRESETS {
            let mut app = App::default();
            let _ = app.update(Msg::Pref(PrefMsg::SetScrollback(lines)));
            assert_eq!(app.prefs.scrollback, lines);
        }
    }
}
