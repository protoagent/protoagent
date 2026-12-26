//! Tests for PTY extraction, transcript parsing, and incremental merging.

use super::merge::REPOS_TTL;
use super::pty::*;
use super::transcript::*;
use super::*;
use crate::profiles::ExtractCfg;

/// A folder's `owner/repo` is kept within `REPOS_TTL` and asked again after it.
#[test]
fn repos_cache_expires_after_its_ttl() {
    let file = std::env::temp_dir().join(format!("pa-repos-ttl-{}.jsonl", std::process::id()));
    std::fs::write(&file, b"").unwrap();
    let file = file.as_path();
    let mut t = Transcript::default();
    t.update(file);
    t.sink.repos.insert("/w".into(), Some("acme/app".into()));
    t.update(file);
    assert!(t.sink.repos.contains_key("/w"), "fresh entry kept");
    t.repos_at = std::time::Instant::now().checked_sub(REPOS_TTL * 2);
    t.update(file);
    assert!(t.sink.repos.is_empty(), "expired entry dropped");
    let _ = std::fs::remove_file(file);
}

/// An in-place rewrite (same inode) to a longer file is read from the start.
#[test]
fn an_in_place_rewrite_to_a_longer_file_is_read_again() {
    let edit = |file: &str| {
        format!(
            "{}\n",
            serde_json::json!({"type":"assistant","timestamp":"t","message":{"content":[
                    {"type":"tool_use","id":file,"name":"Edit","input":{"file_path":file}}]}})
        )
    };
    let files = |a: Vec<Artifact>| -> Vec<String> {
        a.into_iter()
            .filter(|a| a.kind == "file")
            .map(|a| a.text)
            .collect()
    };
    let path = std::env::temp_dir().join(format!("pa-inplace-{}.jsonl", std::process::id()));
    std::fs::write(&path, edit("/a")).unwrap();
    let mut t = Transcript::default();
    assert_eq!(files(t.update(&path)), ["/a"]);
    let ino = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&path).unwrap());
    // `fs::write` truncates the same file: the inode stays
    std::fs::write(&path, edit("/b") + &edit("/c")).unwrap();
    let same = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(&path).unwrap());
    assert_eq!(ino, same);
    assert_eq!(files(t.update(&path)), ["/b", "/c"]);
    let _ = std::fs::remove_file(&path);
}

/// A file named by its path in the answer is an artifact if it exists; a missing one is not.
#[test]
fn answer_hands_over_existing_files() {
    let f = std::env::temp_dir().join(format!("pa-answer-{}.csv", std::process::id()));
    std::fs::write(&f, b"a").unwrap();
    let f = f.to_str().unwrap();
    let mut t = Transcript::default();
    t.sink
        .answer(&format!("CSV: {f}. Also `/no/such/file.csv`."), "t");
    let got: Vec<_> = t
        .sink
        .out
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str()))
        .collect();
    assert_eq!(got, [("file", format!("file://{f}").as_str())]);
    let _ = std::fs::remove_file(f);
}

#[test]
fn osc7501_query_and_status_parse_across_chunks() {
    let mut ex = Extractor::disabled(std::env::temp_dir().join("pa-osc7501.json"));
    // Query split across two chunks.
    let s1 = ex.feed_signals(b"hi\x1b]750");
    assert!(s1.osc7501.is_empty());
    let s2 = ex.feed_signals(b"1;?\x1b\\");
    assert_eq!(s2.osc7501, [Osc7501::Query]);

    // Blocked with base64 message (`Allow deploy?`) + done + working.
    let s3 = ex.feed_signals(
        b"\x1b]7501;state=working\x07\
              \x1b]7501;state=blocked:kind=permission:msg=QWxsb3cgZGVwbG95Pw==\x1b\\\
              \x1b]7501;state=done\x07",
    );
    assert_eq!(
        s3.osc7501,
        [
            Osc7501::Status(OscStatus {
                state: OscState::Working,
                kind: None,
                msg: String::new(),
            }),
            Osc7501::Status(OscStatus {
                state: OscState::Blocked,
                kind: Some("permission".into()),
                msg: "Allow deploy?".into(),
            }),
            Osc7501::Status(OscStatus {
                state: OscState::Done,
                kind: None,
                msg: String::new(),
            }),
        ]
    );
}

/// A file sent with SendUserFile is an artifact; a relative path is resolved against cwd.
#[test]
fn sent_files_are_artifacts() {
    let f = std::env::temp_dir().join(format!("pa-send-{}.jsonl", std::process::id()));
    let line = r#"{"type":"assistant","cwd":"/w","timestamp":"t","message":{"content":[{"type":"tool_use","id":"1","name":"SendUserFile","input":{"files":["/s/a.png","b.html"]}}]}}"#;
    std::fs::write(&f, format!("{line}\n")).unwrap();
    let urls: Vec<_> = transcript_artifacts(&f)
        .into_iter()
        .map(|a| a.url)
        .collect();
    let _ = std::fs::remove_file(&f);
    assert!(urls.contains(&"file:///s/a.png".to_string()), "{urls:?}");
    assert!(urls.contains(&"file:///w/b.html".to_string()), "{urls:?}");
}

/// Images `Read` in the last run before the answer are artifacts; an earlier run is not.
#[test]
fn images_read_before_the_answer_are_artifacts() {
    let f = std::env::temp_dir().join(format!("pa-shown-{}.jsonl", std::process::id()));
    let call = |name: &str, input: &str| {
        format!(
            r#"{{"type":"assistant","cwd":"/w","timestamp":"t","message":{{"content":[{{"type":"tool_use","id":"x","name":"{name}","input":{input}}}]}}}}"#
        )
    };
    let read = |p: &str| call("Read", &format!(r#"{{"file_path":"{p}"}}"#));
    let lines = [
            r#"{"type":"user","timestamp":"t","message":{"content":"show it"}}"#.to_string(),
            read("/s/old.png"),
            call("Bash", r#"{"command":"true"}"#),
            read("/s/a.png"),
            read("/s/b.jpg"),
            read("/s/notes.md"),
            read("/s/c.png"),
            call("Bash", r#"{"command":"xdg-open /s/c.png"}"#),
            r#"{"type":"assistant","timestamp":"t","message":{"content":[{"type":"text","text":"done"}]}}"#.to_string(),
        ];
    std::fs::write(&f, lines.join("\n") + "\n").unwrap();
    let urls: Vec<_> = transcript_artifacts(&f)
        .into_iter()
        .map(|a| a.url)
        .collect();
    let _ = std::fs::remove_file(&f);
    assert_eq!(
        urls,
        ["file:///s/c.png"],
        "only the last run before the answer"
    );
}

#[test]
fn agy_transcript_extracts_edited_files_and_links() {
    let f = std::env::temp_dir().join(format!("pa-agy-tr-{}.jsonl", std::process::id()));
    let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nopen pr\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:01Z","tool_calls":[{"name":"write_file","args":{"Path":"\"/w/new.rs\"","Content":"\"fn main() {}\""}},{"name":"edit_file","args":{"Path":"\"/w/lib.rs\"","Target":"\"a\"","Replacement":"\"b\""}}]}"#,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-29T05:00:02Z","content":"Command exited with code 0.\nhttps://github.com/acme/app/pull/42\n"}"#,
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:03Z","content":"See https://docs.rs/tokio"}"#,
        ]
        .join("\n");
    std::fs::write(&f, format!("{data}\n")).unwrap();
    let mut tr = Transcript::for_format(TranscriptFormat::Agy);
    let arts = tr.update(&f);
    let pairs: Vec<_> = arts
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
        .collect();
    assert!(
        pairs.contains(&("file", "file:///w/new.rs", true)),
        "{pairs:?}"
    );
    assert!(
        pairs.contains(&("file", "file:///w/lib.rs", false)),
        "{pairs:?}"
    );
    assert!(
        pairs.contains(&("link", "https://docs.rs/tokio", false)),
        "{pairs:?}"
    );
    let _ = std::fs::remove_file(&f);
}

