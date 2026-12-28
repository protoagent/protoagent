//! The task composer of the Pipelines tab: a multiline editor that grows with its text, a
//! toolbar, and the `/` and `@` popover. State and messages are `app/runs/task.rs`.

use super::*;
use crate::app::{task_editor_id, TaskMsg};
use crate::keys_table::{latin_key, Action, Keymap};
use crate::views::feed::{composer::is_app_hotkey, composer_format, ComposerHighlighter};
use crate::views::prompt::{completion_popup, popup_key, PopupKey};
use iced::widget::column;
use iced::widget::text_editor::{self, Binding, KeyPress};

/// `--t-body` line height (SYSTEM.md § 2).
const LINE_H: f32 = 18.0;
/// The editor is never lower than this many lines, and scrolls past `MAX_LINES`.
const MIN_LINES: usize = 2;
const MAX_LINES: usize = 10;
/// Widest popover: a skill's name and its description.
const POPUP_W: f32 = 640.0;

/// Height of the editor's text at `lines` lines, without the padding.
fn text_height(lines: usize) -> f32 {
    lines.clamp(MIN_LINES, MAX_LINES) as f32 * LINE_H
}

fn msg(m: TaskMsg) -> Msg {
    Msg::Run(RunMsg::Task(m))
}

fn is_chord(keymap: &Keymap, action: Action, kp: &KeyPress) -> bool {
    let latin = latin_key(&kp.key, kp.physical_key);
    keymap.is(action, &kp.key, &kp.modified_key, kp.modifiers)
        || latin.is_some_and(|l| keymap.is(action, &l, &l, kp.modifiers))
}

