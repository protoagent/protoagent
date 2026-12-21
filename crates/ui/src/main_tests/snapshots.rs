use super::super::*;
use protoagent_core::client::daemon as client;
use protoagent_protocol::{GithubHead, Request};
use std::path::{Path, PathBuf};

/// What the UI got from the daemon, as the wire carried it.
#[derive(serde::Serialize, serde::Deserialize)]
struct Live {
    /// unix seconds of the recording: the tests' "now", so ages do not drift
    now: i64,
    health: Option<protoagent_protocol::Health>,
    projects: Vec<protoagent_core::project::ProjectSummary>,
    snapshots: Vec<protoagent_core::project::ProjectSnapshot>,
    sessions: Vec<protoagent_protocol::SessionInfo>,
    github: protoagent_core::github::View,
    #[serde(default)]
    linear: protoagent_core::linear::View,
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/live.json")
}

fn data<T: serde::de::DeserializeOwned>(
    c: &mut protoagent_protocol::client::Connection,
    r: &Request,
) -> Option<T> {
    (c.call(r).ok())
        .and_then(|r| r.data)
        .and_then(|d| serde_json::from_value(d).ok())
}

#[test]
#[ignore = "records the live daemon into tests/fixtures/live.json"]
fn record_live() {
    let mut c = Daemon::local().connect().expect("the local daemon is up");
    let health = data(&mut c, &Request::Health);
    let sessions = data(&mut c, &Request::List).unwrap_or_default();
    let projects = client::projects(&mut c).expect("projects");
    let snapshots: Vec<_> = (projects.iter())
        .map(|p| client::project(&mut c, &p.path, false, false).expect("project"))
        .collect();
    let heads: Vec<GithubHead> = (snapshots.iter())
        .flat_map(|s| &s.assignments)
        .filter(|a| !a.branch.is_empty())
        .map(|a| GithubHead {
            cwd: a.cwd().to_string(),
            branch: a.branch.clone(),
        })
        .collect();
    let urls: Vec<String> = (snapshots.iter())
        .flat_map(|s| &s.artifacts)
        .filter(|x| x.kind == "pr" || x.kind == "issue")
        .map(|x| x.url.clone())
        .collect();
    // the daemon fetches in the background: ask until the answer stops growing
    let mut github = protoagent_core::github::View::default();
    for _ in 0..10 {
        let v = client::github(&mut c, urls.clone(), heads.clone(), true).expect("github");
        let done = !github.entries.is_empty() && v.entries.len() == github.entries.len();
        github = v;
        if done {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
    }
    let items: Vec<protoagent_protocol::LinearItem> = (snapshots.iter())
        .flat_map(|s| s.artifacts.iter().map(move |x| (&s.path, x)))
        .filter(|(_, x)| protoagent_core::linear::issue_id(&x.url).is_some())
        .map(|(dir, x)| protoagent_protocol::LinearItem {
            dir: dir.clone(),
            url: x.url.clone(),
        })
        .collect();
    // the node fetches what is due before it answers
    let linear = client::linear(&mut c, items).expect("linear");
    let live = Live {
        now: crate::data::now_secs(),
        health,
        projects,
        snapshots,
        sessions,
        github,
        linear,
    };
    let json = serde_json::to_string_pretty(&live).expect("fixture serializes");
    std::fs::create_dir_all(fixture().parent().expect("has a parent")).expect("mkdir");
    std::fs::write(fixture(), json).expect("fixture is written");
}

/// The fonts the app ships, as the snapshot renderer loads them.
fn fonts() -> Vec<std::borrow::Cow<'static, [u8]>> {
    vec![
        theme::FONT_REGULAR.into(),
        theme::FONT_MONO_BOLD.into(),
        theme::FONT_ITALIC.into(),
        theme::FONTS_SANS[0].into(),
        theme::FONTS_SANS[1].into(),
        theme::FONTS_SANS[2].into(),
        theme::FONTS_SANS[3].into(),
    ]
}

/// The app as it was when the fixture was recorded, on `screen`.
fn live(screen: Screen) -> App {
    // the code editor measures its glyphs when built, before the first render loads the
    // fonts: without them a test run alone measured a fallback face
    let mut system = iced::advanced::graphics::text::font_system()
        .write()
        .expect("font system lock");
    for font in fonts() {
        system.load_font(font);
    }
    drop(system);
    let text = std::fs::read_to_string(fixture()).expect("tests/fixtures/live.json exists");
    let live: Live = serde_json::from_str(&text).expect("fixture parses");
    data::NOW.with(|n| n.set(Some(live.now)));
    let node = NodeId::local();
    let mut app = App::default();
    let cards = (live.projects.into_iter())
        .map(|p| data::card(&node, p, &live.sessions))
        .collect();
    let home = data::HomeData {
        cards,
        daemon_ok: true,
        health: live.health,
        ..Default::default()
    };
    let _ = app.handle_daemon(app::DaemonMsg::HomeLoaded(node.clone(), home));
    for snap in live.snapshots {
        let st = data::state_from(&node, snap, false);
        app.states.insert(st.key(), st);
    }
    let _ = app.handle_daemon(app::DaemonMsg::Sessions(node.clone(), Some(live.sessions)));
    let _ = app.handle_gh(node.clone(), Ok(live.github));
    let _ = app.handle_linear(node, Ok(live.linear));
    app.screen = screen;
    app
}

fn check(name: &str, app: &App) {
    check_el(name, (1440.0, 900.0), app.view());
}

fn check_el(name: &str, size: (f32, f32), el: iced::Element<'_, Msg>) {
    std::env::set_var("ICED_TEST_BACKEND", "tiny-skia");
    let settings = iced::Settings {
        fonts: fonts(),
        default_font: theme::SANS,
        ..Default::default()
    };
    let mut ui = iced_test::Simulator::with_size(settings, size, el);
    let shot = ui.snapshot(&iced::Theme::Dark).expect("snapshot renders");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // always write the current render for review; matches_image creates a missing file
    let fresh = root.join("../../target/ui-snapshots").join(name);
    let _ = std::fs::remove_file(fresh.with_file_name(format!("{name}-tiny-skia.png")));
    shot.matches_image(&fresh).expect("fresh render is written");
    let ok = shot
        .matches_image(root.join("tests/snapshots").join(name))
        .expect("baseline is readable");
    assert!(
        ok,
        "{name} changed: see target/ui-snapshots/{name}-tiny-skia.png"
    );
}

/// The recorded session with the most PR artifacts, and its project.
fn busiest(app: &App) -> (ProjectKey, SessionKey) {
    let prs = |st: &ProjectState, id: &str| {
        (st.artifacts_by_assign.get(id).into_iter().flatten())
            .filter(|&&i| st.artifacts[i].kind == "pr")
            .count()
    };
    let (st, a) = (app.states.values())
        .flat_map(|st| st.assignments.iter().map(move |a| (st, a)))
        .max_by_key(|(st, a)| (prs(st, &a.id), a.id.clone()))
        .expect("the fixture has a session");
    (st.key(), SessionKey::local(a.id.clone()))
}

mod files;
mod remote;
mod screens;
mod terminal;
