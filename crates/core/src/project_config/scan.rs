//! Filesystem scanning, client binary probing, and entity cross-reference resolution.

use super::cache::{cached_user_hooks, cached_user_skills};
use super::{
    ClientBinaryProbe, ClientConfigEntry, ClientConfigKind, ConfigScope, EntityRef, EntityRefKind,
    HookEntry, InstalledClient, InstructionEntry, NodeAgentConfig, ProjectConfig, SkillEntry,
    SkillFile, SkillFileKind, SkillKind, BUILTIN_SLASH_COMMANDS, MAX_RULES_DEPTH, MAX_SKILL_DEPTH,
    MAX_SKILL_FILES, MAX_SUMMARY_CHARS, SKIP_DIRS,
};
use crate::pipeline::{Pipeline, StepKind};
use crate::roles::Role;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct NodeClientSpec {
    id: &'static str,
    label: &'static str,
    short_label: &'static str,
    bin: &'static str,
    config_rel: &'static str,
}

const NODE_CLIENT_SPECS: &[NodeClientSpec] = &[
    NodeClientSpec {
        id: "claude",
        label: "Claude Code",
        short_label: "Claude Code",
        bin: "claude",
        config_rel: ".claude/settings.json",
    },
    NodeClientSpec {
        id: "agy",
        label: "Antigravity CLI",
        short_label: "Antigravity",
        bin: "agy",
        config_rel: ".gemini/antigravity-cli/settings.json",
    },
    NodeClientSpec {
        id: "codex",
        label: "OpenAI Codex CLI",
        short_label: "Codex",
        bin: "codex",
        config_rel: ".codex/config.toml",
    },
    NodeClientSpec {
        id: "opencode",
        label: "OpenCode TUI",
        short_label: "OpenCode",
        bin: "opencode",
        config_rel: ".config/opencode/opencode.json",
    },
    NodeClientSpec {
        id: "gemini",
        label: "Gemini CLI",
        short_label: "Gemini",
        bin: "gemini",
        config_rel: ".gemini/settings.json",
    },
    NodeClientSpec {
        id: "kimi",
        label: "Kimi Code CLI",
        short_label: "Kimi",
        bin: "kimi",
        config_rel: ".kimi-code/config.toml",
    },
    NodeClientSpec {
        id: "cursor",
        label: "Cursor Agent CLI",
        short_label: "Cursor",
        bin: "cursor-agent",
        config_rel: ".cursor/cli-config.json",
    },
    NodeClientSpec {
        id: "shell",
        label: "Login shell",
        short_label: "Shell",
        bin: "sh",
        config_rel: "$SHELL",
    },
];

/// Probes built-in CLI agent binaries in the current process `PATH` (and `$SHELL`).
pub fn probe_installed_clients() -> Vec<ClientBinaryProbe> {
    probe_installed_clients_in(
        std::env::var_os("PATH").as_deref(),
        std::env::var("SHELL").ok().as_deref(),
    )
}

/// Deterministic variant of [`probe_installed_clients`] taking explicit `PATH` and `SHELL` values.
pub fn probe_installed_clients_in(
    path_env: Option<&std::ffi::OsStr>,
    shell_env: Option<&str>,
) -> Vec<ClientBinaryProbe> {
    let timeout = std::time::Duration::from_millis(1500);
    NODE_CLIENT_SPECS
        .iter()
        .map(|spec| {
            let bin_name = if spec.id == "shell" {
                shell_env.filter(|s| !s.is_empty()).unwrap_or("/bin/sh")
            } else {
                spec.bin
            };
            let found = protoagent_sys::find_in_path_in(bin_name, path_env);
            let Some(bin_path) = found else {
                return ClientBinaryProbe {
                    id: spec.id.into(),
                    installed: false,
                    binary_path: None,
                    version: None,
                };
            };
            let version = probe_binary_version(&bin_path, spec.id, timeout);
            ClientBinaryProbe {
                id: spec.id.into(),
                installed: true,
                binary_path: Some(bin_path.to_string_lossy().into_owned()),
                version,
            }
        })
        .collect()
}

fn probe_binary_version(
    bin: &Path,
    client_id: &str,
    timeout: std::time::Duration,
) -> Option<String> {
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("--version");
    let out = protoagent_sys::output_timeout(&mut cmd, timeout)
        .ok()
        .flatten()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let line = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    if !out.status.success() && line.len() > 40 {
        return None;
    }
    Some(clean_version_line(client_id, bin, line))
}

fn clean_version_line(client_id: &str, bin: &Path, raw: &str) -> String {
    let trimmed = raw.trim();
    let cleaned = if client_id == "shell" {
        let name = bin.file_name().and_then(|n| n.to_str()).unwrap_or("sh");
        if let Some((_, ver)) = trimmed.split_once("version ") {
            let short = ver.split([' ', '(', '-']).next().unwrap_or(ver).trim();
            format!("{name} {short}")
        } else {
            trimmed.to_string()
        }
    } else if let Some((first, _)) = trimmed.split_once(" (") {
        first.trim().to_string()
    } else {
        trimmed.to_string()
    };
    let mut s = cleaned;
    if s.chars().count() > 32 {
        s = s.chars().take(31).collect::<String>() + "…";
    }
    s
}