#[test]
fn agy_transcript_extracts_run_command_prs_and_brain_md_artifacts() {
    let root = std::env::temp_dir().join(format!("pa-agy-brain-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let logs = root.join(".system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    let plan_md = root.join("plan.md");
    std::fs::write(&plan_md, "# Plan\n").unwrap();
    let transcript = logs.join("transcript.jsonl");
    let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nship it\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:01Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"gh pr create --title test\""}},{"name":"run_command","args":{"CommandLine":"\"gh issue view 9 --repo acme/app\""}}]}"#,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-29T05:00:02Z","content":"Command exited with code 0.\n\nCommand output:\nhttps://github.com/acme/app/pull/42\n"}"#,
            r#"{"step_index":3,"type":"GENERIC","created_at":"2026-11-29T05:00:03Z","content":"Command exited with code 0.\n\nCommand output:\n#9 title\n"}"#,
        ]
        .join("\n");
    std::fs::write(&transcript, format!("{data}\n")).unwrap();
    let mut tr = Transcript::for_format(TranscriptFormat::Agy);
    let arts = tr.update(&transcript);
    let pairs: Vec<_> = arts
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
        .collect();
    assert!(
        pairs.contains(&("pr", "https://github.com/acme/app/pull/42", true)),
        "{pairs:?}"
    );
    assert!(
        pairs.contains(&("issue", "https://github.com/acme/app/issues/9", false)),
        "{pairs:?}"
    );
    let plan_url = format!("file://{}", plan_md.display());
    assert!(
        pairs.contains(&("file", plan_url.as_str(), true)),
        "{pairs:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// `file://` markdown links (with optional `#L...` fragments or percent-encoding) in an
/// answer resolve to existing file artifacts.
#[test]
fn answer_extracts_file_url_markdown_links() {
    let dir = std::env::temp_dir().join(format!("pa-file-url-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("sheet feed.png");
    let md = dir.join("notes.md");
    std::fs::write(&png, b"png").unwrap();
    std::fs::write(&md, b"hi").unwrap();
    let png_enc = png.to_str().unwrap().replace(' ', "%20");
    let md_str = md.to_str().unwrap();

    let mut t = Transcript::default();
    t.sink.answer(
            &format!(
                "Compare [sheet](file://{png_enc}) and [notes](file://{md_str}#L10-L20) and [missing](file:///no/such/file.png)."
            ),
            "t",
        );
    let urls: Vec<_> = t.sink.out.iter().map(|a| a.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            format!("file://{}", png.display()),
            format!("file://{md_str}"),
        ]
    );
    assert_eq!(
        file_url_path("file://localhost/tmp/a%20b.png#L1"),
        Some("/tmp/a b.png".into())
    );
    assert_eq!(file_url_path("file://other-host/tmp/a.png"), None);
    assert_eq!(file_url_path("https://example.com/a.png"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `agy` transcripts capture both images read right before an answer and `file://` links
/// handed over in the answer text.
#[test]
fn agy_transcript_extracts_shown_images_and_file_links() {
    let dir = std::env::temp_dir().join(format!("pa-agy-img-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let linked = dir.join("sheet-composer.png");
    std::fs::write(&linked, b"png").unwrap();
    let linked_str = linked.to_str().unwrap();
    let transcript = dir.join("transcript.jsonl");
    let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nrender sheets\n</USER_REQUEST>"}"#.to_string(),
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:01Z","tool_calls":[{"name":"read_file","args":{"Path":"\"/s/old.png\""}},{"name":"run_command","args":{"CommandLine":"\"true\""}}]}"#.to_string(),
            r#"{"step_index":2,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:02Z","tool_calls":[{"name":"read_file","args":{"Path":"\"/s/a.png\""}},{"name":"read_file","args":{"Path":"\"/s/sheet-feed.png\""}}]}"#.to_string(),
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:03Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"xdg-open /s/sheet-feed.png\""}}]}"#.to_string(),
            format!(
                r#"{{"step_index":4,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:04Z","content":"Compare [sheet](file://{linked_str})."}}"#
            ),
            r#"{"step_index":5,"type":"USER_INPUT","created_at":"2026-11-29T05:01:00Z","content":"<USER_REQUEST>\nnext\n</USER_REQUEST>"}"#.to_string(),
            r#"{"step_index":6,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:01:01Z","content":"done"}"#.to_string(),
        ]
        .join("\n");
    std::fs::write(&transcript, format!("{data}\n")).unwrap();
    let mut tr = Transcript::for_format(TranscriptFormat::Agy);
    let urls: Vec<_> = tr.update(&transcript).into_iter().map(|a| a.url).collect();
    assert!(
        urls.contains(&format!("file://{linked_str}")),
        "file:// link in answer: {urls:?}"
    );
    assert!(
        urls.contains(&"file:///s/a.png".to_string()),
        "image read before answer: {urls:?}"
    );
    assert!(
        urls.contains(&"file:///s/sheet-feed.png".to_string()),
        "second image in same run: {urls:?}"
    );
    assert!(
        !urls.contains(&"file:///s/old.png".to_string()),
        "earlier run replaced: {urls:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn codex_transcript_extracts_patches_shell_prs_and_links() {
    let dir = std::env::temp_dir().join(format!("pa-codex-tr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let transcript = dir.join("rollout-test.jsonl");
    let lines = [
        serde_json::json!({"timestamp": "2026-12-18T10:00:00Z", "type": "session_meta", "payload": {"id": "c1", "cwd": "/repo"}}),
        serde_json::json!({"timestamp": "2026-12-18T10:00:01Z", "type": "response_item", "payload": {
            "type": "custom_tool_call",
            "name": "apply_patch",
            "call_id": "call-1",
            "input": "*** Begin Patch\n*** Update File: src/lib.rs\n*** Add File: src/new.rs\n*** End Patch"
        }}),
        serde_json::json!({"timestamp": "2026-12-18T10:00:02Z", "type": "response_item", "payload": {
            "type": "function_call",
            "name": "shell",
            "call_id": "call-2",
            "arguments": r#"{"command":["gh","pr","create"]}"#
        }}),
        serde_json::json!({"timestamp": "2026-12-18T10:00:03Z", "type": "response_item", "payload": {
            "type": "function_call_output",
            "call_id": "call-2",
            "output": "https://github.com/org/repo/pull/42\n"
        }}),
        serde_json::json!({"timestamp": "2026-12-18T10:00:04Z", "type": "response_item", "payload": {
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "Opened https://github.com/org/repo/pull/42 and see [docs](https://docs.rs/serde)"}]
        }}),
    ];
    let data: String = lines.iter().map(|v| format!("{v}\n")).collect();
    std::fs::write(&transcript, data).unwrap();
    let mut tr = Transcript::for_format(TranscriptFormat::Codex);
    let arts = tr.update(&transcript);
    let urls: Vec<_> = arts.iter().map(|a| a.url.as_str()).collect();
    assert!(urls.contains(&"file:///repo/src/lib.rs"), "{urls:?}");
    assert!(urls.contains(&"file:///repo/src/new.rs"), "{urls:?}");
    assert!(
        urls.contains(&"https://github.com/org/repo/pull/42"),
        "{urls:?}"
    );
    assert!(urls.contains(&"https://docs.rs/serde"), "{urls:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agy_transcript_extracts_background_run_command_pr() {
    let f = std::env::temp_dir().join(format!("pa-agy-bg-pr-{}.jsonl", std::process::id()));
    let chunk1 = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-11-29T05:00:00Z","content":"<USER_REQUEST>\nopen pr\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-11-29T05:00:01Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"git push -u origin feat && gh pr create --title test\""}}]}"#,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-11-29T05:00:02Z","content":"Tool is running as a background task with task id: conv/task-358"}"#,
        ]
        .join("\n")
            + "\n";
    std::fs::write(&f, &chunk1).unwrap();

    let mut tr = Transcript::for_format(TranscriptFormat::Agy);
    let before = tr.update(&f);
    assert!(before.is_empty(), "no PR before completion: {before:?}");

    let sys_content = concat!(
            "<SYSTEM_MESSAGE>\n",
            "[Message] timestamp=2026-11-29T05:00:12Z sender=conv/task-358 priority=MESSAGE_PRIORITY_HIGH content=Task id \"conv/task-358\" finished with result:\n",
            "Duration: 10s\n",
            "Command exited with code 0.\n\n",
            "Command output:\n",
            "remote: Create a pull request for 'feat' on GitHub by visiting:\n",
            "remote:      https://github.com/acme/app/pull/new/feat\n",
            "To github.com:acme/app.git\n",
            " * [new branch]      feat -> feat\n",
            "\r\u{28fe}\rhttps://github.com/acme/app/pull/731\r\n",
            "\nLog: file:///tmp/task-358.log\n",
            "</SYSTEM_MESSAGE>",
        );
    let sys_line = serde_json::json!({
        "step_index": 3,
        "type": "SYSTEM_MESSAGE",
        "created_at": "2026-11-29T05:00:12Z",
        "content": sys_content,
    })
    .to_string();
    std::fs::write(&f, format!("{chunk1}{sys_line}\n")).unwrap();

    let arts = tr.update(&f);
    let _ = std::fs::remove_file(&f);
    let pairs: Vec<_> = arts
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
        .collect();
    assert_eq!(
        pairs,
        vec![("pr", "https://github.com/acme/app/pull/731", true)]
    );
}

