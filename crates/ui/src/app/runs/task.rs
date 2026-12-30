//! The task composer of the Pipelines tab: its editor, `/` and `@` completion, and tasks loaded
//! from a file. The view is `views/run/task.rs`.

use super::RunsUi;
use crate::views::prompt::{self, Candidate, Query};
use crate::workspace::SlashCmd;
use crate::*;
use iced::widget::text_editor::{Action, Content, Edit, Motion};
use protoagent_core::project_config::SkillKind;
use std::io::Read as _;
use std::path::Path;

/// A task goes into the prompt of every agent step: a larger file is not a task.
const MAX_TASK_FILE_BYTES: u64 = 256 * 1024;

/// Task composer messages, `RunMsg::Task`.
#[derive(Debug, Clone)]
pub enum TaskMsg {
    /// replaces the text
    Set(String),
    Edit(ProjectKey, Action),
    /// moves the selection in the popover
    Move(ProjectKey, i32),
    /// puts the picked candidate in place of the token
    Pick(String),
    Dismiss,
    /// the toolbar's `/` and `@`: types the character and so opens the popover
    Insert(ProjectKey, char),
    FilesLoaded(ProjectKey, Result<Vec<String>, String>),
    /// From file…: the system file picker
    OpenFile(ProjectKey),
    /// the picked file's text, or why not; `cancelled` is not an error
    FileLoaded(Result<String, String>),
}

pub(crate) fn task_editor_id() -> iced::widget::Id {
    iced::widget::Id::new("pipeline-task")
}

impl RunsUi {
    /// A run can start: there is a task and no start is on its way.
    pub fn task_ready(&self) -> bool {
        !self.starting && self.task_editor.lines().any(|l| !l.text.trim().is_empty())
    }

    pub fn set_task(&mut self, text: &str) {
        self.task_editor = Content::with_text(text);
        self.reset_completion();
    }

    fn reset_completion(&mut self) {
        self.task_complete_idx = 0;
        self.task_dismissed = None;
    }

    /// Puts the cursor after the selection: an insert replaces selected text, and the toolbar
    /// only adds to the task.
    fn drop_selection(&mut self) {
        if self.task_editor.selection().is_some() {
            self.task_editor.perform(Action::Move(Motion::Right));
        }
    }

    /// Adds a loaded file at the cursor as paragraphs of its own: a blank line keeps it apart from
    /// the text on either side, so `fix` and `# Wave 1` do not become `fix# Wave 1`.
    fn insert_file(&mut self, text: &str) {
        self.drop_selection();
        let pos = self.task_editor.cursor().position;
        let (before, after) = (self.task_editor.line(pos.line))
            .and_then(|l| {
                let (before, after) = l.text.split_at_checked(pos.column)?;
                Some((!before.trim().is_empty(), !after.trim().is_empty()))
            })
            .unwrap_or_default();
        let gap = |needed: bool| if needed { "\n\n" } else { "" };
        let text = format!("{}{text}{}", gap(before), gap(after));
        let paste = Action::Edit(Edit::Paste(text.into()));
        self.task_editor.perform(paste);
        self.reset_completion();
    }

    /// The token at the cursor and what the popover offers for it in `p`; no candidates — the
    /// popover is closed.
    pub(crate) fn task_completion(&self, p: &ProjectState) -> Option<(Query, Vec<Candidate>)> {
        let q = prompt::active_query(&self.task_editor)
            .filter(|q| self.task_dismissed.as_deref() != Some(q.raw_key().as_str()))?;
        let items = match &q {
            Query::Slash { prefix, .. } => prompt::match_commands(commands(p), prefix),
            Query::File { prefix, .. } => {
                let key = p.key();
                let files = (self.task_files.as_ref())
                    .filter(|(of, _)| *of == key)
                    .map_or(&[][..], |(_, files)| files);
                prompt::match_files(files, prefix)
            }
        };
        (!items.is_empty()).then_some((q, items))
    }

