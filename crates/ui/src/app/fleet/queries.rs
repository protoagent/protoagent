//! What the fleet dialogs show: name checks, new-session rows and setup, project rows and
//! the default parent folder for a new project.

use super::*;

impl App {
    /// Why the add dialog's name cannot be saved, if it cannot.
    pub fn add_id_problem(&self, a: &AddNode) -> Option<&'static str> {
        let id = a.id();
        if !nodes::valid_id(&id) {
            Some("Name: letters, digits, - _ . (up to 64)")
        } else if self.fl.fleet.get(&NodeId::new(&id)).is_some() {
            Some("A node with this name exists")
        } else {
            None
        }
    }

    /// `host` is a node already (the add dialog greys it out).
    pub fn is_node(&self, host: &str) -> bool {
        self.fl.fleet.nodes.iter().any(|v| v.node.host == host)
    }

    /// The live "project on node" row the new-session dialog points at.
    pub fn new_session_pick(&self) -> Option<Where> {
        let Some(Dialog::NewSession { filter, sel, .. }) = &self.fl.dialog else {
            return None;
        };
        self.new_session_rows(filter)
            .into_iter()
            .nth(*sel)
            .filter(|w| w.live)
    }

    /// The pickable agents of every project, and the current one, in `AGENT_ORDER`.
    pub fn new_session_agents(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .states
            .values()
            .flat_map(|p| {
                p.profiles
                    .iter()
                    .filter(|x| x.pickable)
                    .map(|x| x.name.clone())
            })
            .chain([self.launch.agent.clone()])
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let rank = |n: &String| {
            AGENT_ORDER
                .iter()
                .position(|x| x == n)
                .unwrap_or(usize::MAX)
        };
        names.sort_by_key(|n| (rank(n), n.clone()));
        names
    }

    /// Agents partitioned into `(available, unavailable)` for `node`, in `AGENT_ORDER`
    /// (plus any extra pickable profiles found on `node`).
    ///
    /// When `NodeConfigStatus::Loaded` is cached for `node`, agents whose client binary is
    /// reported as not installed are placed in `unavailable`. Unknown agents (such as `shell`)
    /// and nodes whose config has not yet loaded fall back to `pickable`.
    pub fn new_session_node_agents(&self, node: &NodeId) -> (Vec<String>, Vec<String>) {
        let pickable: std::collections::BTreeSet<String> = self
            .states
            .iter()
            .filter(|(p, _)| &p.node == node)
            .flat_map(|(_, st)| {
                st.profiles
                    .iter()
                    .filter(|x| x.pickable)
                    .map(|x| x.name.clone())
            })
            .collect();
        let clients = match self.fl.node_configs.get(node) {
            Some(NodeConfigStatus::Loaded(cfg)) => Some(cfg.clients.as_slice()),
            _ => None,
        };
        let is_installed = |name: &str| {
            clients
                .and_then(|list| list.iter().find(|c| c.id == name).map(|c| c.installed))
                .unwrap_or(true)
        };
        let mut avail = Vec::new();
        let mut unavail = Vec::new();
        for &name in &AGENT_ORDER {
            let s = name.to_string();
            let listed = pickable.contains(&s) || (pickable.is_empty() && s == self.launch.agent);
            if listed && is_installed(&s) {
                avail.push(s);
            } else {
                unavail.push(s);
            }
        }
        for name in pickable {
            if !AGENT_ORDER.contains(&name.as_str()) {
                if is_installed(&name) {
                    avail.push(name);
                } else {
                    unavail.push(name);
                }
            }
        }
        (avail, unavail)
    }

    /// Rows of the setup step: the agent, the launch settings it takes, and the view.
    pub fn setup_rows(&self) -> Vec<SetupRow> {
        let agents = self.new_session_agents();
        let mut rows = vec![SetupRow {
            title: "Agent",
            cur: agents
                .iter()
                .position(|a| *a == self.launch.agent)
                .unwrap_or(0),
            opts: agents
                .into_iter()
                .map(|a| (a.clone(), Msg::View(ViewMsg::SetAgent(a))))
                .collect(),
        }];
        let node = self
            .new_session_pick()
            .map(|w| w.project.node)
            .unwrap_or_else(NodeId::local);
        let set = |o| Msg::View(ViewMsg::SetLaunch(o));
        for f in crate::modal::launch_fields(
            &self.launch.agent,
            &self.launch.opts,
            self.launch.node_catalogs(&node),
        ) {
            rows.push(SetupRow {
                title: f.title,
                cur: f.cur,
                opts: f.opts.into_iter().map(|(l, o)| (l, set(o))).collect(),
            });
        }
        if persist::agent_caps(&self.launch.agent).headless {
            let view = |headless| {
                set(persist::LaunchOpts {
                    headless,
                    ..self.launch.opts.clone()
                })
            };
            rows.push(SetupRow {
                title: "View",
                cur: usize::from(self.launch.opts.headless),
                opts: vec![
                    ("Terminal".into(), view(false)),
                    ("Feed".into(), view(true)),
                ],
            });
        }
        rows
    }

    /// Parsed tokens from the new-session omni-input.
    ///
    /// Recognized tokens (`node`, `agent`, `model`, `effort`, `wt`/`worktree`) are separated
    /// from free-text project search `terms` so typing `agy opus proto` both configures the
    /// launch options and filters projects matching `proto`.
    pub fn parse_new_query(&self, filter: &str) -> ParsedNewQuery {
        let mut parsed = ParsedNewQuery::default();
        let agents = self.new_session_agents();
        let nodes: Vec<(NodeId, String)> = self
            .node_ids()
            .into_iter()
            .map(|n| {
                let host = self.node_host(&n);
                (n, host)
            })
            .collect();
        let active_node = NodeId::local();

        let mut eff_agent = self.launch.agent.clone();
        let mut fields = crate::modal::launch_fields(
            &eff_agent,
            &self.launch.opts,
            self.launch.node_catalogs(&active_node),
        );
        let mut dirty_fields = false;

        for tok in filter.split_whitespace() {
            let low = tok.to_ascii_lowercase();
            if parsed.node.is_none() {
                if let Some((id, _)) = nodes.iter().find(|(id, host)| {
                    id.as_str().eq_ignore_ascii_case(&low) || host.eq_ignore_ascii_case(&low)
                }) {
                    parsed.node = Some(id.clone());
                    continue;
                }
            }
            if let Some(a) = agents.iter().find(|a| a.eq_ignore_ascii_case(&low)) {
                let target_node = parsed.node.as_ref().unwrap_or(&active_node);
                let (avail, _) = self.new_session_node_agents(target_node);
                let allowed = avail.is_empty() || avail.iter().any(|x| x == a);
                if allowed {
                    if *a != eff_agent {
                        eff_agent = a.clone();
                        dirty_fields = true;
                    }
                    parsed.agent = Some(a.clone());
                }
                continue;
            }
            if matches!(low.as_str(), "wt" | "worktree") {
                parsed.worktree = true;
                continue;
            }
            if dirty_fields {
                let cat_node = parsed.node.as_ref().unwrap_or(&active_node);
                fields = crate::modal::launch_fields(
                    &eff_agent,
                    &self.launch.opts,
                    self.launch.node_catalogs(cat_node),
                );
                dirty_fields = false;
            }
            if let Some(mf) = fields.iter().find(|fl| fl.title == "Model") {
                if let Some((_, next)) = mf.opts.iter().find(|(l, _)| l.eq_ignore_ascii_case(&low))
                {
                    parsed.model = Some(next.model.clone());
                    continue;
                }
            }
            if let Some(ef) = fields.iter().find(|fl| fl.title == "Effort") {
                if let Some((_, next)) = ef.opts.iter().find(|(l, _)| l.eq_ignore_ascii_case(&low))
                {
                    parsed.effort = Some(next.effort.clone());
                    continue;
                }
            }
            parsed.terms.push(low);
        }
        parsed
    }

    pub fn new_session_rows(&self, filter: &str) -> Vec<Where> {
        let parsed = self.parse_new_query(filter);
        let nodes: std::collections::HashMap<NodeId, (String, bool)> = self
            .node_ids()
            .into_iter()
            .map(|n| (n.clone(), (self.node_host(&n), self.node_live(&n))))
            .collect();
        // one pass over rail_cards() (already in node order), not one per node
        let mut out = Vec::new();
        for c in self.rail_cards() {
            if let Some(ref target) = parsed.node {
                if &c.node != target {
                    continue;
                }
            }
            let Some((host, live)) = nodes.get(&c.node) else {
                continue;
            };
            let hit = parsed.terms.iter().all(|q| {
                [&c.name, &c.path, host]
                    .iter()
                    .any(|s| s.to_lowercase().contains(q))
            });
            if hit {
                out.push(Where {
                    project: c.key(),
                    name: c.name.clone(),
                    host: host.clone(),
                    live: *live,
                });
            }
        }
        out
    }

    /// Projects shown in step 1 of `Dialog::Projects`, filtered by name, path, or node.
    pub fn project_dialog_rows(&self, filter: &str) -> Vec<&data::HomeCard> {
        let q = filter.trim().to_lowercase();
        let mut out: Vec<&data::HomeCard> = self
            .rail_cards()
            .into_iter()
            .filter(|c| {
                q.is_empty()
                    || c.name.to_lowercase().contains(&q)
                    || c.path.to_lowercase().contains(&q)
                    || self.node_host(&c.node).to_lowercase().contains(&q)
            })
            .collect();
        out.sort_by_key(|c| (!c.node.is_local(), !c.general));
        out
    }

    /// Suggested parent directory for creating or browsing a new project on `node`.
    pub fn default_project_parent_for(&self, node: &NodeId) -> String {
        if node.is_local() {
            return self.default_project_parent();
        }
        let parent_of = |p: &str| {
            std::path::Path::new(p)
                .parent()
                .map(|x| x.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
        };
        if let Some(cur) = self.current_project() {
            if cur.node == *node {
                if let Some(p) = parent_of(&cur.path) {
                    return p;
                }
            }
        }
        if let Some(nv) = self.nodes.get(node) {
            if let Some(c) = nv.home.cards.iter().find(|c| !c.general) {
                if let Some(p) = parent_of(&c.path) {
                    return p;
                }
            }
            if let Some(c) = nv.home.cards.iter().find(|c| c.general) {
                return c.path.clone();
            }
        }
        "~".into()
    }

    /// Suggested parent directory for creating or browsing a new local project.
    pub fn default_project_parent(&self) -> String {
        let parent_of = |p: &str| {
            std::path::Path::new(p)
                .parent()
                .map(|x| x.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
        };
        if let Some(cur) = self.current_project() {
            if cur.node.is_local() && cur.path != data::general_path() {
                if let Some(p) = parent_of(&cur.path) {
                    return p;
                }
            }
        }
        if let Some(c) = self
            .local()
            .home
            .cards
            .iter()
            .find(|c| !c.general && c.path != data::general_path())
        {
            if let Some(p) = parent_of(&c.path) {
                return p;
            }
        }
        let projects = crate::home().join("projects");
        if projects.is_dir() {
            return projects.to_string_lossy().to_string();
        }
        crate::home().to_string_lossy().to_string()
    }
}