#[test]
fn agy_transcript_extracts_pr_from_truncated_multiline_run_command() {
    let f = std::env::temp_dir().join(format!("pa-agy-trunc-pr-{}.jsonl", std::process::id()));
    let cmd = concat!(
            "\"cd /home/mike/projects/protoagent-design-rail-active\\n",
            "set -e\\n",
            "git -c user.name=\\\"Mike\\\" -c user.email=\\\"m@example.com\\\" commit -m \\\"feat(ui): highlight rail\\\"\\n",
            "git push -u origin design/rail-active\\n",
            "gh pr create \\\\\\n",
            "  --title \\\"feat(ui): highlight focused and shown panes\\\" \\\\\\n",
            "  --body \\\"$(cat <<'EOF'\\n",
            "## Why\\n",
            "- Re-recorded the 23 affected snapshot baselines and visually inspected every change\n",
            "<truncated 1261 bytes>"
        );
    let call_line = serde_json::json!({
        "step_index": 1,
        "type": "PLANNER_RESPONSE",
        "created_at": "2026-12-20T16:29:19Z",
        "tool_calls": [{
            "name": "run_command",
            "args": { "CommandLine": cmd }
        }]
    })
    .to_string();
    let sys_content = concat!(
            "<SYSTEM_MESSAGE>\n",
            "[Message] timestamp=2026-12-20T16:29:32Z sender=conv/task-175 priority=MESSAGE_PRIORITY_HIGH content=Task id \"conv/task-175\" finished with result:\n",
            "Duration: 13s\n",
            "Command exited with code 0.\n\n",
            "Command output:\n",
            "remote: Create a pull request for 'design/rail-active' on GitHub by visiting:\n",
            "remote:      https://github.com/acme/app/pull/new/design/rail-active\n",
            "To github.com:acme/app.git\n",
            " * [new branch]      design/rail-active -> design/rail-active\n",
            "\r\u{28fe}\rhttps://github.com/acme/app/pull/826\r\n",
            "\nLog: file:///tmp/task-175.log\n",
            "</SYSTEM_MESSAGE>",
        );
    let sys_line = serde_json::json!({
        "step_index": 3,
        "type": "SYSTEM_MESSAGE",
        "created_at": "2026-12-20T16:29:32Z",
        "content": sys_content,
    })
    .to_string();
    let data = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-20T16:29:00Z","content":"<USER_REQUEST>\nopen pr\n</USER_REQUEST>"}"#,
            &call_line,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-12-20T16:29:20Z","content":"Tool is running as a background task with task id: conv/task-175"}"#,
            &sys_line,
        ]
        .join("\n")
            + "\n";
    std::fs::write(&f, data).unwrap();

    let mut tr = Transcript::for_format(TranscriptFormat::Agy);
    let arts = tr.update(&f);
    let _ = std::fs::remove_file(&f);
    let pairs: Vec<_> = arts
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
        .collect();
    assert_eq!(
        pairs,
        vec![("pr", "https://github.com/acme/app/pull/826", true)]
    );
}

#[test]
fn gh_act_accepts_repo_flags_before_subcommand_and_verb() {
    assert_eq!(
        gh_act(&["gh", "-R", "acme/app", "pr", "view", "826"]),
        Some(GhAct {
            create: false,
            merge: false,
            kind: "pr",
            repo: Some("acme/app".into()),
            number: Some(826),
            url: None,
        })
    );
    assert_eq!(
        gh_act(&["gh", "--repo=acme/app", "pr", "view", "826"]),
        Some(GhAct {
            create: false,
            merge: false,
            kind: "pr",
            repo: Some("acme/app".into()),
            number: Some(826),
            url: None,
        })
    );
    assert_eq!(
        gh_act(&["gh", "-Racme/app", "issue", "view", "9"]),
        Some(GhAct {
            create: false,
            merge: false,
            kind: "issue",
            repo: Some("acme/app".into()),
            number: Some(9),
            url: None,
        })
    );
    assert_eq!(
        gh_act(&["gh", "pr", "-R", "acme/app", "view", "826"]),
        Some(GhAct {
            create: false,
            merge: false,
            kind: "pr",
            repo: Some("acme/app".into()),
            number: Some(826),
            url: None,
        })
    );
    assert_eq!(
        gh_act(&["gh", "-R", "acme/app", "pr", "create", "--title", "x"]),
        Some(GhAct {
            create: true,
            merge: false,
            kind: "pr",
            repo: Some("acme/app".into()),
            number: None,
            url: None,
        })
    );

    let mut sink = ArtifactSink::default();
    sink.record_shell_result(
        "gh -R acme/app pr create --title x",
        "",
        "\x1b[32mhttps://github.com/acme/app/pull/826\x1b[0m\n",
        false,
        "t",
    );
    assert_eq!(
        sink.out
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
            .collect::<Vec<_>>(),
        vec![("pr", "https://github.com/acme/app/pull/826", true)]
    );
}

#[test]
fn claude_transcript_extracts_background_bash_pr_via_task_notification() {
    let dir = std::env::temp_dir().join(format!("pa-claude-bg-pr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out_file = dir.join("bg1.output");
    std::fs::write(&out_file, "https://github.com/acme/app/pull/101\n").unwrap();
    let transcript = dir.join("session.jsonl");

    let lines = [
        serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-12-18T10:00:01Z",
            "cwd": "/repo",
            "message": {"content": [{
                "type": "tool_use",
                "id": "toolu_1",
                "name": "Bash",
                "input": {"command": "gh pr create --title x", "run_in_background": true}
            }]}
        }),
        serde_json::json!({
            "type": "user",
            "timestamp": "2026-12-18T10:00:02Z",
            "message": {"content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_1",
                "content": "Command running in background with ID: bg1. Output is being written to: /tmp/bg1.output",
                "is_error": false
            }]}
        }),
        serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-12-18T10:00:03Z",
            "cwd": "/repo",
            "message": {"content": [{
                "type": "tool_use",
                "id": "toolu_2",
                "name": "TaskOutput",
                "input": {"task_id": "bg1"}
            }]}
        }),
        serde_json::json!({
            "type": "user",
            "timestamp": "2026-12-18T10:00:04Z",
            "message": {"content": [{
                "type": "tool_result",
                "tool_use_id": "toolu_2",
                "content": "https://github.com/acme/app/pull/100\n",
                "is_error": false
            }]}
        }),
        serde_json::json!({
            "type": "user",
            "timestamp": "2026-12-18T10:00:05Z",
            "message": {"content": format!(
                "<task-notification>\n<task-id>bg1</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n<output-file>{}</output-file>\n<status>completed</status>\n</task-notification>",
                out_file.display()
            )}
        }),
    ];
    let data: String = lines.iter().map(|v| format!("{v}\n")).collect();
    std::fs::write(&transcript, data).unwrap();

    let mut tr = Transcript::for_format(TranscriptFormat::Claude);
    let arts = tr.update(&transcript);
    let _ = std::fs::remove_dir_all(&dir);
    let pairs: Vec<_> = arts
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
        .collect();
    assert!(
        pairs.contains(&("pr", "https://github.com/acme/app/pull/100", true)),
        "{pairs:?}"
    );
    assert!(
        pairs.contains(&("pr", "https://github.com/acme/app/pull/101", true)),
        "{pairs:?}"
    );
}

