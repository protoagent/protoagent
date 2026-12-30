//! Built-in PR Viewer workspace tab (`views::pr_viewer`): compact GitHub-styled PR header +
//! batched Review bar, Overview (`MdDoc` + conversation + threads with Reply/Resolve/Send to
//! agent + comment composer), Files (grouped folder tree + interactive virtualized Unified/Split
//! `PrecomputedDiff` with clickable `+` gutter, inline threads & composer, Image Diff, `-w`,
//! `Full context`, Viewed toggle, Edit in Files), Checks (runs + log viewer + Re-run failed +
//! Send log), and Commits (click to scope `Files` to a commit).

use super::*;
use crate::app::{FileDiffLoad, ImageDiffMode, JobLogLoad, PrTabState, PrViewerMsg, PrViewerTab};
use components::{
    area, avatar_img, boxed, btn, check_run_icon, chevron, fit, hline, icon, icon_btn_s, label, oi,
    pr_diffstat_bar, pr_review_border_color, pr_review_state_icon, pr_state_badge, pr_status_color,
    pr_status_icon_circle, scroll, semi, state_block, surface, t, verdict, view_markdown_blocks,
    view_precomputed_diff_interactive, vline, Block, Kind, Verdict, ICON_EXTERNAL, ICON_PANEL_L,
    ICON_PANEL_R, ICON_RESTART, ICON_SEARCH,
};
use iced::widget::{
    column, container, image, image::Handle as ImageHandle, scrollable, space, text_input, Column,
    Row,
};
use iced::{Alignment, Length};
use protoagent_core::github::{PrFileEntry, PrOverview, PrThread, State};
use protoagent_ui_lib::diff_model::{is_generated_or_lockfile, split_path, DiffViewMode};
use std::collections::{BTreeMap, HashMap};
use theme::{
    CANVAS, FG, FG_2, FG_3, LINE, LINE_2, MONO, MONO_SEMI, NEG, OVERLAY, PICKED, POS, RAISED, R_L,
    R_M, R_S, SANS, SANS_SEMI, SP1, SP2, SP3, SP4, SP_S, SP_XS, TERM_BG, T_BODY, T_CAP, T_HEAD,
    T_META, T_TITLE,
};

mod checks;
mod chrome;
mod commits;
mod files;
mod overview;
use checks::*;
use chrome::*;
use commits::*;
use files::*;
use overview::*;

const FILE_LIST_W: f32 = 270.0;

const CHECKS_LIST_W: f32 = 300.0;

pub(super) const SIDEBAR_W: f32 = 236.0;

pub(super) const DIFFSTAT_BLOCKS: usize = 5;

/// Scales a base typography token by the active PR viewer tab's content zoom factor.
pub(super) fn fs(px: f32) -> f32 {
    px * components::content_scale()
}

pub(super) type AvatarMap = HashMap<String, Option<ImageHandle>>;

pub(super) fn user_avatar<'a>(avatars: &'a AvatarMap, who: &str) -> El<'a> {
    let handle = protoagent_core::favicon::avatar_key(who)
        .and_then(|k| avatars.get(&k))
        .and_then(Option::as_ref);
    avatar_img(who, handle)
}

/// Main entry point rendered inside a `pane_grid` group when its active tab is a PR (`id.is_pr()`).
pub(super) fn panel<'a>(app: &'a App, key: &'a SessionKey) -> El<'a> {
    let Some(pr_key) = key.pr_key() else {
        return loading();
    };
    let Some(st) = app.pr_viewer.open.get(&pr_key) else {
        return loading();
    };
    let body: El<'a> = if st.loading && st.overview.is_none() {
        container(state_block(Block::Loading {
            title: format!("Loading {}…", pr_key.short_label()),
        }))
        .padding(SP4)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    } else if let Some(err) = &st.error {
        container(state_block(Block::Empty {
            title: format!("Could not load {}", pr_key.short_label()),
            why: err.clone(),
            action: Some((
                "Open on GitHub",
                Msg::Window(WindowMsg::OpenUrl(st.url.clone())),
            )),
        }))
        .padding(SP4)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    } else if let Some(ov) = &st.overview {
        components::with_content_scale(app.tab_pr_zoom(&pr_key), || {
            let content = match st.tab {
                PrViewerTab::Overview => overview_tab(&app.avatars, st, ov),
                PrViewerTab::Files => files_tab(st, ov),
                PrViewerTab::Checks => checks_tab(st, ov),
                PrViewerTab::Commits => commits_tab(st, ov),
                PrViewerTab::Status => status_tab(ov),
            };
            let mut root = column![pr_header(app, st, ov)];
            if st.review_open {
                root = root.push(hline()).push(review_bar(st));
            }
            root.push(hline())
                .push(tab_bar(st, ov))
                .push(hline())
                .push(content)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        })
    } else {
        loading()
    };

    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| surface(CANVAS, CANVAS, 0.0))
        .into()
}