    fn at_file(&self) -> bool {
        matches!(
            prompt::active_query(&self.task_editor),
            Some(Query::File { .. })
        )
    }
}

/// The project's skills and commands of every client, then what only `.claude/` lists.
fn commands(p: &ProjectState) -> Vec<SlashCmd> {
    let config = (p.config.skills.iter())
        .filter(|s| s.kind != SkillKind::Agent)
        .map(|s| (&s.name, &s.description));
    let claude = (p.commands.iter())
        .filter(|c| c.kind != "agent")
        .map(|c| (&c.name, &c.description));
    let mut out: Vec<SlashCmd> = Vec::new();
    for (name, description) in config.chain(claude) {
        if !out.iter().any(|c| c.name == *name) {
            out.push(SlashCmd {
                name: name.clone(),
                description: description.clone(),
                argument_hint: String::new(),
            });
        }
    }
    out
}

/// Where the file picker opens: the change packs, else the project.
fn task_dir(project: &str) -> String {
    let changes = format!("{project}/.protoagent/changes");
    if Path::new(&changes).is_dir() {
        changes
    } else {
        project.to_string()
    }
}

/// Reads a task file; a binary or a too large one is refused.
fn read_task_file(path: &str) -> Result<String, String> {
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_TASK_FILE_BYTES + 1).read_to_end(&mut raw))
        .map_err(|e| format!("{path}: {e}"))?;
    if raw.len() as u64 > MAX_TASK_FILE_BYTES {
        let max = protoagent_protocol::format_size(MAX_TASK_FILE_BYTES);
        return Err(format!("{path}: larger than {max}, not a task"));
    }
    let text = String::from_utf8(raw).map_err(|_| format!("{path}: not a text file"))?;
    let text = text.trim_end();
    if text.is_empty() {
        return Err(format!("{path}: the file is empty"));
    }
    Ok(text.to_string())
}

/// Asks for a file of this machine and reads it. `project` is a local project's folder.
async fn pick_task_file(project: Option<String>) -> Result<String, String> {
    let start = tokio::task::spawn_blocking(move || project.map(|p| task_dir(&p)))
        .await
        .map_err(|e| e.to_string())?;
    let path = pick_path("Load a task from a file", start, PickKind::File).await?;
    tokio::task::spawn_blocking(move || read_task_file(&path))
        .await
        .map_err(|e| e.to_string())?
}

impl App {
    pub(super) fn handle_task(&mut self, msg: TaskMsg) -> Task<Msg> {
        match msg {
            TaskMsg::Set(text) => {
                self.runs.set_task(&text);
                Task::none()
            }
            TaskMsg::Edit(project, action) => {
                let was_at_file = self.runs.at_file();
                if action.is_edit() {
                    self.runs.reset_completion();
                }
                self.runs.task_editor.perform(action);
                self.load_task_files(project, was_at_file)
            }
            TaskMsg::Move(project, delta) => {
                let count = (self.states.get(&project))
                    .and_then(|p| self.runs.task_completion(p))
                    .map_or(0, |(_, items)| items.len());
                self.runs.task_complete_idx =
                    prompt::step(self.runs.task_complete_idx, count, delta);
                Task::none()
            }
            TaskMsg::Pick(replacement) => {
                prompt::complete(&mut self.runs.task_editor, &replacement);
                self.runs.reset_completion();
                iced::widget::operation::focus(task_editor_id())
            }
            TaskMsg::Dismiss => {
                self.runs.task_dismissed =
                    prompt::active_query(&self.runs.task_editor).map(|q| q.raw_key());
                Task::none()
            }
            TaskMsg::Insert(project, c) => {
                let was_at_file = self.runs.at_file();
                self.runs.drop_selection();
                let editor = &mut self.runs.task_editor;
                let pos = editor.cursor().position;
                let glued = editor.line(pos.line).is_some_and(|l| {
                    (l.text.get(..pos.column))
                        .and_then(|before| before.chars().next_back())
                        .is_some_and(|prev| !prev.is_whitespace())
                });
                if glued {
                    editor.perform(Action::Edit(Edit::Insert(' ')));
                }
                editor.perform(Action::Edit(Edit::Insert(c)));
                self.runs.reset_completion();
                Task::batch([
                    self.load_task_files(project, was_at_file),
                    iced::widget::operation::focus(task_editor_id()),
                ])
            }
            TaskMsg::FilesLoaded(project, result) => {
                match result {
                    Ok(files) => {
                        if let Some(cached) = &mut self.runs.task_files {
                            if cached.0 == project {
                                cached.1 = files;
                            }
                        }
                    }
                    Err(e) => self.push_event(&format!("project files: {e}"), None),
                }
                Task::none()
            }
            TaskMsg::OpenFile(project) => {
                let dir = project.node.is_local().then_some(project.path);
                Task::perform(pick_task_file(dir), |r| {
                    Msg::Run(RunMsg::Task(TaskMsg::FileLoaded(r)))
                })
            }
            TaskMsg::FileLoaded(Ok(text)) => {
                if self.runs.task_editor.text().trim().is_empty() {
                    self.runs.set_task(&text);
                } else {
                    // what is already typed stays
                    self.runs.insert_file(&text);
                }
                iced::widget::operation::focus(task_editor_id())
            }
            TaskMsg::FileLoaded(Err(e)) => {
                if e != "cancelled" {
                    self.push_event(&e, None);
                }
                Task::none()
            }
        }
    }