/// Scans user-level (`~`) agent configurations on a node and merges them with binary probes.
pub fn scan_node_config(user_home: &Path, probes: &[ClientBinaryProbe]) -> NodeAgentConfig {
    let mut instructions = Vec::new();
    scan_user_instructions(user_home, &mut instructions);
    instructions.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let mut skills_seen = BTreeMap::new();
    scan_user_skills(user_home, &mut skills_seen);
    let skills: Vec<SkillEntry> = skills_seen.into_values().collect();

    let mut hooks = Vec::new();
    scan_user_hooks(user_home, &mut hooks);
    hooks.sort_by(|a, b| {
        a.event
            .cmp(&b.event)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut client_configs = Vec::new();
    scan_user_client_configs(user_home, &mut client_configs);
    client_configs.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let clients = NODE_CLIENT_SPECS
        .iter()
        .map(|spec| {
            let probe = probes.iter().find(|p| p.id == spec.id);
            let (config_path, config_rel_path, config_exists) = if spec.id == "shell" {
                let shell = probe
                    .and_then(|p| p.binary_path.as_deref())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let exists = shell.is_some();
                (shell, "$SHELL".to_string(), exists)
            } else {
                let abs = user_home.join(spec.config_rel);
                let exists = abs.is_file();
                (
                    exists.then(|| abs.to_string_lossy().into_owned()),
                    format!("~/{}", spec.config_rel),
                    exists,
                )
            };
            InstalledClient {
                id: spec.id.into(),
                label: spec.label.into(),
                short_label: spec.short_label.into(),
                installed: probe.is_some_and(|p| p.installed),
                binary_path: probe.and_then(|p| p.binary_path.clone()),
                version: probe.and_then(|p| p.version.clone()),
                config_path,
                config_rel_path,
                config_exists,
                instruction_count: instructions.iter().filter(|i| i.client == spec.id).count(),
                skill_count: skills.iter().filter(|s| s.client == spec.id).count(),
                hook_count: hooks.iter().filter(|h| h.client == spec.id).count(),
                settings_count: client_configs
                    .iter()
                    .filter(|c| c.client == spec.id)
                    .count(),
            }
        })
        .collect();

    NodeAgentConfig {
        home: user_home.to_string_lossy().into_owned(),
        clients,
        instructions,
        skills,
        hooks,
        client_configs,
    }
}

/// Scans all 5 config categories for `project_dir` (and the process `HOME` if present), then
/// resolves role/pipeline cross-references and reverse `used_by` links.
pub fn scan(
    project_dir: &Path,
    roles: &[Role],
    pipelines: &[(String, std::result::Result<Pipeline, String>)],
) -> ProjectConfig {
    let user_home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    scan_with_home(project_dir, user_home.as_deref(), roles, pipelines)
}

/// Deterministic variant of [`scan`] taking an explicit `user_home` (useful in tests).
pub fn scan_with_home(
    project_dir: &Path,
    user_home: Option<&Path>,
    roles: &[Role],
    pipelines: &[(String, std::result::Result<Pipeline, String>)],
) -> ProjectConfig {
    // Skip user-home (~) scans for instructions and client configs because they are not used
    // in role/pipeline cross-linking below and all `ConfigScope::User` entries are filtered out.
    let instructions = scan_instructions(project_dir, None);
    let mut skills = scan_skills(project_dir, user_home);
    let mut hooks = scan_hooks(project_dir, user_home);
    let client_configs = scan_client_configs(project_dir, None);
    let integrations = super::edit::scan_integrations(project_dir);

    let mut role_refs: BTreeMap<String, Vec<EntityRef>> = BTreeMap::new();
    let mut pipeline_refs: BTreeMap<String, Vec<EntityRef>> = BTreeMap::new();

    for role in roles {
        let refs = resolve_role_refs(role, &skills, &hooks, project_dir);
        record_used_by(&role.name, &refs, &mut skills, &mut hooks);
        role_refs.insert(role.id.clone(), refs);
    }

    for (stem, res) in pipelines {
        if let Ok(pipeline) = res {
            let refs = resolve_pipeline_refs(pipeline, roles, &skills, &hooks, project_dir);
            let owner = format!("pipeline: {}", pipeline.name);
            record_used_by(&owner, &refs, &mut skills, &mut hooks);
            pipeline_refs.insert(stem.clone(), refs);
        }
    }

    for s in &mut skills {
        s.used_by.sort();
        s.used_by.dedup();
    }
    for h in &mut hooks {
        h.used_by.sort();
        h.used_by.dedup();
    }

    // Keep ProjectConfig strictly project-scoped; user (~) configs live on the Node screen.
    // Role/pipeline cross-links above still see user skills/hooks so global refs never break.
    ProjectConfig {
        instructions: instructions
            .into_iter()
            .filter(|e| e.scope == ConfigScope::Project)
            .collect(),
        skills: skills
            .into_iter()
            .filter(|e| e.scope == ConfigScope::Project)
            .collect(),
        hooks: hooks
            .into_iter()
            .filter(|e| e.scope == ConfigScope::Project)
            .collect(),
        client_configs: client_configs
            .into_iter()
            .filter(|e| e.scope == ConfigScope::Project)
            .collect(),
        integrations,
        role_refs,
        pipeline_refs,
    }
}

/// Resolves skills, commands, agents, hooks, model, effort, and worktree references from a role.
pub fn resolve_role_refs(
    role: &Role,
    skills: &[SkillEntry],
    hooks: &[HookEntry],
    project_dir: &Path,
) -> Vec<EntityRef> {
    let mut out = Vec::new();
    resolve_prompt_and_args(
        &role.prompt,
        &role.args,
        skills,
        hooks,
        project_dir,
        &mut out,
    );
    if role.worktree {
        push_unique_ref(
            &mut out,
            EntityRef {
                kind: EntityRefKind::Worktree,
                label: "worktree".into(),
                target_path: None,
                broken: false,
            },
        );
    }
    out
}

/// Resolves role references, transitive role skill/hook links, and inline agent step references
/// across a pipeline.
pub fn resolve_pipeline_refs(
    pipeline: &Pipeline,
    roles: &[Role],
    skills: &[SkillEntry],
    hooks: &[HookEntry],
    project_dir: &Path,
) -> Vec<EntityRef> {
    let mut out = Vec::new();
    for step in &pipeline.steps {
        match &step.kind {
            StepKind::Role { role: role_key } => {
                if let Some(r) = roles
                    .iter()
                    .find(|r| r.id == *role_key || r.name == *role_key)
                {
                    push_unique_ref(
                        &mut out,
                        EntityRef {
                            kind: EntityRefKind::Role,
                            label: r.name.clone(),
                            target_path: None,
                            broken: false,
                        },
                    );
                    for transitive in resolve_role_refs(r, skills, hooks, project_dir) {
                        if matches!(
                            transitive.kind,
                            EntityRefKind::Skill
                                | EntityRefKind::Command
                                | EntityRefKind::Agent
                                | EntityRefKind::Hook
                                | EntityRefKind::Broken
                        ) {
                            push_unique_ref(&mut out, transitive);
                        }
                    }
                } else {
                    push_unique_ref(
                        &mut out,
                        EntityRef {
                            kind: EntityRefKind::Broken,
                            label: format!("role: {role_key} · missing"),
                            target_path: None,
                            broken: true,
                        },
                    );
                }
            }
            StepKind::Agent { prompt, args, .. } => {
                resolve_prompt_and_args(prompt, args, skills, hooks, project_dir, &mut out);
            }
            StepKind::Run { .. } | StepKind::Gate { .. } => {}
        }
    }
    out
}

fn resolve_prompt_and_args(
    prompt: &str,
    args: &[String],
    skills: &[SkillEntry],
    hooks: &[HookEntry],
    project_dir: &Path,
    out: &mut Vec<EntityRef>,
) {
    for raw in prompt.split_whitespace() {
        let tok = raw.trim_matches(|c: char| {
            matches!(c, ',' | ';' | ':' | '(' | ')' | '[' | ']' | '"' | '\'')
        });
        if let Some(name) = tok.strip_prefix('/') {
            if !valid_entity_token(name) {
                continue;
            }
            if BUILTIN_SLASH_COMMANDS.contains(&tok) {
                continue;
            }
            if let Some(found) = find_skill(skills, name, &[SkillKind::Skill, SkillKind::Command]) {
                let kind = match found.kind {
                    SkillKind::Command => EntityRefKind::Command,
                    SkillKind::Skill => EntityRefKind::Skill,
                    SkillKind::Agent => EntityRefKind::Agent,
                };
                push_unique_ref(
                    out,
                    EntityRef {
                        kind,
                        label: tok.to_string(),
                        target_path: Some(found.entry_path.clone()),
                        broken: false,
                    },
                );
            } else {
                push_unique_ref(
                    out,
                    EntityRef {
                        kind: EntityRefKind::Broken,
                        label: format!("{tok} · missing"),
                        target_path: None,
                        broken: true,
                    },
                );
            }
        } else if let Some(name) = tok.strip_prefix('@') {
            if !valid_entity_token(name) {
                continue;
            }
            if let Some(found) = find_skill(skills, name, &[SkillKind::Agent]) {
                push_unique_ref(
                    out,
                    EntityRef {
                        kind: EntityRefKind::Agent,
                        label: tok.to_string(),
                        target_path: Some(found.entry_path.clone()),
                        broken: false,
                    },
                );
            } else {
                push_unique_ref(
                    out,
                    EntityRef {
                        kind: EntityRefKind::Broken,
                        label: format!("{tok} · missing"),
                        target_path: None,
                        broken: true,
                    },
                );
            }
        }
    }

    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--settings" => {
                let Some(raw_path) = it.next() else {
                    continue;
                };
                let resolved = resolve_against(project_dir, raw_path);
                let file_name = Path::new(raw_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(raw_path.as_str());
                let matched_hook = hooks
                    .iter()
                    .find(|h| paths_match(&h.source_path, &resolved));
                if let Some(h) = matched_hook {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Hook,
                            label: format!("hook: {file_name}"),
                            target_path: Some(h.source_path.clone()),
                            broken: false,
                        },
                    );
                } else if resolved.is_file() {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Hook,
                            label: format!("hook: {file_name}"),
                            target_path: Some(resolved.to_string_lossy().into_owned()),
                            broken: false,
                        },
                    );
                } else {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Broken,
                            label: format!("hook: {file_name} · missing"),
                            target_path: None,
                            broken: true,
                        },
                    );
                }
            }
            "--model" => {
                if let Some(m) = it.next() {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Model,
                            label: m.clone(),
                            target_path: None,
                            broken: false,
                        },
                    );
                }
            }
            "--effort" => {
                if let Some(e) = it.next() {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Effort,
                            label: e.clone(),
                            target_path: None,
                            broken: false,
                        },
                    );
                }
            }
            "--agent" => {
                let Some(name) = it.next() else {
                    continue;
                };
                if let Some(found) = find_skill(skills, name, &[SkillKind::Agent]) {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Agent,
                            label: format!("@{name}"),
                            target_path: Some(found.entry_path.clone()),
                            broken: false,
                        },
                    );
                } else {
                    push_unique_ref(
                        out,
                        EntityRef {
                            kind: EntityRefKind::Broken,
                            label: format!("@{name} · missing"),
                            target_path: None,
                            broken: true,
                        },
                    );
                }
            }
            _ => {}
        }
    }
}

