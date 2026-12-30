//! Commits tab: the PR's commits.

use super::*;
use iced::widget::{column, row};

pub(super) fn commits_tab<'a>(st: &'a PrTabState, ov: &'a PrOverview) -> El<'a> {
    if ov.commits.is_empty() {
        return container(state_block(Block::Empty {
            title: "No commits".into(),
            why: "Commits in this pull request will appear here.".into(),
            action: None,
        }))
        .padding(SP4)
        .width(Length::Fill)
        .height(Length::Fill)
        .into();
    }
    let key = &st.key;
    let mut rows: Vec<El<'a>> = Vec::with_capacity(ov.commits.len() * 2);
    for (i, c) in ov.commits.iter().enumerate() {
        if i > 0 {
            rows.push(hline());
        }
        let selected = st
            .commit_scope
            .as_ref()
            .is_some_and(|(_, oid, _)| oid == &c.oid);
        let r = row![
            t(c.short_oid.clone(), fs(T_META), FG_3).font(MONO),
            column![
                fit(c.message_headline.clone(), fs(T_BODY), FG, SANS_SEMI),
                row![
                    t(c.author.clone(), fs(T_META), FG_3),
                    t("·", fs(T_META), FG_3),
                    t(data::ago(&c.committed_date), fs(T_META), FG_3),
                ]
                .spacing(SP_S),
            ]
            .spacing(SP_XS)
            .width(Length::Fill),
            t("Inspect diff ›", fs(T_CAP), FG_3),
        ]
        .spacing(SP3)
        .padding([SP2, SP3])
        .align_y(Alignment::Center);
        rows.push(
            area(
                r,
                selected,
                Msg::PrViewer(PrViewerMsg::SetCommitScope(key.clone(), Some(i))),
            )
            .width(Length::Fill)
            .into(),
        );
    }
    scroll(
        container(boxed(Column::with_children(rows), RAISED, LINE, R_L).width(Length::Fill))
            .padding(SP4)
            .width(Length::Fill),
    )
}