/// The composer's card and its popover (None — closed), which goes over what is below the card.
pub(super) fn composer<'a>(
    app: &'a App,
    p: &'a ProjectState,
    start: Msg,
) -> (El<'a>, Option<El<'a>>) {
    let runs = &app.runs;
    let ready = runs.task_ready();
    let completion = runs.task_completion(p);
    let selected = completion.as_ref().map(|(_, items)| {
        let idx = runs.task_complete_idx.min(items.len() - 1);
        (idx, items[idx].replacement())
    });
    let popup = completion
        .zip(selected.as_ref())
        .map(|((q, items), (idx, _))| {
            let pick = |rep| msg(TaskMsg::Pick(rep));
            container(completion_popup(&items, *idx, Some(&q), 1.0, pick))
                .max_width(POPUP_W)
                .into()
        });

    let keymap = &app.keys.map;
    let overlay_open = app.queue.overlay != crate::Overlay::Closed
        || app.modal.is_some()
        || app.palette.open
        || app.fl.dialog.is_some();
    let on_start = ready.then(|| start.clone());
    let (edit_key, bind_key) = (p.key(), p.key());
    let editor = iced::widget::text_editor(&runs.task_editor)
        .id(task_editor_id())
        .placeholder("Task for the next run: / for skills, @ for files")
        .font(theme::SANS)
        .size(T_BODY)
        .line_height(iced::Pixels(LINE_H))
        .padding([SP_S, SP3])
        .height(Length::Shrink)
        .min_height(text_height(MIN_LINES))
        .max_height(text_height(MAX_LINES))
        .on_action(move |a| msg(TaskMsg::Edit(edit_key.clone(), a)))
        .highlight_with::<ComposerHighlighter>((), composer_format)
        .key_binding(move |kp: KeyPress| {
            if overlay_open || !matches!(kp.status, text_editor::Status::Focused { .. }) {
                return None;
            }
            if is_chord(keymap, Action::StartRun, &kp) {
                return on_start.clone().map(Binding::Custom);
            }
            // the table's copy and paste are the terminal's; here they are the editor's own
            let clipboard = [Action::Copy, Action::Paste]
                .into_iter()
                .any(|a| is_chord(keymap, a, &kp));
            if !clipboard && is_app_hotkey(keymap, &kp) {
                return None;
            }
            if let Some((_, replacement)) = &selected {
                let m = popup_key(&kp).map(|k| match k {
                    PopupKey::Move(d) => TaskMsg::Move(bind_key.clone(), d),
                    PopupKey::Pick => TaskMsg::Pick(replacement.clone()),
                    PopupKey::Dismiss => TaskMsg::Dismiss,
                });
                if let Some(m) = m {
                    return Some(Binding::Custom(msg(m)));
                }
            }
            Binding::from_key_press(kp)
        })
        .style(|_, _| text_editor::Style {
            background: iced::Color::TRANSPARENT.into(),
            border: iced::Border::default(),
            placeholder: FG_3,
            value: FG,
            selection: theme::PICKED,
        });

    let tool = |label: &str, m: TaskMsg| btn(label, Kind::Quiet, true, None, msg(m));
    let run_label = if runs.starting { "Starting…" } else { "Run" };
    let toolbar = row![
        tool("/ Skills", TaskMsg::Insert(p.key(), '/')),
        tool("@ Files", TaskMsg::Insert(p.key(), '@')),
        tool("From file…", TaskMsg::OpenFile(p.key())),
        space::horizontal(),
        btn(run_label, Kind::Normal, true, None, start.clone())
            .on_press_maybe(ready.then_some(start)),
    ]
    .spacing(SP1)
    .align_y(Alignment::Center)
    .padding([SP1, SP2]);
    let card = boxed(
        column![editor, components::hline(), toolbar],
        RAISED,
        theme::LINE_2,
        R_L,
    )
    .width(Length::Fill)
    .into();
    (card, popup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::widget::{operation::focusable, Tree};
    use iced::advanced::{clipboard, layout, renderer::Headless, Layout, Shell};
    use iced::keyboard::{self, key::Named, Key, Modifiers};

    fn renderer() -> iced::Renderer {
        iced::futures::executor::block_on(<iced::Renderer as Headless>::new(
            theme::SANS,
            iced::Pixels(T_BODY),
            Some("tiny-skia"),
        ))
        .expect("headless renderer")
    }

    fn limits() -> layout::Limits {
        layout::Limits::new(iced::Size::ZERO, iced::Size::new(800.0, 600.0))
    }

    fn app(text: &str) -> (App, ProjectKey) {
        let mut app = App::default();
        app.keys.map = Keymap::linux();
        let mut st = ProjectState {
            path: "/p".into(),
            ..Default::default()
        };
        st.commands = vec![protoagent_core::project::ProjectCommand {
            name: "spec".into(),
            kind: "skill".into(),
            ..Default::default()
        }];
        let key = st.key();
        app.states.insert(key.clone(), st);
        app.runs.set_task(text);
        (app, key)
    }

    fn view<'a>(app: &'a App, key: &ProjectKey) -> (El<'a>, bool) {
        let (card, popup) = composer(app, &app.states[key], Msg::Noop);
        (card, popup.is_some())
    }

    fn card_height(text: &str) -> f32 {
        let (app, key) = app(text);
        let (mut el, _) = view(&app, &key);
        let mut tree = Tree::new(&el);
        let node = el.as_widget_mut().layout(&mut tree, &renderer(), &limits());
        node.size().height
    }

    #[test]
    fn the_editor_grows_from_two_to_ten_lines() {
        assert_eq!(text_height(0), 2.0 * LINE_H);
        assert_eq!(text_height(5), 5.0 * LINE_H);
        assert_eq!(text_height(99), 10.0 * LINE_H);
        assert_eq!(text_height(1) + 2.0 * SP_S, 48.0, "the resting height");

        // the widget follows the same numbers
        let rest = card_height("");
        let lines = |n: usize| card_height(&vec!["x"; n].join("\n")) - rest;
        for n in [1, 2, 3, 7, 10, 11, 40] {
            let want = text_height(n) - text_height(0);
            assert!((lines(n) - want).abs() < 0.5, "{n} lines: {}", lines(n));
        }
        // a long line wraps and grows it too
        assert!(card_height(&"word ".repeat(200)) > rest + LINE_H);
    }

    /// What a press in the focused editor sends, and whether the editor took it.
    fn press(app: &App, key: &ProjectKey, k: Key, m: Modifiers) -> (bool, Vec<Msg>) {
        let renderer = renderer();
        let (mut el, _) = view(app, key);
        let mut tree = Tree::new(&el);
        let node = el.as_widget_mut().layout(&mut tree, &renderer, &limits());
        let layout = Layout::new(&node);
        let mut focus = focusable::focus::<()>(task_editor_id());
        el.as_widget_mut()
            .operate(&mut tree, layout, &renderer, &mut focus);
        let mut msgs = Vec::new();
        let mut shell = Shell::new(&mut msgs);
        el.as_widget_mut().update(
            &mut tree,
            &iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key: k.clone(),
                modified_key: k,
                physical_key: keyboard::key::Physical::Unidentified(
                    keyboard::key::NativeCode::Unidentified,
                ),
                location: keyboard::Location::Standard,
                modifiers: m,
                text: None,
                repeat: false,
            }),
            layout,
            iced::mouse::Cursor::Unavailable,
            &renderer,
            &mut clipboard::Null,
            &mut shell,
            &iced::Rectangle::with_size(iced::Size::new(800.0, 600.0)),
        );
        (shell.is_event_captured(), msgs)
    }

    fn sent(msgs: &[Msg]) -> Option<&TaskMsg> {
        msgs.iter().find_map(|m| match m {
            Msg::Run(RunMsg::Task(m)) => Some(m),
            _ => None,
        })
    }

    #[test]
    fn keys_start_the_run_type_a_line_or_drive_the_popover() {
        let enter = || Key::Named(Named::Enter);
        let started = |msgs: &[Msg]| msgs.iter().any(|m| matches!(m, Msg::Noop));
        let (none, ctrl) = (Modifiers::empty(), Modifiers::CTRL);

        let (a, k) = app("fix it");
        assert!(started(&press(&a, &k, enter(), ctrl).1));
        let (_, msgs) = press(&a, &k, enter(), none);
        assert!(!started(&msgs));
        assert!(
            matches!(sent(&msgs), Some(TaskMsg::Edit(_, a)) if a.is_edit()),
            "a plain Enter is a new line: {msgs:?}"
        );
        // the app's chords go to the app
        let (taken, msgs) = press(&a, &k, Key::Character("b".into()), ctrl);
        assert!(!taken && msgs.is_empty());

        // nothing to run: the chord does not type a line either
        let (a, k) = app("  ");
        let (taken, msgs) = press(&a, &k, enter(), ctrl);
        assert!(!taken && msgs.is_empty());

        let (mut a, k) = app("");
        let _ = a.handle(Msg::Run(RunMsg::Task(TaskMsg::Insert(k.clone(), '/'))));
        assert!(view(&a, &k).1, "the popover is open");
        for (named, want) in [
            (Named::ArrowDown, "Move"),
            (Named::ArrowUp, "Move"),
            (Named::Tab, "Pick(\"/spec \")"),
            (Named::Enter, "Pick(\"/spec \")"),
            (Named::Escape, "Dismiss"),
        ] {
            let (_, msgs) = press(&a, &k, Key::Named(named), none);
            let got = format!("{:?}", sent(&msgs));
            assert!(got.starts_with(&format!("Some({want}")), "{named:?}: {got}");
        }
        assert!(started(&press(&a, &k, enter(), ctrl).1));

        // a dialog over the page has the keys
        a.palette.open = true;
        assert!(press(&a, &k, enter(), ctrl).1.is_empty());
    }
}
