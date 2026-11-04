//! Events tab: this session's events plus the window-wide ones.

use super::*;
use iced::widget::column;

pub(super) fn events<'a>(app: &'a App, session: &SessionKey) -> El<'a> {
    let mut col = Column::new();
    let mut any = false;
    // events of this session plus the window-wide ones
    for e in app
        .events
        .iter()
        .rev()
        .filter(|e| e.session.as_ref().is_none_or(|s| s == session))
    {
        any = true;
        col = col
            .push(
                column![
                    t(e.time.clone(), T_META, FG_3),
                    fit(e.text.clone(), T_BODY, FG, SANS)
                ]
                .spacing(theme::SP_XS)
                .padding([SP2, 0.0]),
            )
            .push(hline());
    }
    if !any {
        col = col.push(t("No events in this window yet", T_BODY, FG_3));
    }
    col.into()
}