#[test]
fn codex_transcript_extracts_background_exec_command_pr_via_write_stdin() {
    let dir = std::env::temp_dir().join(format!("pa-codex-bg-pr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let transcript = dir.join("rollout-bg.jsonl");
    let lines = [
        serde_json::json!({
            "timestamp": "2026-12-18T10:00:00Z",
            "type": "session_meta",
            "payload": {"id": "c1", "cwd": "/repo"}
        }),
        serde_json::json!({
            "timestamp": "2026-12-18T10:00:01Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "exec_command",
                "call_id": "call-1",
                "arguments": r#"{"command":"gh pr create --title x"}"#
            }
        }),
        serde_json::json!({
            "timestamp": "2026-12-18T10:00:02Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call-1",
                "output": "Process running with session ID 42\n"
            }
        }),
        serde_json::json!({
            "timestamp": "2026-12-18T10:00:03Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "write_stdin",
                "call_id": "call-2",
                "arguments": r#"{"session_id":42,"chars":""}"#
            }
        }),
        serde_json::json!({
            "timestamp": "2026-12-18T10:00:04Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call-2",
                "output": "Process exited with code 0\nOutput:\nhttps://github.com/org/repo/pull/88\n"
            }
        }),
    ];
    let data: String = lines.iter().map(|v| format!("{v}\n")).collect();
    std::fs::write(&transcript, data).unwrap();

    let mut tr = Transcript::for_format(TranscriptFormat::Codex);
    let arts = tr.update(&transcript);
    let _ = std::fs::remove_dir_all(&dir);
    let pairs: Vec<_> = arts
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
        .collect();
    assert_eq!(
        pairs,
        vec![("pr", "https://github.com/org/repo/pull/88", true)]
    );
}

#[test]
fn transcript_for_adapter_supports_custom_client_without_core_changes() {
    #[derive(Clone, Default)]
    struct CustomParser;
    impl TranscriptParser for CustomParser {
        fn feed(&mut self, data: &str, sink: &mut ArtifactSink) {
            for line in data.lines() {
                if let Some(file) = line.strip_prefix("FILE ") {
                    sink.record_file(file, "t", true);
                } else if let Some(out) = line.strip_prefix("OUT ") {
                    sink.record_command_output(&out.replace("\\n", "\n"), "t");
                } else if let Some(ans) = line.strip_prefix("ANS ") {
                    sink.record_assistant_text(ans, "t");
                    sink.end_turn();
                }
            }
        }
        fn box_clone(&self) -> Box<dyn TranscriptParser> {
            Box::new(self.clone())
        }
    }
    struct CustomAdapter;
    impl crate::backend::TranscriptAdapter for CustomAdapter {
        fn read_activity(&self, _data: &str) -> crate::activity::Activity {
            crate::activity::Activity::default()
        }
        fn subagents(&self, _path: &std::path::Path) -> Vec<crate::activity::Subagent> {
            Vec::new()
        }
        fn new_artifact_parser(&self) -> Box<dyn TranscriptParser> {
            Box::new(CustomParser)
        }
        fn new_activity_scanner(&self) -> Box<dyn crate::activity::ActivityScanner> {
            crate::backend::backend(crate::agent::AgentKind::Claude)
                .transcript()
                .unwrap()
                .new_activity_scanner()
        }
        fn format(&self) -> TranscriptFormat {
            TranscriptFormat::Claude
        }
        fn storage(&self) -> &'static dyn crate::storage::ClientStorage {
            crate::backend::backend(crate::agent::AgentKind::Claude)
                .transcript()
                .unwrap()
                .storage()
        }
    }
    static ADAPTER: CustomAdapter = CustomAdapter;

    let path = std::env::temp_dir().join(format!("pa-custom-adp-{}.log", std::process::id()));
    let chunk1 = "FILE /w/a.rs\nOUT Creating pull request for feat into main in acme/app\\n\r\u{28fe}\rhttps://github.com/acme/app/pull/42\n";
    std::fs::write(&path, chunk1).unwrap();
    let mut tr = Transcript::for_adapter(&ADAPTER);
    let arts1 = tr.update(&path);
    assert!(arts1
        .iter()
        .any(|a| a.kind == "file" && a.url == "file:///w/a.rs" && a.created));
    assert!(arts1
        .iter()
        .any(|a| a.kind == "pr" && a.url == "https://github.com/acme/app/pull/42" && a.created));

    let chunk2 = format!("{chunk1}ANS See https://docs.rs/serde\n");
    std::fs::write(&path, chunk2).unwrap();
    let arts2 = tr.update(&path);
    let _ = std::fs::remove_file(&path);
    assert!(arts2
        .iter()
        .any(|a| a.kind == "link" && a.url == "https://docs.rs/serde"));
}

#[test]
fn output_pr_proofs_handle_banners_spinners_ansi_and_reject_mismatches_or_diffs() {
    let out = concat!(
        "\x1b[2mCreating pull request for feat into main in acme/app\x1b[0m\n",
        "\r\u{28fe}\r\x1b[32mhttps://github.com/acme/app/pull/826\x1b[0m\r\n",
        "Creating pull request for x into main in acme/app\n",
        "https://github.com/other/repo/pull/999\n",
        "+Creating pull request for y into main in acme/app\n",
        "https://github.com/acme/app/pull/111\n",
        "> Creating pull request for z into main in acme/app\n",
        "https://github.com/acme/app/pull/222\n",
        "a pull request for branch \"fix\" into branch \"main\" already exists:\n",
        "https://github.com/acme/app/pull/333\n",
        "remote: https://github.com/acme/app/pull/444\n",
    );
    let proofs = extract_output_pr_proofs(out);
    assert_eq!(
        proofs,
        vec![
            OutputPrProof {
                kind: "pr",
                url: "https://github.com/acme/app/pull/826".into(),
                created_by_gh: true,
            },
            OutputPrProof {
                kind: "pr",
                url: "https://github.com/acme/app/pull/333".into(),
                created_by_gh: true,
            },
            OutputPrProof {
                kind: "pr",
                url: "https://github.com/acme/app/pull/444".into(),
                created_by_gh: false,
            },
        ]
    );

    let mut sink = ArtifactSink::default();
    sink.record_command_output(out, "t");
    let urls: Vec<_> = sink
        .out
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
        .collect();
    assert_eq!(
        urls,
        vec![
            ("pr", "https://github.com/acme/app/pull/826", true),
            ("pr", "https://github.com/acme/app/pull/333", true),
            ("pr", "https://github.com/acme/app/pull/444", true),
        ]
    );
}

#[test]
fn read_only_shell_commands_do_not_trigger_output_pr_proofs() {
    let banner_output = concat!(
        "Creating pull request for x into main in acme/app\n",
        "https://github.com/acme/app/pull/826\n",
        "remote: https://github.com/acme/app/pull/827\n",
    );
    for cmd in [
        "cat /tmp/task.log",
        "git -C /repo show HEAD",
        "grep -n foo a.log | tail -5",
    ] {
        let mut sink = ArtifactSink::default();
        sink.record_shell_result(cmd, "", banner_output, false, "t");
        assert!(
            sink.out.is_empty(),
            "expected no PR artifacts for read-only command `{cmd}`, got {:?}",
            sink.out
        );
    }
    let mut sink = ArtifactSink::default();
    sink.record_shell_result("./ship.sh", "", banner_output, false, "t");
    assert_eq!(
        sink.out
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
            .collect::<Vec<_>>(),
        vec![
            ("pr", "https://github.com/acme/app/pull/826", true),
            ("pr", "https://github.com/acme/app/pull/827", true),
        ]
    );
}

#[test]
fn pr_step_from_shell_handles_merge_flags_wrapped_scripts_and_ignores_push_remote() {
    assert_eq!(
        pr_step_from_shell("gh -R acme/app pr merge 826", ""),
        Some((
            826,
            "https://github.com/acme/app/pull/826".into(),
            "merged".into(),
        ))
    );
    assert_eq!(
        pr_step_from_shell(
            "gh pr merge --squash --delete-branch",
            "✓ Merged pull request #42\nhttps://github.com/acme/app/pull/42\n",
        ),
        Some((
            42,
            "https://github.com/acme/app/pull/42".into(),
            "merged".into(),
        ))
    );
    let mut sink = ArtifactSink::default();
    sink.record_shell_result(
        "gh pr merge --squash",
        "",
        "https://github.com/acme/app/pull/42\n",
        false,
        "t",
    );
    assert_eq!(
        sink.out
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created))
            .collect::<Vec<_>>(),
        vec![("pr", "https://github.com/acme/app/pull/42", false)]
    );
    assert_eq!(
            pr_step_from_shell(
                "./ship.sh",
                "Creating pull request for feat into main in acme/app\n\r\u{28fe}\rhttps://github.com/acme/app/pull/826\r\n",
            ),
            Some((
                826,
                "https://github.com/acme/app/pull/826".into(),
                "created".into(),
            ))
        );
    assert_eq!(
        pr_step_from_shell(
            "git push -u origin feat",
            "remote: https://github.com/acme/app/pull/826\n",
        ),
        None
    );
}

