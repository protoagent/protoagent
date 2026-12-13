use super::super::*;
use crate::data::{HomeCard, UiArtifact};

/// One project with `n` sessions and `per` PR artifacts each, its screen open.
fn big(n: usize, per: usize) -> App {
    let ids: Vec<String> = (0..n).map(|i| format!("s{i}")).collect();
    let assignments: Vec<Assignment> = ids
        .iter()
        .map(|id| Assignment {
            id: id.clone(),
            name: id.clone(),
            agent: "claude".into(),
            branch: format!("b-{id}"),
            ..Default::default()
        })
        .collect();
    let artifacts = (ids.iter())
        .flat_map(|id| {
            (0..per).map(move |j| UiArtifact {
                assign: id.clone(),
                kind: if j % 2 == 0 { "pr" } else { "link" }.into(),
                url: format!("https://github.com/o/r/pull/{j}"),
                ..Default::default()
            })
        })
        .collect();
    let mut app = App::default();
    let key = ProjectKey::local("/p");
    app.local_node().home.cards = vec![HomeCard {
        path: "/p".into(),
        assignments: assignments.clone(),
        ..Default::default()
    }];
    let mut state = ProjectState {
        path: "/p".into(),
        assignments,
        ..Default::default()
    };
    state.set_artifacts(artifacts);
    app.states.insert(key.clone(), state);
    app.screen = Screen::Project(key);
    app
}

/// `cargo test --release -p protoagent-ui --bin protoagent-ui view_bench -- --ignored --nocapture`
#[test]
#[ignore = "timing"]
fn view_cost() {
    for (n, per) in [(20, 10), (60, 25), (150, 40)] {
        let app = big(n, per);
        let time = |what: &str, f: &dyn Fn()| {
            f();
            let t = std::time::Instant::now();
            for _ in 0..50 {
                f();
            }
            eprintln!(
                "{n:>4} sessions × {per:>2} artifacts  {what:<10} {:?}",
                t.elapsed() / 50
            );
        };
        time("view", &|| drop(app.view()));
        time("rail", &|| drop(app.rail_cards()));
        let node = NodeId::local();
        let a = &app.states[&ProjectKey::local("/p")].assignments;
        time("own_pr×n", &|| {
            for x in a {
                std::hint::black_box(app.own_pr(&node, x));
            }
        });
    }
}