    /// Lists the project's files when the cursor comes to an `@` token (`was_at_file` — it was at
    /// one already), so each new mention sees the files of now.
    fn load_task_files(&mut self, project: ProjectKey, was_at_file: bool) -> Task<Msg> {
        let cached = (self.runs.task_files.as_ref()).is_some_and(|(of, _)| *of == project);
        if !self.runs.at_file() || (was_at_file && cached) {
            return Task::none();
        }
        if !cached {
            self.runs.task_files = Some((project.clone(), Vec::new()));
        }
        let d = Daemon::for_node(&project.node);
        let root = project.path.clone();
        perform(
            move || {
                d.with_conn(|c| c.find_files(&root, 0))
                    .map(|r| r.files)
                    .map_err(|e| format!("{e:#}"))
            },
            move |r| Msg::Run(RunMsg::Task(TaskMsg::FilesLoaded(project, r))),
        )
    }

    /// The start key outside the editor: runs the task on the pipeline the Pipelines tab shows.
    pub(in crate::app) fn start_shown_pipeline(&self) -> Option<Msg> {
        let Screen::Project(key) = &self.screen else {
            return None;
        };
        let on_tab = self.project_tab_of(key) == ProjectTab::Pipelines && !self.runs.creating;
        let p = self.states.get(key).filter(|_| on_tab)?;
        let name = self.runs.shown(p)?;
        let valid = p
            .pipelines
            .iter()
            .any(|(n, spec)| n == name && spec.is_ok());
        (valid && self.runs.task_ready()).then(|| {
            Msg::Run(RunMsg::Start {
                project: key.clone(),
                pipeline: name.to_string(),
                trust: false,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protoagent_core::project::ProjectCommand;
    use protoagent_core::project_config::SkillEntry;

    fn skill(name: &str, kind: SkillKind) -> SkillEntry {
        SkillEntry {
            name: name.into(),
            kind,
            scope: Default::default(),
            client: "claude".into(),
            dir_path: String::new(),
            entry_path: String::new(),
            rel_path: String::new(),
            description: format!("{name} from the project"),
            allowed_tools: Vec::new(),
            files: Vec::new(),
            used_by: Vec::new(),
        }
    }

    fn app() -> (App, ProjectKey) {
        let mut app = App::default();
        let mut st = ProjectState {
            path: "/p".into(),
            ..Default::default()
        };
        st.config.skills = vec![
            skill("release", SkillKind::Skill),
            skill("reviewer", SkillKind::Agent),
            skill("retro", SkillKind::Command),
        ];
        st.commands = ["release", "ready"]
            .map(|name| ProjectCommand {
                name: name.into(),
                kind: "command".into(),
                ..Default::default()
            })
            .into();
        let key = st.key();
        app.states.insert(key.clone(), st);
        (app, key)
    }

    fn typed(app: &mut App, key: &ProjectKey, text: &str) -> usize {
        text.chars()
            .map(|c| {
                let action = Action::Edit(Edit::Insert(c));
                app.handle_task(TaskMsg::Edit(key.clone(), action)).units()
            })
            .sum()
    }

    fn offered(app: &App, key: &ProjectKey) -> Vec<String> {
        app.runs
            .task_completion(&app.states[key])
            .map(|(_, items)| items.iter().map(Candidate::replacement).collect())
            .unwrap_or_default()
    }

    #[test]
    fn slash_offers_skills_and_commands_once_and_picks_by_keys() {
        let (mut app, key) = app();
        typed(&mut app, &key, "do /re");
        assert_eq!(offered(&app, &key), ["/ready ", "/release ", "/retro "]);
        let _ = app.handle_task(TaskMsg::Move(key.clone(), -1));
        assert_eq!(app.runs.task_complete_idx, 2);
        let _ = app.handle_task(TaskMsg::Pick("/retro ".into()));
        assert_eq!(app.runs.task_editor.text(), "do /retro ");
        assert_eq!(app.runs.task_complete_idx, 0);
        assert!(offered(&app, &key).is_empty());
    }

    #[test]
    fn a_dismissed_popover_opens_again_with_the_next_character() {
        let (mut app, key) = app();
        typed(&mut app, &key, "/r");
        let _ = app.handle_task(TaskMsg::Dismiss);
        assert!(offered(&app, &key).is_empty());
        typed(&mut app, &key, "e");
        assert_eq!(offered(&app, &key).len(), 3);
    }

    #[test]
    fn files_are_listed_once_per_mention_and_belong_to_their_project() {
        let (mut app, key) = app();
        assert_eq!(typed(&mut app, &key, "see "), 0);
        assert_eq!(typed(&mut app, &key, "@sr"), 1, "one request per mention");
        let files = vec!["src/main.rs".to_string(), "README.md".into()];
        let other = ProjectKey::local("/other");
        let _ = app.handle_task(TaskMsg::FilesLoaded(
            other.clone(),
            Ok(vec!["src/x".into()]),
        ));
        assert!(offered(&app, &key).is_empty(), "another project's answer");
        let _ = app.handle_task(TaskMsg::FilesLoaded(key.clone(), Ok(files)));
        assert_eq!(offered(&app, &key), ["@src/main.rs "]);
        // the same text in another project asks for that project's files
        assert_eq!(typed(&mut app, &other, "c"), 1);
        assert!(offered(&app, &key).is_empty());
    }

    #[test]
    fn toolbar_triggers_start_a_token_of_their_own() {
        let (mut app, key) = app();
        let _ = app.handle_task(TaskMsg::Insert(key.clone(), '/'));
        assert_eq!(app.runs.task_editor.text(), "/");
        assert_eq!(offered(&app, &key).len(), 3);
        app.runs.set_task("fix");
        let end = Action::Move(Motion::DocumentEnd);
        let _ = app.handle_task(TaskMsg::Edit(key.clone(), end));
        let _ = app.handle_task(TaskMsg::Insert(key.clone(), '@'));
        assert_eq!(app.runs.task_editor.text(), "fix @");
        // a selection is kept
        app.runs.set_task("fix");
        let _ = app.handle_task(TaskMsg::Edit(key.clone(), Action::SelectAll));
        let _ = app.handle_task(TaskMsg::Insert(key, '/'));
        assert_eq!(app.runs.task_editor.text(), "fix /");
    }

    #[test]
    fn a_file_fills_an_empty_editor_and_adds_to_a_typed_task() {
        let (mut app, key) = app();
        let _ = app.handle_task(TaskMsg::FileLoaded(Ok("# Wave 1\n\nDo it".into())));
        assert_eq!(app.runs.task_editor.text(), "# Wave 1\n\nDo it");
        app.runs.set_task("typed");
        let _ = app.handle_task(TaskMsg::FileLoaded(Err("cancelled".into())));
        assert_eq!(app.runs.task_editor.text(), "typed");
        let _ = app.handle_task(TaskMsg::FileLoaded(Ok("# Wave 1".into())));
        assert_eq!(app.runs.task_editor.text(), "# Wave 1\n\ntyped");
        // a selected task is kept too: the file goes after it
        app.runs.set_task("typed");
        let _ = app.handle_task(TaskMsg::Edit(key.clone(), Action::SelectAll));
        let _ = app.handle_task(TaskMsg::FileLoaded(Ok("# Wave 1".into())));
        assert_eq!(app.runs.task_editor.text(), "typed\n\n# Wave 1");
        // in the middle of a line it is kept apart on both sides; on an empty line nothing is added
        app.runs.set_task("ab");
        let right = Action::Move(Motion::Right);
        let _ = app.handle_task(TaskMsg::Edit(key.clone(), right));
        let _ = app.handle_task(TaskMsg::FileLoaded(Ok("# Wave 1".into())));
        assert_eq!(app.runs.task_editor.text(), "a\n\n# Wave 1\n\nb");
        app.runs.set_task("typed\n");
        let end = Action::Move(Motion::DocumentEnd);
        let _ = app.handle_task(TaskMsg::Edit(key, end));
        let _ = app.handle_task(TaskMsg::FileLoaded(Ok("# Wave 1".into())));
        assert_eq!(app.runs.task_editor.text(), "typed\n# Wave 1");
    }

    #[test]
    fn task_files_are_bounded_text() {
        let dir = std::env::temp_dir().join(format!("pa-task-file-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".protoagent/changes")).unwrap();
        let root = dir.display().to_string();
        assert_eq!(task_dir(&root), format!("{root}/.protoagent/changes"));
        assert_eq!(task_dir("/no/such"), "/no/such");
        let read = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            read_task_file(&path.display().to_string())
        };
        assert_eq!(
            read("wave-1.md", b"# Wave\n\ntext\n\n").unwrap(),
            "# Wave\n\ntext"
        );
        assert!(read("bin", b"\xff\xfe\x00")
            .unwrap_err()
            .contains("not a text"));
        assert!(read("blank", b" \n").unwrap_err().contains("empty"));
        let big = vec![b'a'; MAX_TASK_FILE_BYTES as usize + 1];
        assert!(read("big", &big).unwrap_err().contains("larger than"));
        assert!(read_task_file("/no/such").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_run_needs_a_task_that_is_not_blank() {
        let (mut app, key) = app();
        app.screen = Screen::Project(key.clone());
        app.set_project_tab(key.clone(), ProjectTab::Pipelines);
        let toml = "name = \"p\"\n[[step]]\nid = \"code\"\nagent = \"claude\"\n";
        let spec = protoagent_core::pipeline::parse(toml, &[]).unwrap();
        app.states.get_mut(&key).unwrap().pipelines = vec![("p".into(), Ok(spec))];
        app.runs.set_task(" \n\n ");
        assert!(app.start_shown_pipeline().is_none());
        app.runs.set_task("\nfix");
        assert!(matches!(
            app.start_shown_pipeline(),
            Some(Msg::Run(RunMsg::Start { pipeline, .. })) if pipeline == "p"
        ));
        app.runs.starting = true;
        assert!(app.start_shown_pipeline().is_none());
        app.runs.starting = false;
        app.set_project_tab(key.clone(), ProjectTab::Roles);
        assert!(app.start_shown_pipeline().is_none());
    }
}