#[test]
fn transcript_update_matches_full_with_incremental_subagents_and_cuts() {
    let dir = std::env::temp_dir().join(format!("pa-tr-inc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let sub_dir = dir.join("sid/subagents");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let main = dir.join("sid.jsonl");
    let sub = sub_dir.join("agent-1.jsonl");

    let main_data = concat!(
        r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00Z","cwd":"/w","message":{"content":[{"type":"tool_use","id":"m1","name":"Bash","input":{"command":"gh pr view 10 --repo acme/app"}}]}}"#,
        "\n",
        r#"{"type":"user","timestamp":"2026-01-01T00:00:01Z","message":{"content":[{"type":"tool_result","tool_use_id":"m1","content":"ok"}]}}"#,
        "\n",
        r#"{"type":"assistant","timestamp":"2026-01-01T00:00:02Z","cwd":"/w","message":{"content":[{"type":"text","text":"See https://example.com/report"}]}}"#,
        "\n",
    );
    let sub_data = concat!(
        r#"{"type":"assistant","timestamp":"2026-01-01T00:00:03Z","cwd":"/w","message":{"content":[{"type":"tool_use","id":"s1","name":"Bash","input":{"command":"gh pr view 11 --repo acme/app"}}]}}"#,
        "\n",
        r#"{"type":"user","timestamp":"2026-01-01T00:00:04Z","message":{"content":[{"type":"tool_result","tool_use_id":"s1","content":"ok"}]}}"#,
        "\n",
    );

    let mut tr = Transcript::for_format(TranscriptFormat::Claude);
    let mb = main_data.as_bytes();
    let sb = sub_data.as_bytes();
    for &(mc, sc) in &[
        (40, 0),
        (mb.len() / 2, sb.len() / 2),
        (mb.len(), sb.len() / 2),
        (mb.len(), sb.len()),
    ] {
        std::fs::write(&main, &mb[..mc]).unwrap();
        if sc > 0 {
            std::fs::write(&sub, &sb[..sc]).unwrap();
        }
        let got = tr.update(&main);
        let mut full = Transcript::for_format(TranscriptFormat::Claude);
        let expected = full.update(&main);
        let norm = |v: Vec<Artifact>| {
            let mut pairs: Vec<_> = v
                .into_iter()
                .map(|a| (a.kind, a.url, a.count, a.created, a.proven))
                .collect();
            pairs.sort();
            pairs
        };
        assert_eq!(norm(got), norm(expected), "mismatch at ({mc}, {sc})");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn extractor_default_fast_path_and_lazy_cap_prune_match() {
    let dir = std::env::temp_dir().join(format!("pa-ext-fast-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("out.json");
    let cfg = ExtractCfg::default();
    let mut ex = Extractor::load(p.clone(), &cfg).unwrap();

    // Clean lines with no TODO/FIXME take the fast path.
    assert!(!ex.feed(b"just normal build output\ncompiling crate\n"));
    assert!(ex.artifacts().is_empty());

    // ANSI-wrapped TODO and chunk-split FIXME are both detected.
    assert!(ex.feed(b"\x1b[33msrc/lib.rs:12: TODO fix race\x1b[0m\n"));
    assert!(!ex.feed(b"src/main.rs:9: FI"));
    assert!(ex.feed(b"XME handle error\n"));
    // OSC 8 hyperlink still captured.
    assert!(ex.feed(b"\x1b]8;;https://github.com/acme/app/pull/7\x07PR\x1b]8;;\x07\n"));
    assert_eq!(ex.artifacts().len(), 3);

    // Push past MAX_ARTIFACTS (500): lazy cap triggers at PRUNE_AT_ARTIFACTS and flush trims to MAX_ARTIFACTS.
    for i in 0..550 {
        let line = format!("src/f{i}.rs:1: TODO item {i}\n");
        let _ = ex.feed(line.as_bytes());
    }
    ex.flush().unwrap();
    assert_eq!(ex.artifacts().len(), MAX_ARTIFACTS);
    assert_eq!(Extractor::load_artifacts(p).len(), MAX_ARTIFACTS);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn answer_extracts_tilde_home_file_paths() {
    let dir = std::env::temp_dir().join(format!("pa-answer-tilde-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("sheet-1.png");
    std::fs::write(&png, b"png").unwrap();
    let dir_str = dir.to_str().unwrap();

    assert_eq!(
        expand_answer_path("~/sheet-1.png", Some(&format!("{dir_str}/"))),
        Some(format!("{dir_str}/sheet-1.png"))
    );
    assert_eq!(expand_answer_path("~/sheet-1.png", None), None);
    assert_eq!(expand_answer_path("~/sheet-1.png", Some("")), None);
    assert_eq!(expand_answer_path("relative/a.png", Some(dir_str)), None);

    let mut t = Transcript::default();
    t.sink.answer_with_home(
        "Sheets:\n- ~/sheet-1.png\n- ~/missing.png\n",
        "t",
        Some(dir_str),
    );
    let urls: Vec<_> = t.sink.out.iter().map(|a| a.url.as_str()).collect();
    assert_eq!(urls, [format!("file://{}", png.display())]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agy_transcript_extracts_brain_image_artifacts() {
    let root = std::env::temp_dir().join(format!("pa-agy-brain-img-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let logs = root.join(".system_generated/logs");
    let scratch = root.join("scratch");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let plan_md = root.join("plan.md");
    let sheet_png = root.join("sheet.png");
    let hidden_png = root.join(".hidden.png");
    let scratch_png = scratch.join("tmp.png");
    std::fs::write(&plan_md, "# Plan\n").unwrap();
    std::fs::write(&sheet_png, b"png").unwrap();
    std::fs::write(&hidden_png, b"png").unwrap();
    std::fs::write(&scratch_png, b"png").unwrap();
    let transcript = logs.join("transcript.jsonl");
    std::fs::write(&transcript, "").unwrap();

    let mut tr = Transcript::for_format(TranscriptFormat::Agy);
    let urls: Vec<_> = tr.update(&transcript).into_iter().map(|a| a.url).collect();
    let _ = std::fs::remove_dir_all(&root);

    assert!(
        urls.contains(&format!("file://{}", plan_md.display())),
        "{urls:?}"
    );
    assert!(
        urls.contains(&format!("file://{}", sheet_png.display())),
        "{urls:?}"
    );
    assert!(
        !urls.contains(&format!("file://{}", hidden_png.display())),
        "{urls:?}"
    );
    assert!(
        !urls.contains(&format!("file://{}", scratch_png.display())),
        "{urls:?}"
    );
}

#[test]
fn gh_list_act_matches_cli_and_read_only_api_endpoints() {
    assert_eq!(
        gh_list_act(&["gh", "search", "prs", "--owner", "Cancore-io"]),
        Some(GhListAct {
            scope: GhListScope::PR,
            repo: None,
        })
    );
    assert_eq!(
        gh_list_act(&["gh", "search", "issues", "--state", "open"]),
        Some(GhListAct {
            scope: GhListScope::ISSUE,
            repo: None,
        })
    );
    assert_eq!(
        gh_list_act(&["gh", "pr", "list", "--repo", "acme/app"]),
        Some(GhListAct {
            scope: GhListScope::PR,
            repo: Some("acme/app".into()),
        })
    );
    assert_eq!(
        gh_list_act(&["gh", "-R", "acme/app", "pr", "ls"]),
        Some(GhListAct {
            scope: GhListScope::PR,
            repo: Some("acme/app".into()),
        })
    );
    assert_eq!(
        gh_list_act(&["gh", "pr", "-R", "acme/app", "status"]),
        Some(GhListAct {
            scope: GhListScope::PR,
            repo: Some("acme/app".into()),
        })
    );
    assert_eq!(
        gh_list_act(&["gh", "issue", "list", "-Racme/app"]),
        Some(GhListAct {
            scope: GhListScope::ISSUE,
            repo: Some("acme/app".into()),
        })
    );
    assert_eq!(
        gh_list_act(&["FOO=1", "gh", "search", "prs", "--author", "@me"]),
        Some(GhListAct {
            scope: GhListScope::PR,
            repo: None,
        })
    );
    assert_eq!(
        gh_list_act(&["gh", "api", "search/issues?q=author:@me"]),
        Some(GhListAct {
            scope: GhListScope::BOTH,
            repo: None,
        })
    );
    assert_eq!(
        gh_list_act(&[
            "gh",
            "api",
            "-X",
            "GET",
            "repos/acme/app/pulls",
            "-f",
            "state=open"
        ]),
        Some(GhListAct {
            scope: GhListScope::PR,
            repo: Some("acme/app".into()),
        })
    );
    assert_eq!(
        gh_list_act(&["gh", "api", "repos/acme/app/issues?state=open"]),
        Some(GhListAct {
            scope: GhListScope::ISSUE,
            repo: Some("acme/app".into()),
        })
    );

    // Negative cases: non-list commands, help flags, write methods, implicit POST fields.
    assert_eq!(gh_list_act(&["gh", "search", "repos"]), None);
    assert_eq!(gh_list_act(&["gh", "pr", "view", "1"]), None);
    assert_eq!(gh_list_act(&["gh", "pr", "create", "--title", "x"]), None);
    assert_eq!(gh_list_act(&["gh", "search", "prs", "--help"]), None);
    assert_eq!(gh_list_act(&["gh", "pr", "list", "-h"]), None);
    assert_eq!(gh_list_act(&["echo", "gh", "search", "prs"]), None);
    assert_eq!(
        gh_list_act(&["gh", "api", "-X", "POST", "repos/acme/app/issues"]),
        None
    );
    assert_eq!(
        gh_list_act(&["gh", "api", "--method=DELETE", "repos/acme/app/pulls"]),
        None
    );
    assert_eq!(
        gh_list_act(&["gh", "api", "repos/acme/app/issues", "-f", "title=x"]),
        None
    );
    assert_eq!(
        gh_list_act(&["gh", "api", "repos/acme/app/pulls/123"]),
        None
    );
}

#[test]
fn mcp_github_call_classifies_claude_codex_agy_and_rejects_other_trackers() {
    assert_eq!(
        McpGithubCall::parse(
            "mcp__github__create_pull_request",
            &serde_json::json!({"owner":"acme","repo":"app"})
        ),
        Some(McpGithubCall {
            kind: McpGithubKind::Create(GhKind::Pr),
        })
    );
    assert_eq!(
        McpGithubCall::parse(
            "mcp__github__create_issue",
            &serde_json::json!({"owner":"acme","repo":"app"})
        ),
        Some(McpGithubCall {
            kind: McpGithubKind::Create(GhKind::Issue),
        })
    );
    assert_eq!(
        McpGithubCall::parse(
            "mcp__github__get_pull_request",
            &serde_json::json!({"owner":"acme","repo":"app","pull_number":8})
        ),
        Some(McpGithubCall {
            kind: McpGithubKind::Item {
                kind: GhKind::Pr,
                owner: "acme".into(),
                repo: "app".into(),
                number: 8,
            },
        })
    );
    assert_eq!(
        McpGithubCall::parse(
            "mcp__github__get_issue",
            &serde_json::json!({"owner":"acme","repo":"app","issue_number":9})
        ),
        Some(McpGithubCall {
            kind: McpGithubKind::Item {
                kind: GhKind::Issue,
                owner: "acme".into(),
                repo: "app".into(),
                number: 9,
            },
        })
    );
    assert_eq!(
        McpGithubCall::parse(
            "mcp__github__list_pull_requests",
            &serde_json::json!({"owner":"acme","repo":"app"})
        ),
        Some(McpGithubCall {
            kind: McpGithubKind::List {
                scope: GhListScope::PR,
                repo: Some("acme/app".into()),
            },
        })
    );
    assert_eq!(
        McpGithubCall::parse(
            "mcp__github__search_issues",
            &serde_json::json!({"q":"author:@me"})
        ),
        Some(McpGithubCall {
            kind: McpGithubKind::List {
                scope: GhListScope::BOTH,
                repo: None,
            },
        })
    );
    // Agy double-encoded JSON string arguments.
    assert_eq!(
        McpGithubCall::parse_agy(
            "mcp__github__get_issue",
            &serde_json::json!({"owner":"\"acme\"","repo":"\"app\"","issue_number":"\"42\""})
        ),
        Some(McpGithubCall {
            kind: McpGithubKind::Item {
                kind: GhKind::Issue,
                owner: "acme".into(),
                repo: "app".into(),
                number: 42,
            },
        })
    );
    // Non-GitHub issue trackers must be ignored.
    assert_eq!(
        McpGithubCall::parse(
            "mcp__linear__list_issues",
            &serde_json::json!({"team":"ENG"})
        ),
        None
    );
    assert_eq!(
        McpGithubCall::parse(
            "mcp__jira__get_issue",
            &serde_json::json!({"project":"APP","key":"APP-12"})
        ),
        None
    );
}

#[test]
fn listing_output_correlates_short_refs_and_ignores_ambiguous_or_unmentioned() {
    // Default tabular `gh search prs` output + answer mentioning only `#3178`.
    let mut sink = ArtifactSink::default();
    sink.record_shell_result(
            "gh search prs --owner Cancore-io --author @me --state open",
            "",
            "Cancore-io/backend\t3178\topen\tfeat(a)\nCancore-io/backend\t12\topen\tfeat(b)\nCancore-io/gitops\t12\topen\tchore(c)\nCancore-io/gitops\t99\topen\tunmentioned\n",
            false,
            "t1",
        );
    sink.record_assistant_text(
            "Open:\n• #3178 — feat(a)\n• #3178 again and https://github.com/Cancore-io/backend/pull/3178\n• #12 ambiguous\n• Cancore-io/gitops#12 explicit\n",
            "t2",
        );
    sink.end_turn();

    let got: Vec<_> = sink
        .out
        .iter()
        .map(|a| {
            (
                a.kind.as_str(),
                a.url.as_str(),
                a.count,
                a.created,
                a.proven,
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "pr",
                "https://github.com/Cancore-io/backend/pull/3178",
                1,
                false,
                true,
            ),
            (
                "pr",
                "https://github.com/Cancore-io/gitops/pull/12",
                1,
                false,
                true,
            ),
        ]
    );

    // Unmentioned items in `gh pr list` stdout produce zero artifacts.
    let mut quiet = ArtifactSink::default();
    quiet.record_shell_result(
        "gh pr list --repo acme/app",
        "",
        "101\tfeat one\n102\tfeat two\n",
        false,
        "t1",
    );
    quiet.record_assistant_text("Checked the repo; nothing relevant.", "t2");
    quiet.end_turn();
    assert!(quiet.out.is_empty());

    // An issue URL embedded in `gh pr list` output must not be harvested or correlate with `#99`.
    let mut scoped = ArtifactSink::default();
    scoped.record_shell_result(
            "gh pr list --repo acme/app --json url,body",
            "",
            r#"[{"url":"https://github.com/acme/app/pull/50","body":"Fixes https://github.com/acme/app/issues/99"}]"#,
            false,
            "t1",
        );
    scoped.record_assistant_text("See #50 (related #99)", "t2");
    scoped.end_turn();
    let scoped_got: Vec<_> = scoped
        .out
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str()))
        .collect();
    assert_eq!(
        scoped_got,
        vec![("pr", "https://github.com/acme/app/pull/50")]
    );
}

#[test]
fn agy_default_cwd_mcp_interleaving_exit_code_field_and_subagent_prs() {
    let root = std::env::temp_dir().join(format!("pa-agy-sys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join(".git/config"),
        "[remote \"origin\"]\n\turl = git@github.com:acme/widget.git\n",
    )
    .unwrap();

    let logs = root.join("brain/parent-1/.system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    let tr_path = logs.join("transcript.jsonl");
    let lines = [
            // Truncated command output with top-level JSON `"exit_code": 0` (no text banner).
            r#"{"step_index":0,"type":"PLANNER_RESPONSE","created_at":"2026-12-21T10:00:00Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"gh pr view 42\""}}]}"#,
            r#"{"step_index":1,"type":"GENERIC","exit_code":0,"created_at":"2026-12-21T10:00:01Z","content":"truncated output"}"#,
            // Non-shell calls interleaved: read_file + mcp__github__list_pull_requests + mcp__github__get_issue.
            r#"{"step_index":2,"type":"PLANNER_RESPONSE","created_at":"2026-12-21T10:00:02Z","tool_calls":[{"name":"read_file","args":{"Path":"\"/w/foo.rs\""}},{"name":"mcp__github__list_pull_requests","args":{"owner":"\"acme\"","repo":"\"widget\""}},{"name":"mcp__github__get_issue","args":{"owner":"\"acme\"","repo":"\"widget\"","issue_number":"\"7\""}}]}"#,
            r#"{"step_index":3,"type":"GENERIC","created_at":"2026-12-21T10:00:03Z","content":"remote: https://github.com/quoted/noise/pull/999\n"}"#,
            r#"{"step_index":4,"type":"GENERIC","created_at":"2026-12-21T10:00:04Z","content":"[{\"url\":\"https://github.com/acme/widget/pull/55\"}]"}"#,
            r#"{"step_index":5,"type":"GENERIC","created_at":"2026-12-21T10:00:05Z","content":"{\"number\":7}"}"#,
            r##"{"step_index":6,"type":"PLANNER_RESPONSE","created_at":"2026-12-21T10:00:06Z","content":"See #55"}"##,
        ]
        .join("\n");
    std::fs::write(&tr_path, lines).unwrap();

    let adapter = TranscriptFormat::Agy.adapter();
    let mut tr = Transcript::with_default_cwd(adapter, repo.to_str().unwrap());
    let got = tr.update(&tr_path);
    let items: Vec<_> = got
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created, a.proven))
        .collect();
    assert_eq!(
        items,
        vec![
            ("pr", "https://github.com/acme/widget/pull/42", false, true),
            (
                "issue",
                "https://github.com/acme/widget/issues/7",
                false,
                true
            ),
            ("pr", "https://github.com/acme/widget/pull/55", false, true),
        ]
    );

    #[cfg(feature = "sqlite")]
    {
        let child_logs = root.join("brain/child-1/.system_generated/logs");
        std::fs::create_dir_all(&child_logs).unwrap();
        let child_tr = child_logs.join("transcript.jsonl");
        std::fs::write(
                &child_tr,
                [
                    r#"{"step_index":0,"type":"PLANNER_RESPONSE","created_at":"2026-12-21T10:05:00Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"gh pr view 88\""}}]}"#,
                    r#"{"step_index":1,"type":"GENERIC","exit_code":0,"created_at":"2026-12-21T10:05:01Z","content":"ok"}"#,
                ]
                .join("\n"),
            )
            .unwrap();
        let db = root.join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    preview TEXT,
                    last_modified_time TEXT,
                    workspace_uris TEXT,
                    status TEXT,
                    parent_conversation_id TEXT,
                    nesting_depth INTEGER,
                    killed INTEGER
                );
                INSERT INTO conversation_summaries VALUES (
                    'child-1', 'Sub', '', '2026-12-21 10:05:01+00:00',
                    '[]', 'CASCADE_RUN_STATUS_IDLE', 'parent-1', 1, 0
                );",
        )
        .unwrap();
        drop(conn);

        let with_sub = tr.update(&tr_path);
        assert!(
            with_sub
                .iter()
                .any(|a| a.kind == "pr" && a.url == "https://github.com/acme/widget/pull/88"),
            "expected subagent PR #88 in {with_sub:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn codex_search_prs_and_mcp_github_calls_extract_artifacts() {
    let dir = std::env::temp_dir().join(format!("pa-codex-gh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let tr_path = dir.join("rollout.jsonl");

    let data = [
            r#"{"type":"session_meta","timestamp":"2026-12-21T10:00:00Z","payload":{"cwd":"/w"}}"#,
            r#"{"type":"response_item","timestamp":"2026-12-21T10:00:01Z","payload":{"type":"function_call","name":"exec_command","call_id":"c1","arguments":"{\"cmd\":\"gh search prs --owner acme\"}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-12-21T10:00:02Z","payload":{"type":"function_call_output","call_id":"c1","output":"acme/web\t21\topen\tfix nav\n"}}"#,
            r##"{"type":"response_item","timestamp":"2026-12-21T10:00:03Z","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Open: #21"}]}}"##,
            r#"{"type":"event_msg","timestamp":"2026-12-21T10:01:00Z","payload":{"type":"user_message","message":"next"}}"#,
            r#"{"type":"response_item","timestamp":"2026-12-21T10:01:01Z","payload":{"type":"function_call","name":"mcp__github__create_pull_request","call_id":"c2","arguments":"{\"owner\":\"acme\",\"repo\":\"web\"}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-12-21T10:01:02Z","payload":{"type":"function_call_output","call_id":"c2","output":"{\"html_url\":\"https://github.com/acme/web/pull/22\"}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-12-21T10:01:03Z","payload":{"type":"function_call","name":"mcp__github__list_pull_requests","call_id":"c3","arguments":"{\"owner\":\"acme\",\"repo\":\"web\"}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-12-21T10:01:04Z","payload":{"type":"function_call_output","call_id":"c3","output":"[{\"html_url\":\"https://github.com/acme/web/pull/23\"}]"}}"#,
            r#"{"type":"response_item","timestamp":"2026-12-21T10:01:05Z","payload":{"type":"function_call","name":"mcp__github__get_issue","call_id":"c4","arguments":"{\"owner\":\"acme\",\"repo\":\"web\",\"issue_number\":24}"}}"#,
            r#"{"type":"response_item","timestamp":"2026-12-21T10:01:06Z","payload":{"type":"function_call_output","call_id":"c4","output":"{\"number\":24}"}}"#,
            r##"{"type":"response_item","timestamp":"2026-12-21T10:01:07Z","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Also #23"}]}}"##,
        ]
        .join("\n");
    std::fs::write(&tr_path, data).unwrap();

    let got = Transcript::for_format(TranscriptFormat::Codex).update(&tr_path);
    let _ = std::fs::remove_dir_all(&dir);
    let items: Vec<_> = got
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created, a.proven))
        .collect();
    assert_eq!(
        items,
        vec![
            ("pr", "https://github.com/acme/web/pull/21", false, true),
            ("pr", "https://github.com/acme/web/pull/22", true, true),
            (
                "issue",
                "https://github.com/acme/web/issues/24",
                false,
                true
            ),
            ("pr", "https://github.com/acme/web/pull/23", false, true),
        ]
    );
}

#[test]
fn claude_api_search_and_mcp_issue_calls_extract_artifacts() {
    let dir = std::env::temp_dir().join(format!("pa-claude-gh-api-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let tr_path = dir.join("s.jsonl");

    let data = [
            r#"{"type":"assistant","timestamp":"2026-12-21T10:00:00Z","cwd":"/w","message":{"content":[{"type":"tool_use","id":"c1","name":"Bash","input":{"command":"gh api search/issues?q=author:@me"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-12-21T10:00:01Z","message":{"content":[{"type":"tool_result","tool_use_id":"c1","content":"{\"items\":[{\"html_url\":\"https://github.com/acme/app/pull/31\"},{\"html_url\":\"https://github.com/acme/app/issues/32\"}]}"}]}}"#,
            r##"{"type":"assistant","timestamp":"2026-12-21T10:00:02Z","cwd":"/w","message":{"content":[{"type":"text","text":"Results: #31 and #32"}]}}"##,
            r#"{"type":"user","timestamp":"2026-12-21T10:01:00Z","message":{"content":"issues via mcp"}}"#,
            r#"{"type":"assistant","timestamp":"2026-12-21T10:01:01Z","cwd":"/w","message":{"content":[{"type":"tool_use","id":"c2","name":"mcp__github__create_issue","input":{"owner":"acme","repo":"app"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-12-21T10:01:02Z","message":{"content":[{"type":"tool_result","tool_use_id":"c2","content":"{\"html_url\":\"https://github.com/acme/app/issues/33\"}"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-12-21T10:01:03Z","cwd":"/w","message":{"content":[{"type":"tool_use","id":"c3","name":"mcp__github__get_issue","input":{"owner":"acme","repo":"app","issue_number":34}}]}}"#,
            r#"{"type":"user","timestamp":"2026-12-21T10:01:04Z","message":{"content":[{"type":"tool_result","tool_use_id":"c3","content":"{}"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-12-21T10:01:05Z","cwd":"/w","message":{"content":[{"type":"tool_use","id":"c4","name":"mcp__github__search_issues","input":{"q":"repo:acme/app"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-12-21T10:01:06Z","message":{"content":[{"type":"tool_result","tool_use_id":"c4","content":"{\"items\":[{\"html_url\":\"https://github.com/acme/app/pull/35\"}]}"}]}}"#,
            r##"{"type":"assistant","timestamp":"2026-12-21T10:01:07Z","cwd":"/w","message":{"content":[{"type":"text","text":"Also #35"}]}}"##,
        ]
        .join("\n");
    std::fs::write(&tr_path, data).unwrap();

    let got = Transcript::for_format(TranscriptFormat::Claude).update(&tr_path);
    let _ = std::fs::remove_dir_all(&dir);
    let items: Vec<_> = got
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created, a.proven))
        .collect();
    assert_eq!(
        items,
        vec![
            ("pr", "https://github.com/acme/app/pull/31", false, true),
            (
                "issue",
                "https://github.com/acme/app/issues/32",
                false,
                true
            ),
            ("issue", "https://github.com/acme/app/issues/33", true, true),
            (
                "issue",
                "https://github.com/acme/app/issues/34",
                false,
                true
            ),
            ("pr", "https://github.com/acme/app/pull/35", false, true),
        ]
    );
}

#[test]
fn agy_search_prs_turn_extracts_answer_prs_and_isolates_turns() {
    let dir = std::env::temp_dir().join(format!("pa-agy-search-prs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let tr_path = dir.join("transcript.jsonl");

    let lines = [
            r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-21T10:00:00Z","content":"<USER_REQUEST>\nкакие у меня открытые пр?\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-12-21T10:00:01Z","tool_calls":[{"name":"run_command","args":{"CommandLine":"\"gh search prs --owner Cancore-io --author @me --state open\""}}]}"#,
            r#"{"step_index":2,"type":"GENERIC","created_at":"2026-12-21T10:00:02Z","content":"Command exited with code 0.\n\nCancore-io/backend\t3178\topen\n"}"#,
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-12-21T10:00:03Z","content":"6 open PRs:\n- [#3178](https://github.com/Cancore-io/backend/pull/3178/files)\n- https://github.com/Cancore-io/backend/pull/3147\n- https://github.com/Cancore-io/frontend-swap/pull/1416\n- https://github.com/Cancore-io/frontend-swap/pull/1405\n- https://github.com/Cancore-io/gitops/pull/729\n- https://github.com/Cancore-io/gitops/pull/726\n- https://github.com/Cancore-io/backend/pull/new/foo\n- https://github.com/Cancore-io/backend/issues/12\n"}"#,
            r#"{"step_index":4,"type":"USER_INPUT","created_at":"2026-12-21T10:01:00Z","content":"<USER_REQUEST>\nдругой вопрос\n</USER_REQUEST>"}"#,
            r#"{"step_index":5,"type":"PLANNER_RESPONSE","created_at":"2026-12-21T10:01:01Z","content":"BTW remember https://github.com/Cancore-io/backend/pull/9999\n"}"#,
        ]
        .join("\n");

    let expected = vec![
        "https://github.com/Cancore-io/backend/pull/3178",
        "https://github.com/Cancore-io/backend/pull/3147",
        "https://github.com/Cancore-io/frontend-swap/pull/1416",
        "https://github.com/Cancore-io/frontend-swap/pull/1405",
        "https://github.com/Cancore-io/gitops/pull/729",
        "https://github.com/Cancore-io/gitops/pull/726",
    ];

    // Incremental read matches full read across line cuts.
    let mut inc = Transcript::for_format(TranscriptFormat::Agy);
    let bytes = lines.as_bytes();
    for cut in [
        bytes.len() / 3,
        bytes.len() / 2,
        bytes.len() * 2 / 3,
        bytes.len(),
    ] {
        std::fs::write(&tr_path, &bytes[..cut]).unwrap();
        let got = inc.update(&tr_path);
        let mut full = Transcript::for_format(TranscriptFormat::Agy);
        let exp = full.update(&tr_path);
        let norm = |v: Vec<Artifact>| {
            v.into_iter()
                .map(|a| (a.kind, a.url, a.count, a.created, a.proven))
                .collect::<Vec<_>>()
        };
        assert_eq!(norm(got), norm(exp), "mismatch at cut {cut}");
    }

    let got = inc.update(&tr_path);
    assert!(
        inc.sink.last_repo.is_none(),
        "search must not pollute last_repo"
    );
    let got_prs: Vec<_> = got
        .iter()
        .filter(|a| a.kind == "pr")
        .map(|a| a.url.as_str())
        .collect();
    assert_eq!(got_prs, expected);
    assert!(got.iter().all(|a| a.kind == "pr" && !a.created && a.proven));
    assert_eq!(got.len(), 6, "unexpected extras: {got:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn answer_gh_items_gate_on_success_kind_and_cap() {
    // Failed command does not unlock PR extraction.
    let mut failed_sink = ArtifactSink::default();
    failed_sink.record_shell_result("gh search prs", "", "HTTP 500", true, "t1");
    failed_sink.record_assistant_text("https://github.com/acme/app/pull/1", "t2");
    failed_sink.end_turn();
    assert!(failed_sink.out.is_empty());

    let mut gh_err_sink = ArtifactSink::default();
    gh_err_sink.record_shell_result("gh pr list", "", "no pull requests found", false, "t1");
    gh_err_sink.record_assistant_text("https://github.com/acme/app/pull/2", "t2");
    gh_err_sink.end_turn();
    assert!(gh_err_sink.out.is_empty());

    // `gh issue list` unlocks only issues, not PRs.
    let mut issue_sink = ArtifactSink::default();
    issue_sink.record_shell_result("gh issue list", "", "#10 bug", false, "t1");
    issue_sink.record_assistant_text(
        "https://github.com/acme/app/issues/10 https://github.com/acme/app/pull/10",
        "t2",
    );
    issue_sink.end_turn();
    assert_eq!(
        issue_sink
            .out
            .iter()
            .map(|a| (a.kind.as_str(), a.url.as_str(), a.created, a.proven))
            .collect::<Vec<_>>(),
        vec![(
            "issue",
            "https://github.com/acme/app/issues/10",
            false,
            true
        )]
    );

    // Cap at MAX_ANSWER_GH_ITEMS; duplicates increment count without consuming cap;
    // pre-existing `created: true` stays `created: true`.
    let mut cap_sink = ArtifactSink::default();
    cap_sink.record_shell_result(
        "gh pr create --title x",
        "",
        "https://github.com/acme/app/pull/1\n",
        false,
        "t0",
    );
    cap_sink.record_shell_result("gh search prs", "", "ok", false, "t1");
    let mut text = String::from("https://github.com/acme/app/pull/1 ");
    for n in 2..=65 {
        text.push_str(&format!("https://github.com/acme/app/pull/{n} "));
    }
    cap_sink.record_assistant_text(&text, "t2");
    cap_sink.end_turn();
    assert_eq!(cap_sink.out.len(), 1 + MAX_ANSWER_GH_ITEMS);
    let first = cap_sink
        .out
        .iter()
        .find(|a| a.url == "https://github.com/acme/app/pull/1")
        .unwrap();
    assert!(first.created);
    assert_eq!(first.count, 2);
}

#[test]
fn claude_list_prs_and_mcp_list_extract_answer_prs() {
    let dir = std::env::temp_dir().join(format!("pa-claude-list-prs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let tr_path = dir.join("s.jsonl");

    let data = [
            r#"{"type":"assistant","timestamp":"2026-12-21T10:00:00Z","cwd":"/w","message":{"content":[{"type":"tool_use","id":"c1","name":"Bash","input":{"command":"gh pr list --repo acme/app"}}]}}"#,
            r##"{"type":"user","timestamp":"2026-12-21T10:00:01Z","message":{"content":[{"type":"tool_result","tool_use_id":"c1","content":"#11 feat"}]}}"##,
            r#"{"type":"assistant","timestamp":"2026-12-21T10:00:02Z","cwd":"/w","message":{"content":[{"type":"text","text":"Open: https://github.com/acme/app/pull/11"}]}}"#,
            r#"{"type":"user","timestamp":"2026-12-21T10:01:00Z","message":{"content":"now via mcp"}}"#,
            r#"{"type":"assistant","timestamp":"2026-12-21T10:01:01Z","cwd":"/w","message":{"content":[{"type":"tool_use","id":"c2","name":"mcp__github__list_pull_requests","input":{"owner":"acme","repo":"app"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-12-21T10:01:02Z","message":{"content":[{"type":"tool_result","tool_use_id":"c2","content":"[]"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-12-21T10:01:03Z","cwd":"/w","message":{"content":[{"type":"text","text":"Found https://github.com/acme/app/pull/12"}]}}"#,
        ]
        .join("\n");
    std::fs::write(&tr_path, data).unwrap();

    let got = Transcript::for_format(TranscriptFormat::Claude).update(&tr_path);
    let _ = std::fs::remove_dir_all(&dir);
    let urls: Vec<_> = got
        .iter()
        .map(|a| (a.kind.as_str(), a.url.as_str(), a.created, a.proven))
        .collect();
    assert_eq!(
        urls,
        vec![
            ("pr", "https://github.com/acme/app/pull/11", false, true),
            ("pr", "https://github.com/acme/app/pull/12", false, true),
        ]
    );
}