fn valid_entity_token(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && name.bytes().any(|b| b.is_ascii_alphanumeric())
}

fn find_skill<'a>(
    skills: &'a [SkillEntry],
    name: &str,
    kinds: &[SkillKind],
) -> Option<&'a SkillEntry> {
    // Prefer project scope over user scope when both exist.
    skills
        .iter()
        .find(|s| s.name == name && kinds.contains(&s.kind) && s.scope == ConfigScope::Project)
        .or_else(|| {
            skills
                .iter()
                .find(|s| s.name == name && kinds.contains(&s.kind))
        })
}

fn record_used_by(
    owner: &str,
    refs: &[EntityRef],
    skills: &mut [SkillEntry],
    hooks: &mut [HookEntry],
) {
    for r in refs {
        if r.broken {
            continue;
        }
        let Some(target) = r.target_path.as_deref() else {
            continue;
        };
        match r.kind {
            EntityRefKind::Skill | EntityRefKind::Command | EntityRefKind::Agent => {
                for s in skills.iter_mut() {
                    if s.entry_path == target {
                        s.used_by.push(owner.to_string());
                    }
                }
            }
            EntityRefKind::Hook => {
                for h in hooks.iter_mut() {
                    if h.source_path == target {
                        h.used_by.push(owner.to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

fn push_unique_ref(out: &mut Vec<EntityRef>, item: EntityRef) {
    if !out.contains(&item) {
        out.push(item);
    }
}

fn resolve_against(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

fn paths_match(a: &str, b: &Path) -> bool {
    let pa = Path::new(a);
    if pa == b {
        return true;
    }
    match (std::fs::canonicalize(pa), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

// ── Instructions & Rules ──

fn scan_instructions(project_dir: &Path, user_home: Option<&Path>) -> Vec<InstructionEntry> {
    let mut out = Vec::new();
    let project_files = [
        ("CLAUDE.md", "claude"),
        ("CLAUDE.local.md", "claude"),
        ("AGENTS.md", "shared"),
        (".gemini/GEMINI.md", "agy"),
    ];
    for (rel, client) in project_files {
        let p = project_dir.join(rel);
        if let Some(entry) = read_instruction(&p, rel, ConfigScope::Project, client) {
            out.push(entry);
        }
    }
    collect_rule_files(
        &project_dir.join(".claude/rules"),
        project_dir,
        ConfigScope::Project,
        "claude",
        false,
        0,
        &mut out,
    );

    if let Some(home) = user_home {
        scan_user_instructions(home, &mut out);
    }

    out.sort_by(|a, b| {
        a.scope
            .cmp(&b.scope)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    out
}

fn scan_user_instructions(home: &Path, out: &mut Vec<InstructionEntry>) {
    let user_files = [
        (".claude/CLAUDE.md", "claude"),
        (".codex/AGENTS.md", "codex"),
        (".gemini/GEMINI.md", "agy"),
    ];
    for (rel, client) in user_files {
        let p = home.join(rel);
        let shown = format!("~/{rel}");
        if let Some(entry) = read_instruction(&p, &shown, ConfigScope::User, client) {
            out.push(entry);
        }
    }
    collect_rule_files(
        &home.join(".claude/rules"),
        home,
        ConfigScope::User,
        "claude",
        true,
        0,
        out,
    );
}

fn collect_rule_files(
    dir: &Path,
    root: &Path,
    scope: ConfigScope,
    client: &str,
    tilde_prefix: bool,
    depth: usize,
    out: &mut Vec<InstructionEntry>,
) {
    if depth > MAX_RULES_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let name = e.file_name();
        let name_s = name.to_string_lossy();
        if p.is_dir() {
            if !SKIP_DIRS.contains(&name_s.as_ref()) {
                collect_rule_files(&p, root, scope, client, tilde_prefix, depth + 1, out);
            }
        } else if p.extension().and_then(|x| x.to_str()) == Some("md") && p.is_file() {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let shown = if tilde_prefix {
                format!("~/{rel}")
            } else {
                rel
            };
            if let Some(entry) = read_instruction(&p, &shown, scope, client) {
                out.push(entry);
            }
        }
    }
}

fn read_instruction(
    path: &Path,
    rel_path: &str,
    scope: ConfigScope,
    client: &str,
) -> Option<InstructionEntry> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let lines = raw.lines().count();
    let summary = first_summary_line(&raw);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel_path)
        .to_string();
    Some(InstructionEntry {
        name,
        path: path.to_string_lossy().into_owned(),
        rel_path: rel_path.to_string(),
        scope,
        client: client.to_string(),
        lines,
        size: meta.len(),
        summary,
    })
}

fn first_summary_line(raw: &str) -> String {
    let mut lines = raw.lines();
    let first = lines.next().map(str::trim);
    let body_lines: Vec<&str> = if first == Some("---") {
        let mut skipped = Vec::new();
        let mut past = false;
        for l in lines {
            if !past {
                if l.trim() == "---" {
                    past = true;
                }
                continue;
            }
            skipped.push(l);
        }
        skipped
    } else {
        raw.lines().collect()
    };
    for line in body_lines {
        let t = line.trim().trim_start_matches('#').trim();
        if !t.is_empty() && !t.starts_with("<!--") {
            return truncate_chars(t, MAX_SUMMARY_CHARS);
        }
    }
    String::new()
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{}…", collected.trim_end())
    } else {
        collected
    }
}

// ── Skills, Commands & Subagents ──

fn scan_skills(project_dir: &Path, user_home: Option<&Path>) -> Vec<SkillEntry> {
    let mut seen: BTreeMap<(ConfigScope, SkillKind, String), SkillEntry> = BTreeMap::new();

    let project_roots = [
        (project_dir.join(".claude"), "claude", false),
        (project_dir.join(".agent"), "agy", false),
        (project_dir.join(".agents"), "shared", false),
    ];
    for (base, client, _) in project_roots {
        scan_skill_root(
            &base,
            project_dir,
            ConfigScope::Project,
            client,
            false,
            &mut seen,
        );
    }

    if let Some(home) = user_home {
        for entry in cached_user_skills(home) {
            seen.entry((entry.scope, entry.kind, entry.name.clone()))
                .or_insert(entry);
        }
    }

    seen.into_values().collect()
}

pub(super) fn scan_user_skills(
    home: &Path,
    seen: &mut BTreeMap<(ConfigScope, SkillKind, String), SkillEntry>,
) {
    scan_skill_root(
        &home.join(".claude"),
        home,
        ConfigScope::User,
        "claude",
        true,
        seen,
    );
    scan_skill_dir(
        &home.join(".gemini/antigravity-cli/skills"),
        home,
        ConfigScope::User,
        "agy",
        true,
        seen,
    );
    scan_skill_dir(
        &home.join(".gemini/antigravity-cli/builtin/skills"),
        home,
        ConfigScope::User,
        "agy",
        true,
        seen,
    );
    scan_skill_dir(
        &home.join(".codex/skills"),
        home,
        ConfigScope::User,
        "codex",
        true,
        seen,
    );
}

fn scan_skill_root(
    base: &Path,
    display_root: &Path,
    scope: ConfigScope,
    client: &str,
    tilde_prefix: bool,
    seen: &mut BTreeMap<(ConfigScope, SkillKind, String), SkillEntry>,
) {
    scan_skill_dir(
        &base.join("skills"),
        display_root,
        scope,
        client,
        tilde_prefix,
        seen,
    );
    scan_md_entries(
        &base.join("commands"),
        SkillKind::Command,
        display_root,
        scope,
        client,
        tilde_prefix,
        seen,
    );
    scan_md_entries(
        &base.join("agents"),
        SkillKind::Agent,
        display_root,
        scope,
        client,
        tilde_prefix,
        seen,
    );
}

fn scan_skill_dir(
    skills_dir: &Path,
    display_root: &Path,
    scope: ConfigScope,
    client: &str,
    tilde_prefix: bool,
    seen: &mut BTreeMap<(ConfigScope, SkillKind, String), SkillEntry>,
) {
    let Ok(rd) = std::fs::read_dir(skills_dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let dir = e.path();
        if !dir.is_dir() {
            continue;
        }
        let entry = dir.join("SKILL.md");
        if !entry.is_file() {
            continue;
        }
        let Some(name) = e.file_name().to_str().map(String::from) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let key = (scope, SkillKind::Skill, name.clone());
        if seen.contains_key(&key) {
            continue;
        }
        let (description, allowed_tools) = read_frontmatter(&entry);
        let mut files = Vec::new();
        walk_skill_files(&dir, &dir, 0, &mut files);
        files.sort_by(|a, b| {
            a.kind
                .cmp(&b.kind)
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
        let rel = entry
            .strip_prefix(display_root)
            .unwrap_or(&entry)
            .to_string_lossy()
            .replace('\\', "/");
        let rel_path = if tilde_prefix {
            format!("~/{rel}")
        } else {
            rel
        };
        seen.insert(
            key,
            SkillEntry {
                name,
                kind: SkillKind::Skill,
                scope,
                client: client.to_string(),
                dir_path: dir.to_string_lossy().into_owned(),
                entry_path: entry.to_string_lossy().into_owned(),
                rel_path,
                description,
                allowed_tools,
                files,
                used_by: Vec::new(),
            },
        );
    }
}

fn scan_md_entries(
    dir: &Path,
    kind: SkillKind,
    display_root: &Path,
    scope: ConfigScope,
    client: &str,
    tilde_prefix: bool,
    seen: &mut BTreeMap<(ConfigScope, SkillKind, String), SkillEntry>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("md") || !p.is_file() {
            continue;
        }
        let Some(name) = p.file_stem().and_then(|s| s.to_str()).map(String::from) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let key = (scope, kind, name.clone());
        if seen.contains_key(&key) {
            continue;
        }
        let (description, allowed_tools) = read_frontmatter(&p);
        let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
        let rel = p
            .strip_prefix(display_root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        let rel_path = if tilde_prefix {
            format!("~/{rel}")
        } else {
            rel
        };
        let file_name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&name)
            .to_string();
        let abs = p.to_string_lossy().into_owned();
        seen.insert(
            key,
            SkillEntry {
                name,
                kind,
                scope,
                client: client.to_string(),
                dir_path: dir.to_string_lossy().into_owned(),
                entry_path: abs.clone(),
                rel_path,
                description,
                allowed_tools,
                files: vec![SkillFile {
                    rel_path: file_name,
                    abs_path: abs,
                    size,
                    kind: SkillFileKind::Entry,
                }],
                used_by: Vec::new(),
            },
        );
    }
}

fn walk_skill_files(root: &Path, dir: &Path, depth: usize, out: &mut Vec<SkillFile>) {
    if depth > MAX_SKILL_DEPTH || out.len() >= MAX_SKILL_FILES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if out.len() >= MAX_SKILL_FILES {
            return;
        }
        let p = e.path();
        let name = e.file_name();
        let name_s = name.to_string_lossy();
        if p.is_dir() {
            if !SKIP_DIRS.contains(&name_s.as_ref()) {
                walk_skill_files(root, &p, depth + 1, out);
            }
            continue;
        }
        let Ok(meta) = std::fs::metadata(&p) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let rel = p
            .strip_prefix(root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        let kind = classify_skill_file(&rel);
        out.push(SkillFile {
            rel_path: rel,
            abs_path: p.to_string_lossy().into_owned(),
            size: meta.len(),
            kind,
        });
    }
}

fn classify_skill_file(rel: &str) -> SkillFileKind {
    if rel == "SKILL.md" {
        return SkillFileKind::Entry;
    }
    let ext = Path::new(rel)
        .extension()
        .and_then(|x| x.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if rel.starts_with("scripts/")
        || matches!(
            ext.as_str(),
            "py" | "sh" | "bash" | "zsh" | "js" | "ts" | "rb" | "pl"
        )
    {
        SkillFileKind::Script
    } else if rel.starts_with("references/")
        || rel.starts_with("docs/")
        || matches!(ext.as_str(), "md" | "txt")
    {
        SkillFileKind::Reference
    } else {
        SkillFileKind::Asset
    }
}

fn read_frontmatter(path: &Path) -> (String, Vec<String>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (String::new(), Vec::new());
    };
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (String::new(), Vec::new());
    }
    let mut description = String::new();
    let mut allowed_tools = Vec::new();
    let mut in_tools_list = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            break;
        }
        if in_tools_list {
            if let Some(item) = trimmed.strip_prefix("- ") {
                let v = item.trim().trim_matches(['"', '\'']);
                if !v.is_empty() {
                    allowed_tools.push(v.to_string());
                }
                continue;
            }
            in_tools_list = false;
        }
        if let Some(rest) = trimmed.strip_prefix("description:") {
            description = rest.trim().trim_matches(['"', '\'']).to_string();
        } else if let Some(rest) = trimmed.strip_prefix("allowed-tools:") {
            let val = rest.trim();
            if val.is_empty() {
                in_tools_list = true;
            } else {
                for part in val.trim_matches(['[', ']']).split(',') {
                    let v = part.trim().trim_matches(['"', '\'']);
                    if !v.is_empty() {
                        allowed_tools.push(v.to_string());
                    }
                }
            }
        }
    }
    (description, allowed_tools)
}

// ── Hooks ──

fn scan_hooks(project_dir: &Path, user_home: Option<&Path>) -> Vec<HookEntry> {
    let mut out = Vec::new();

    for (rel, client) in [
        (".claude/settings.json", "claude"),
        (".claude/settings.local.json", "claude"),
    ] {
        parse_json_hooks(
            &project_dir.join(rel),
            rel,
            project_dir,
            ConfigScope::Project,
            client,
            &mut out,
        );
    }

    let pa_hooks = project_dir.join(".protoagent/hooks");
    if let Ok(rd) = std::fs::read_dir(&pa_hooks) {
        let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        files.sort();
        for p in files {
            if p.extension().and_then(|x| x.to_str()) == Some("json") && p.is_file() {
                let rel = p
                    .strip_prefix(project_dir)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                parse_json_hooks(
                    &p,
                    &rel,
                    project_dir,
                    ConfigScope::Project,
                    "protoagent",
                    &mut out,
                );
            }
        }
    }

    parse_codex_notify(
        &project_dir.join(".codex/config.toml"),
        ".codex/config.toml",
        project_dir,
        ConfigScope::Project,
        &mut out,
    );

    if let Some(home) = user_home {
        out.extend(cached_user_hooks(home));
    }

    out.sort_by(|a, b| {
        a.scope
            .cmp(&b.scope)
            .then_with(|| a.event.cmp(&b.event))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub(super) fn scan_user_hooks(home: &Path, out: &mut Vec<HookEntry>) {
    for (rel, client) in [
        (".claude/settings.json", "claude"),
        (".gemini/antigravity-cli/settings.json", "agy"),
    ] {
        let shown = format!("~/{rel}");
        parse_json_hooks(
            &home.join(rel),
            &shown,
            home,
            ConfigScope::User,
            client,
            out,
        );
    }
    parse_codex_notify(
        &home.join(".codex/config.toml"),
        "~/.codex/config.toml",
        home,
        ConfigScope::User,
        out,
    );
}

fn parse_json_hooks(
    path: &Path,
    rel_path: &str,
    base_dir: &Path,
    scope: ConfigScope,
    client: &str,
    out: &mut Vec<HookEntry>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    let Some(hooks_obj) = val.get("hooks").and_then(|v| v.as_object()) else {
        return;
    };
    let source_path = path.to_string_lossy().into_owned();
    let mut seq = 0usize;
    for (event, list) in hooks_obj {
        let Some(items) = list.as_array() else {
            continue;
        };
        for item in items {
            let matcher = item
                .get("matcher")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(inner) = item.get("hooks").and_then(|v| v.as_array()) {
                for h in inner {
                    let Some(cmd) = h.get("command").and_then(|c| c.as_str()) else {
                        continue;
                    };
                    if cmd.trim().is_empty() {
                        continue;
                    }
                    seq += 1;
                    out.push(HookEntry {
                        id: format!("{rel_path}#{event}:{seq}"),
                        event: event.clone(),
                        matcher: matcher.clone(),
                        command: cmd.to_string(),
                        source_path: source_path.clone(),
                        rel_path: rel_path.to_string(),
                        script_path: resolve_hook_script(cmd, base_dir),
                        scope,
                        client: client.to_string(),
                        used_by: Vec::new(),
                    });
                }
            } else if let Some(cmd) = item.get("command").and_then(|c| c.as_str()) {
                if cmd.trim().is_empty() {
                    continue;
                }
                seq += 1;
                out.push(HookEntry {
                    id: format!("{rel_path}#{event}:{seq}"),
                    event: event.clone(),
                    matcher,
                    command: cmd.to_string(),
                    source_path: source_path.clone(),
                    rel_path: rel_path.to_string(),
                    script_path: resolve_hook_script(cmd, base_dir),
                    scope,
                    client: client.to_string(),
                    used_by: Vec::new(),
                });
            }
        }
    }
}

fn parse_codex_notify(
    path: &Path,
    rel_path: &str,
    base_dir: &Path,
    scope: ConfigScope,
    out: &mut Vec<HookEntry>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = raw.parse::<toml::Table>() else {
        return;
    };
    let Some(notify) = val.get("notify") else {
        return;
    };
    let command = match notify {
        toml::Value::String(s) => s.trim().to_string(),
        toml::Value::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        _ => return,
    };
    if command.is_empty() {
        return;
    }
    out.push(HookEntry {
        id: format!("{rel_path}#notify:1"),
        event: "notify".into(),
        matcher: String::new(),
        script_path: resolve_hook_script(&command, base_dir),
        command,
        source_path: path.to_string_lossy().into_owned(),
        rel_path: rel_path.to_string(),
        scope,
        client: "codex".into(),
        used_by: Vec::new(),
    });
}

fn resolve_hook_script(command: &str, base_dir: &Path) -> Option<String> {
    let base_str = base_dir.to_string_lossy();
    for raw in command.split_whitespace() {
        let tok = raw.trim_matches(['"', '\'', ';']);
        let expanded = tok
            .replace("$CLAUDE_PROJECT_DIR", &base_str)
            .replace("${CLAUDE_PROJECT_DIR}", &base_str);
        if expanded.is_empty() || expanded.starts_with('-') {
            continue;
        }
        let candidate = if Path::new(&expanded).is_absolute() {
            PathBuf::from(&expanded)
        } else if expanded.contains('/') {
            base_dir.join(&expanded)
        } else {
            continue;
        };
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

// ── Client Settings, MCP & Profiles ──

fn scan_client_configs(project_dir: &Path, user_home: Option<&Path>) -> Vec<ClientConfigEntry> {
    let mut out = Vec::new();

    let project_specs = [
        (
            ".claude/settings.json",
            ClientConfigKind::Settings,
            "claude",
        ),
        (
            ".claude/settings.local.json",
            ClientConfigKind::Settings,
            "claude",
        ),
        (".mcp.json", ClientConfigKind::Mcp, "claude"),
        (".codex/config.toml", ClientConfigKind::Settings, "codex"),
        ("opencode.json", ClientConfigKind::Settings, "opencode"),
    ];
    for (rel, kind, client) in project_specs {
        if let Some(e) = read_client_config(
            &project_dir.join(rel),
            rel,
            kind,
            ConfigScope::Project,
            client,
        ) {
            out.push(e);
        }
    }
    scan_profile_dir(
        &project_dir.join(".protoagent/agents.d"),
        project_dir,
        ConfigScope::Project,
        false,
        &mut out,
    );

    if let Some(home) = user_home {
        scan_user_client_configs(home, &mut out);
    }

    out.sort_by(|a, b| {
        a.scope
            .cmp(&b.scope)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    out
}

fn scan_user_client_configs(home: &Path, out: &mut Vec<ClientConfigEntry>) {
    for (rel, kind, client) in [
        (
            ".claude/settings.json",
            ClientConfigKind::Settings,
            "claude",
        ),
        (".claude.json", ClientConfigKind::Mcp, "claude"),
        (".codex/config.toml", ClientConfigKind::Settings, "codex"),
        (
            ".gemini/antigravity-cli/settings.json",
            ClientConfigKind::Settings,
            "agy",
        ),
        (
            ".config/opencode/opencode.json",
            ClientConfigKind::Settings,
            "opencode",
        ),
    ] {
        let shown = format!("~/{rel}");
        if let Some(e) =
            read_client_config(&home.join(rel), &shown, kind, ConfigScope::User, client)
        {
            // Skip ~/.claude.json when it carries no MCP servers (avoid noisy UI state file).
            if rel == ".claude.json" && e.servers.is_empty() {
                continue;
            }
            out.push(e);
        }
    }
    scan_profile_dir(
        &home.join(".protoagent/agents.d"),
        home,
        ConfigScope::User,
        true,
        out,
    );
}

fn scan_profile_dir(
    dir: &Path,
    display_root: &Path,
    scope: ConfigScope,
    tilde_prefix: bool,
    out: &mut Vec<ClientConfigEntry>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    files.sort();
    for p in files {
        if p.extension().and_then(|x| x.to_str()) != Some("toml") || !p.is_file() {
            continue;
        }
        let rel = p
            .strip_prefix(display_root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        let shown = if tilde_prefix {
            format!("~/{rel}")
        } else {
            rel
        };
        let client = std::fs::read_to_string(&p)
            .ok()
            .map(|raw| infer_profile_client(&raw))
            .unwrap_or("protoagent");
        if let Some(e) = read_client_config(&p, &shown, ClientConfigKind::Profile, scope, client) {
            out.push(e);
        }
    }
}

pub(super) fn infer_profile_client(raw: &str) -> &'static str {
    use crate::agent::AgentKind;
    if let Ok(profile) = toml::from_str::<crate::profiles::Profile>(raw) {
        if profile.name == "shell" {
            return "shell";
        }
        return profile.kind().config_client_name();
    }
    if let Ok(val) = toml::from_str::<toml::Value>(raw) {
        if let Some(name) = val.get("name").and_then(toml::Value::as_str) {
            if name == "shell" {
                return "shell";
            }
            return AgentKind::from_name(name).config_client_name();
        }
    }
    "protoagent"
}

fn read_client_config(
    path: &Path,
    rel_path: &str,
    kind: ClientConfigKind,
    scope: ConfigScope,
    client: &str,
) -> Option<ClientConfigEntry> {
    if !path.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let (summary, servers) = match kind {
        ClientConfigKind::Mcp => summarize_mcp_json(&raw),
        ClientConfigKind::Profile => (summarize_profile_toml(&raw), Vec::new()),
        ClientConfigKind::Settings => {
            if path.extension().and_then(|x| x.to_str()) == Some("toml") {
                (summarize_toml_keys(&raw), Vec::new())
            } else {
                summarize_settings_json(&raw)
            }
        }
    };
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel_path)
        .to_string();
    Some(ClientConfigEntry {
        name,
        kind,
        path: path.to_string_lossy().into_owned(),
        rel_path: rel_path.to_string(),
        scope,
        client: client.to_string(),
        summary,
        servers,
    })
}

fn summarize_mcp_json(raw: &str) -> (String, Vec<String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return ("invalid JSON".into(), Vec::new());
    };
    let Some(obj) = val.get("mcpServers").and_then(|v| v.as_object()) else {
        return ("0 MCP servers".into(), Vec::new());
    };
    let mut servers: Vec<String> = obj.keys().cloned().collect();
    servers.sort();
    let summary = if servers.is_empty() {
        "0 MCP servers".into()
    } else {
        format!("{} MCP: {}", servers.len(), servers.join(", "))
    };
    (summary, servers)
}

fn summarize_settings_json(raw: &str) -> (String, Vec<String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return ("invalid JSON".into(), Vec::new());
    };
    let Some(obj) = val.as_object() else {
        return (String::new(), Vec::new());
    };
    let mut parts = Vec::new();
    let mut servers = Vec::new();
    if let Some(mcp) = obj.get("mcpServers").and_then(|v| v.as_object()) {
        servers = mcp.keys().cloned().collect();
        servers.sort();
        if !servers.is_empty() {
            parts.push(format!("{} MCP", servers.len()));
        }
    }
    if let Some(hooks) = obj.get("hooks").and_then(|v| v.as_object()) {
        if !hooks.is_empty() {
            parts.push(format!("{} hook events", hooks.len()));
        }
    }
    if let Some(plugins) = obj.get("enabledPlugins").and_then(|v| v.as_object()) {
        if !plugins.is_empty() {
            let on = plugins
                .values()
                .filter(|v| v.as_bool() == Some(true))
                .count();
            parts.push(format!("plugins {on}/{}", plugins.len()));
        }
    }
    if let Some(model) = obj.get("model").and_then(|v| v.as_str()) {
        if !model.is_empty() {
            parts.push(format!("model: {model}"));
        }
    }
    if parts.is_empty() {
        let keys = obj.len();
        parts.push(format!("{keys} keys"));
    }
    (parts.join(" · "), servers)
}

fn summarize_toml_keys(raw: &str) -> String {
    let Ok(val) = raw.parse::<toml::Table>() else {
        return "invalid TOML".into();
    };
    let mut parts = Vec::new();
    if let Some(model) = val.get("model").and_then(|v| v.as_str()) {
        if !model.is_empty() {
            parts.push(format!("model: {model}"));
        }
    }
    if val.contains_key("notify") {
        parts.push("notify hook".into());
    }
    if let Some(mcp) = val.get("mcp_servers").and_then(|v| v.as_table()) {
        if !mcp.is_empty() {
            parts.push(format!("{} MCP", mcp.len()));
        }
    }
    if parts.is_empty() {
        parts.push(format!("{} keys", val.len()));
    }
    parts.join(" · ")
}

fn summarize_profile_toml(raw: &str) -> String {
    let Ok(val) = raw.parse::<toml::Table>() else {
        return "invalid TOML".into();
    };
    let mut parts = Vec::new();
    if let Some(name) = val.get("name").and_then(|v| v.as_str()) {
        parts.push(name.to_string());
    }
    if let Some(budgets) = val.get("budgets").and_then(|v| v.as_table()) {
        if let Some(high) = budgets.get("memory_high").and_then(|v| v.as_str()) {
            parts.push(format!("high={high}"));
        }
        if let Some(max) = budgets.get("memory_max").and_then(|v| v.as_str()) {
            parts.push(format!("max={max}"));
        }
    }
    parts.join(" · ")
}
