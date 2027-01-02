//! Wire framing, JSON codecs, move chunk compression, environment filtering, and timestamp helpers.

use crate::Request;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

/// Protocol version exchanged in [`Hello`] / [`HelloAck`]; a mismatch ends the connection.
pub const PROTO_VERSION: u16 = 2;

/// Build version: Cargo semver, plus `+<commits since tag>.g<hash>` off a release tag
/// (set by `build.rs`).
pub const VERSION: &str = env!("PROTOAGENT_VERSION");

/// Frame flag: the payload is raw PTY bytes rather than JSON.
pub const FLAG_BINARY: u8 = 0b0000_0001;
/// Largest accepted payload, in bytes; bigger frames fail with [`FrameError::TooLarge`].
pub const MAX_FRAME: u32 = 4 * 1024 * 1024;

/// Largest [`Request::MoveRead`] answer, in bytes: as a JSON array a byte takes up to 4, so a
/// chunk stays well under [`MAX_FRAME`].
pub const MOVE_CHUNK: usize = 512 * 1024;

/// Largest [`Request::MoveReadPacked`] chunk, in bytes before packing: deflate adds little to
/// incompressible bytes and base64 a third, still under [`MAX_FRAME`].
pub const MOVE_CHUNK_PACKED: usize = 2 * 1024 * 1024;

/// A move chunk for the wire: deflated (fast level: transcripts shrink, a git bundle is
/// already packed) and base64'd.
///
/// ```
/// let s = protoagent_protocol::pack_chunk(&[7; 1000]);
/// assert!(s.len() < 100);
/// assert_eq!(protoagent_protocol::unpack_chunk(&s).unwrap(), vec![7; 1000]);
/// ```
pub fn pack_chunk(bytes: &[u8]) -> String {
    use base64::Engine;
    use std::io::Write;
    let mut z = flate2::write::DeflateEncoder::new(
        Vec::with_capacity(bytes.len() / 2),
        flate2::Compression::fast(),
    );
    // writing into a Vec cannot fail
    z.write_all(bytes).expect("deflate into memory");
    let z = z.finish().expect("deflate into memory");
    base64::engine::general_purpose::STANDARD.encode(z)
}

/// The bytes of a [`pack_chunk`] string; more than [`MOVE_CHUNK_PACKED`] of them is an error
/// (the string comes from another node).
pub fn unpack_chunk(s: &str) -> anyhow::Result<Vec<u8>> {
    use base64::Engine;
    use std::io::Read;
    let z = base64::engine::general_purpose::STANDARD.decode(s)?;
    let mut out = Vec::with_capacity(z.len().saturating_mul(2).min(MOVE_CHUNK_PACKED));
    flate2::read::DeflateDecoder::new(&z[..])
        .take(MOVE_CHUNK_PACKED as u64 + 1)
        .read_to_end(&mut out)?;
    anyhow::ensure!(out.len() <= MOVE_CHUNK_PACKED, "move chunk too large");
    Ok(out)
}

// ---------- framing ----------

/// Why reading or writing a frame failed.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("frame too large: {0}")]
    TooLarge(u32),
    #[error("connection closed")]
    Closed,
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

/// Writes one frame (`binary` sets [`FLAG_BINARY`]) in a single write and flushes.
/// Fails with [`FrameError::TooLarge`] above [`MAX_FRAME`].
///
/// ```
/// use protoagent_protocol::{read_frame, write_frame};
/// use std::io::Cursor;
///
/// let mut buf = Vec::new();
/// write_frame(&mut buf, b"\x1b[2J", true).unwrap();
/// assert_eq!(&buf[..5], &[4, 0, 0, 0, 1]); // len 4 LE, flags = binary
///
/// let (binary, payload) = read_frame(&mut Cursor::new(buf)).unwrap();
/// assert!(binary);
/// assert_eq!(payload, b"\x1b[2J");
/// ```
pub fn write_frame<W: Write>(w: &mut W, payload: &[u8], binary: bool) -> Result<(), FrameError> {
    // compared before the cast: a 4 GiB payload would wrap to a small `u32`, pass the check
    // and go out with a wrong length header, breaking the stream for the reader
    if payload.len() > MAX_FRAME as usize {
        let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        return Err(FrameError::TooLarge(len));
    }
    let len = payload.len() as u32; // ≤ MAX_FRAME
    let flags = if binary { FLAG_BINARY } else { 0 };
    // one writev per frame: header and payload in separate writes were three syscalls, and
    // gluing them copied every payload (up to 256 KB of batched output) into a new buffer
    let [l0, l1, l2, l3] = len.to_le_bytes();
    let hdr = [l0, l1, l2, l3, flags];
    let mut bufs = [std::io::IoSlice::new(&hdr), std::io::IoSlice::new(payload)];
    let mut bufs = &mut bufs[..];
    while !bufs.is_empty() {
        match w.write_vectored(bufs) {
            Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into()),
            Ok(n) => std::io::IoSlice::advance_slices(&mut bufs, n),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    w.flush()?;
    Ok(())
}

/// Reads one frame into `buf` (reusing its allocation) and returns whether the frame is binary.
/// A closed stream surfaces as [`FrameError::Io`] (`UnexpectedEof`).
pub fn read_frame_into<R: Read>(r: &mut R, buf: &mut Vec<u8>) -> Result<bool, FrameError> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)?;
    let len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    buf.clear();
    buf.resize(len as usize, 0);
    r.read_exact(buf)?;
    Ok(hdr[4] & FLAG_BINARY != 0)
}

/// Reads one frame and returns `(binary, payload)`. A closed stream surfaces as
/// [`FrameError::Io`] (`UnexpectedEof`).
pub fn read_frame<R: Read>(r: &mut R) -> Result<(bool, Vec<u8>), FrameError> {
    let mut payload = Vec::new();
    let binary = read_frame_into(r, &mut payload)?;
    Ok((binary, payload))
}

/// Serializes `value` and writes it as a JSON (non-binary) frame.
///
/// ```
/// use protoagent_protocol::{read_json, write_json, Hello, PROTO_VERSION};
/// use std::io::Cursor;
///
/// let mut buf = Vec::new();
/// let hello = Hello { proto: PROTO_VERSION, client: "doc".into(), auth: None };
/// write_json(&mut buf, &hello).unwrap();
///
/// let back: Hello = read_json(&mut Cursor::new(buf)).unwrap();
/// assert_eq!((back.proto, back.client.as_str()), (PROTO_VERSION, "doc"));
/// ```
pub fn write_json<W: Write, T: Serialize>(w: &mut W, value: &T) -> Result<(), FrameError> {
    let payload = serde_json::to_vec(value)?;
    write_frame(w, &payload, false)
}

/// Reads one frame and deserializes its payload as JSON (the binary flag is ignored).
pub fn read_json<R: Read, T: for<'de> Deserialize<'de>>(r: &mut R) -> Result<T, FrameError> {
    let (_bin, payload) = read_frame(r)?;
    Ok(serde_json::from_slice(&payload)?)
}

/// On-the-wire request format: `{id, ...action}`.
#[derive(Debug, Deserialize)]
pub struct WireRequest {
    pub id: u64,
    #[serde(flatten)]
    pub action: Request,
}

#[derive(Deserialize)]
struct WireRequestId {
    id: u64,
}

impl WireRequest {
    /// Decodes `{id, ...action}` directly from JSON bytes without `#[serde(flatten)]`
    /// buffering large payloads (e.g. 2.7 MiB `WriteFile`) into `serde::Content`.
    pub fn from_slice(payload: &[u8]) -> Result<Self, serde_json::Error> {
        let id = serde_json::from_slice::<WireRequestId>(payload)?.id;
        let action = serde_json::from_slice::<Request>(payload)?;
        Ok(Self { id, action })
    }
}

// ---------- environment ----------

/// Environment markers of a *foreign* agent session: if the daemon was started from
/// inside Claude Code (or opencode), spawned agents would inherit them and treat
/// themselves as child sessions — Claude then disables history ("Transcript saving
/// is off — inherited CLAUDE_CODE_CHILD_SESSION"). User configuration
/// (CLAUDE_CONFIG_DIR, ANTHROPIC_*, CLAUDE_CODE_USE_* …) is left untouched.
///
/// Also the identity of the terminal the daemon was started from: agents run in protoagent's
/// terminal, not there. Inherited `TERM_PROGRAM=WarpTerminal` + `WARP_*` made Claude's Warp
/// plugin print an OSC 777 for every agent event.
pub fn is_foreign_session_var(name: &str) -> bool {
    matches!(
        name,
        "CLAUDECODE"
            | "PROTOAGENT_CTL"
            | "AI_AGENT"
            | "CLAUDE_PID"
            | "CLAUDE_EFFORT"
            | "OPENCODE"
            | "OPENCODE_PID"
            | "CODEX_THREAD_ID"
            | "TERM_PROGRAM"
            | "TERM_PROGRAM_VERSION"
            | "TERM_SESSION_ID"
            | "ITERM_SESSION_ID"
            | "KITTY_WINDOW_ID"
            | "KITTY_PID"
            | "WT_SESSION"
    ) || name.starts_with("WARP_")
        || name.starts_with("GHOSTTY_")
        || name.starts_with("ANTIGRAVITY_")
        || (name.starts_with("CLAUDE_CODE_")
            && [
                "SESSION",
                "ENTRYPOINT",
                "MESSAGING",
                "BRIDGE",
                "EXECPATH",
                "VERSION",
                "SSE_PORT",
                "CHILD",
            ]
            .iter()
            .any(|m| name.contains(m)))
}

/// Names of such variables present in the current environment.
pub fn foreign_session_vars() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| is_foreign_session_var(k))
        .collect()
}

// ---------- helpers ----------

pub fn now_rfc3339() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    // Lightweight RFC3339 without external crates: seconds → ISO
    format_epoch(d.as_secs())
}

fn format_epoch(secs: u64) -> String {
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // civil_from_days (Howard Hinnant algorithm)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mth <= 2 { y + 1 } else { y };
    format!("{y:04}-{mth:02}-{d:02}T{h:02}:{m:02}:{s:02}+00:00")
}

#[cfg(test)]
mod frame_tests {
    use super::*;
    use crate::*;

    /// Takes at most 3 bytes per call: every partial write must be continued.
    struct Trickle(Vec<u8>);

    impl Write for Trickle {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let n = buf.len().min(3);
            self.0.extend_from_slice(&buf[..n]);
            Ok(n)
        }
        fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> std::io::Result<usize> {
            let first = bufs
                .iter()
                .find(|b| !b.is_empty())
                .map_or(&[][..], |b| &b[..]);
            self.write(first)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A daemon older than `caps` sends no such field: it parses as "unknown" (#614).
    #[test]
    fn hello_ack_from_an_old_daemon_has_no_caps() {
        let ack: HelloAck =
            serde_json::from_value(serde_json::json!({"proto": 2, "server": "protoagentd/0.6.2"}))
                .unwrap();
        assert_eq!(ack.caps, None);
        // and an ack without caps keeps the old shape
        assert_eq!(
            serde_json::to_value(&ack).unwrap(),
            serde_json::json!({"proto": 2, "server": "protoagentd/0.6.2"})
        );
    }

    /// A chunk from another node that inflates past the limit is refused, not read whole.
    #[test]
    fn unpack_chunk_refuses_an_oversized_chunk() {
        let big = pack_chunk(&vec![0; MOVE_CHUNK_PACKED + 1]);
        assert!(big.len() < 64 * 1024, "zeros deflate small");
        assert!(unpack_chunk(&big).is_err());
        let max = vec![1; MOVE_CHUNK_PACKED];
        assert_eq!(unpack_chunk(&pack_chunk(&max)).unwrap(), max);
    }

    #[test]
    fn hello_ack_caps_wire_shape() {
        let ack = HelloAck {
            proto: 2,
            server: "d".into(),
            caps: Some(cap::ALL.iter().map(|c| c.to_string()).collect()),
        };
        assert_eq!(
            serde_json::to_value(&ack).unwrap(),
            serde_json::json!({
                "proto": 2,
                "server": "d",
                "caps": [
                    "assignments",
                    "linear",
                    "hook",
                    "read_file",
                    "write_file",
                    "move_read_packed",
                    "pr_viewer",
                    "pr_actions",
                    "semantic_control",
                    "agent_catalog",
                    "fs_browser",
                    "git_status",
                    "pipelines",
                    "activity",
                    "moves",
                    "projects",
                    "halt",
                    "set_color",
                    "machine",
                    "github",
                    "screen",
                    "watch_delta",
                    "project_secrets",
                    "node_config",
                    "handoff_verdict",
                    "run_replay",
                    "run_link",
                    "step_start",
                    "acp",
                    "intake_status"
                ]
            })
        );
        // each name is the request's own action tag
        for (c, req) in [
            (cap::WATCH_DELTA, serde_json::to_value(Request::WatchDelta)),
            (
                cap::MOVE_PACKED,
                serde_json::to_value(Request::MoveReadPacked {
                    token: "t".into(),
                    name: "n".into(),
                    off: 0,
                }),
            ),
            (
                cap::ASSIGNMENTS,
                serde_json::to_value(Request::Assignments {
                    workdir: "/w".into(),
                }),
            ),
            (
                cap::LINEAR,
                serde_json::to_value(Request::Linear { items: vec![] }),
            ),
            (
                cap::HOOK,
                serde_json::to_value(Request::Hook {
                    name: "s".into(),
                    raw: String::new(),
                }),
            ),
            (
                cap::READ_FILE,
                serde_json::to_value(Request::ReadFile {
                    path: "/f".into(),
                    offset: 0,
                    len: 1,
                }),
            ),
            (
                cap::WRITE_FILE,
                serde_json::to_value(Request::WriteFile {
                    path: "/f".into(),
                    data: String::new(),
                    expected_mtime_ms: None,
                }),
            ),
            (
                cap::INTAKE_STATUS,
                serde_json::to_value(Request::IntakeStatus {
                    workdir: "/w".into(),
                }),
            ),
        ] {
            assert_eq!(req.unwrap()["action"], c);
        }
    }

    #[test]
    fn intake_requests_and_status_wire_shape() {
        assert!(cap::ALL.contains(&cap::INTAKE_STATUS));

        let status_req = Request::IntakeStatus {
            workdir: "/repo".into(),
        };
        let status_json = serde_json::to_value(&status_req).unwrap();
        assert_eq!(
            status_json,
            serde_json::json!({"action": "intake_status", "workdir": "/repo"})
        );
        let parsed =
            WireRequest::from_slice(br#"{"id":11,"action":"intake_status","workdir":"/repo"}"#)
                .unwrap();
        assert_eq!(parsed.id, 11);
        assert!(matches!(
            parsed.action,
            Request::IntakeStatus { workdir } if workdir == "/repo"
        ));

        for (action, expected_inner) in [
            (
                IntakeActionKind::PauseIntake,
                serde_json::json!({"kind": "pause_intake"}),
            ),
            (
                IntakeActionKind::ResumeIntake,
                serde_json::json!({"kind": "resume_intake"}),
            ),
            (
                IntakeActionKind::PausePack {
                    slug: "alpha".into(),
                },
                serde_json::json!({"kind": "pause_pack", "slug": "alpha"}),
            ),
            (
                IntakeActionKind::ResumePack {
                    slug: "alpha".into(),
                },
                serde_json::json!({"kind": "resume_pack", "slug": "alpha"}),
            ),
            (
                IntakeActionKind::RemovePack {
                    slug: "alpha".into(),
                },
                serde_json::json!({"kind": "remove_pack", "slug": "alpha"}),
            ),
        ] {
            let req = Request::IntakeAction {
                workdir: "/repo".into(),
                action: action.clone(),
            };
            let v = serde_json::to_value(&req).unwrap();
            assert_eq!(
                v,
                serde_json::json!({
                    "action": "intake_action",
                    "workdir": "/repo",
                    "intake_action": expected_inner,
                })
            );
            let mut wire = v;
            wire["id"] = serde_json::json!(12);
            let bytes = serde_json::to_vec(&wire).unwrap();
            let decoded = WireRequest::from_slice(&bytes).unwrap();
            assert_eq!(decoded.id, 12);
            assert!(matches!(
                decoded.action,
                Request::IntakeAction { workdir, action: got }
                if workdir == "/repo" && got == action
            ));
        }

        // Frozen-v1 backcompat: empty object and unknown state deserialize cleanly.
        let empty: IntakeStatus = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.state, IntakeState::Unconfigured);
        assert!(!empty.has_triggers_file);
        assert!(empty.packs.is_empty());
        let future_state: IntakeStatus =
            serde_json::from_str(r#"{"state":"future_mode"}"#).unwrap();
        assert_eq!(future_state.state, IntakeState::Unconfigured);
        assert_eq!(
            serde_json::from_str::<IntakeFindingLevel>(r#""info""#).unwrap(),
            IntakeFindingLevel::Warning
        );

        let populated = IntakeStatus {
            state: IntakeState::Breaker,
            has_triggers_file: true,
            breaker_tripped: true,
            consecutive_failures: 3,
            max_consecutive_failures: 3,
            active_runs: 1,
            max_concurrent_runs: 2,
            daily_spent_micro_usd: 4_200_000,
            daily_max_micro_usd: Some(25_000_000),
            last_note: Some("stopped".into()),
            last_tick_at: Some(1_700_000_000),
            triggers: vec![IntakeTriggerSummary {
                id: "waves".into(),
                source: "local_waves".into(),
                interval_secs: Some(30),
                pipeline: "feature-wave-draft".into(),
                last_polled_at: Some(1_699_999_990),
                last_note: Some("blocked".into()),
            }],
            findings: vec![IntakeFinding {
                code: "breaker_tripped".into(),
                level: IntakeFindingLevel::Blocker,
                message: "breaker tripped".into(),
                fix_cmd: Some("protoagent runs".into()),
            }],
            packs: vec![IntakePack {
                slug: "epic-a".into(),
                priority: -1,
                enqueued_at: 100,
                paused: false,
                from_wave: 1,
                labels: vec!["ui".into()],
                pipeline: Some("feature-wave-draft".into()),
                state: "running".into(),
                waves: vec![IntakeWave {
                    wave: 1,
                    title: "feat: wave one".into(),
                    state: "running".into(),
                    run_id: Some("r1".into()),
                    waiting: true,
                    duration_secs: Some(120),
                    cost_usd: 1.25,
                    pr_url: Some("https://github.com/o/r/pull/42".into()),
                    pr_label: Some("#42".into()),
                    current_step: Some("audit".into()),
                    current_step_secs: Some(30),
                    error_note: None,
                    updated_at_secs: Some(1_700_000_000),
                    steps: vec![IntakeWaveStep {
                        id: "audit".into(),
                        state: "running".into(),
                        waiting: true,
                        duration_secs: Some(30),
                    }],
                    has_summary: true,
                    has_retro: false,
                }],
                done_waves: 0,
                total_waves: 1,
                total_duration_secs: 120,
                total_cost_usd: 1.25,
                pr_count: 1,
                updated_at_secs: Some(1_700_000_000),
            }],
            ..Default::default()
        };
        let encoded = serde_json::to_value(&populated).unwrap();
        let decoded: IntakeStatus = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, populated);
    }

    #[test]
    fn node_config_wire_shape() {
        assert!(cap::ALL.contains(&cap::NODE_CONFIG));
        let req = Request::NodeConfig { refresh: true };
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "action": "node_config",
                "refresh": true
            })
        );
        let back: Request = serde_json::from_value(v).unwrap();
        assert!(matches!(back, Request::NodeConfig { refresh: true }));

        let default_req: Request =
            serde_json::from_value(serde_json::json!({ "action": "node_config" })).unwrap();
        assert!(matches!(
            default_req,
            Request::NodeConfig { refresh: false }
        ));
    }

    #[test]
    fn step_requests_wire_shape() {
        use crate::{MoveFile, StepPackage, StepPhase, StepReport};
        assert!(cap::ALL.contains(&cap::STEP_START));
        let start = Request::StepStart {
            package: StepPackage {
                token: "t1".into(),
                remote: "https://github.com/o/r".into(),
                head: "aa".into(),
                snapshot: "bb".into(),
                run: serde_json::json!({"v": 1}),
            },
        };
        assert_eq!(
            serde_json::to_value(start).unwrap(),
            serde_json::json!({"action": cap::STEP_START, "package": {"token": "t1",
                "remote": "https://github.com/o/r", "head": "aa", "snapshot": "bb",
                "run": {"v": 1}}})
        );
        assert_eq!(
            serde_json::to_value(Request::StepPoll { token: "t1".into() }).unwrap(),
            serde_json::json!({"action": "step_poll", "token": "t1"})
        );
        assert_eq!(
            serde_json::to_value(Request::StepDrop {
                token: "t1".into(),
                discard: true
            })
            .unwrap(),
            serde_json::json!({"action": "step_drop", "token": "t1", "discard": true})
        );
        // the destructive choice is never the default
        assert!(matches!(
            serde_json::from_value(serde_json::json!({"action": "step_drop", "token": "t1"}))
                .unwrap(),
            Request::StepDrop { discard: false, .. }
        ));
        let bare: StepReport =
            serde_json::from_value(serde_json::json!({"phase": "working"})).unwrap();
        assert_eq!(bare, StepReport::default());
        let done = StepReport {
            phase: StepPhase::Failed,
            reason: "exit code 1".into(),
            files: vec![MoveFile {
                name: "output.txt".into(),
                size: 3,
            }],
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(done).unwrap(),
            serde_json::json!({"phase": "failed", "reason": "exit code 1", "cost_usd": 0.0,
                "input": 0, "output": 0, "files": [{"name": "output.txt", "size": 3}]})
        );
    }

    #[test]
    fn run_replay_wire_shape() {
        assert!(cap::ALL.contains(&cap::RUN_REPLAY));
        let v = serde_json::to_value(Request::RunReplay {
            workdir: "/p".into(),
            run: "r1".into(),
            step: 1,
            feedback: "src/a.rs:3 leak".into(),
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"action": cap::RUN_REPLAY, "workdir": "/p", "run": "r1",
                "step": 1, "feedback": "src/a.rs:3 leak"})
        );
        let bare =
            serde_json::json!({"action": "run_replay", "workdir": "/p", "run": "r1", "step": 0});
        assert!(matches!(
            serde_json::from_value(bare).unwrap(),
            Request::RunReplay { step: 0, feedback, .. } if feedback.is_empty()
        ));
    }

    #[test]
    fn project_secret_wire_shape() {
        assert!(cap::ALL.contains(&cap::PROJECT_SECRETS));
        let set = Request::SetProjectSecret {
            workdir: "/proj".into(),
            key: "LINEAR_API_KEY".into(),
            value: Some("lin_secret".into()),
        };
        let v = serde_json::to_value(&set).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "action": "set_project_secret",
                "workdir": "/proj",
                "key": "LINEAR_API_KEY",
                "value": "lin_secret"
            })
        );
        let back: Request = serde_json::from_value(v).unwrap();
        assert!(matches!(
            back,
            Request::SetProjectSecret { key, value: Some(val), .. }
            if key == "LINEAR_API_KEY" && val == "lin_secret"
        ));

        let clear: Request = serde_json::from_value(serde_json::json!({
            "action": "set_project_secret",
            "workdir": "/proj",
            "key": "LINEAR_API_KEY"
        }))
        .unwrap();
        assert!(matches!(
            clear,
            Request::SetProjectSecret { key, value: None, .. }
            if key == "LINEAR_API_KEY"
        ));
    }

    #[test]
    fn watch_delta_frame_wire_shape() {
        let ping = serde_json::to_vec(&WatchDeltaFrame::Ping).unwrap();
        assert_eq!(ping, br#"{"type":"ping"}"#);
        assert!(
            ping.len() <= 20,
            "ping frame should stay tiny: {}",
            ping.len()
        );
        assert_eq!(
            serde_json::from_slice::<WatchDeltaFrame>(&ping).unwrap(),
            WatchDeltaFrame::Ping
        );

        let delta = WatchDeltaFrame::Delta {
            changed: vec![],
            removed: vec![],
            projects_gen: 3,
            health_rev: 4,
            machine_rev: 5,
            github_rev: 6,
            linear_rev: 7,
        };
        let dv = serde_json::to_value(&delta).unwrap();
        assert_eq!(
            dv,
            serde_json::json!({
                "type": "delta",
                "projects_gen": 3,
                "health_rev": 4,
                "machine_rev": 5,
                "github_rev": 6,
                "linear_rev": 7
            })
        );
        assert_eq!(
            serde_json::from_value::<WatchDeltaFrame>(dv).unwrap(),
            delta
        );

        let s = SessionInfo {
            name: "alpha".into(),
            status: Status::Running,
            ..Default::default()
        };
        let snap = WatchDeltaFrame::Snapshot {
            sessions: vec![s.clone()],
            projects_gen: 1,
            health_rev: 2,
            machine_rev: 3,
            github_rev: 4,
            linear_rev: 5,
        };
        let sv = serde_json::to_value(&snap).unwrap();
        assert_eq!(sv["type"], "snapshot");
        assert_eq!(sv["sessions"][0]["name"], "alpha");
        assert_eq!(serde_json::from_value::<WatchDeltaFrame>(sv).unwrap(), snap);

        let delta_non_empty = WatchDeltaFrame::Delta {
            changed: vec![s],
            removed: vec!["beta".into()],
            projects_gen: 8,
            health_rev: 9,
            machine_rev: 10,
            github_rev: 11,
            linear_rev: 12,
        };
        let dnv = serde_json::to_value(&delta_non_empty).unwrap();
        assert_eq!(dnv["changed"][0]["name"], "alpha");
        assert_eq!(dnv["removed"], serde_json::json!(["beta"]));
        assert_eq!(
            serde_json::from_value::<WatchDeltaFrame>(dnv).unwrap(),
            delta_non_empty
        );
    }

    #[test]
    fn session_info_loop_interval_secs_is_optional_on_wire() {
        let base = SessionInfo {
            name: "alpha".into(),
            status: Status::Running,
            loop_active: true,
            loop_interval_secs: None,
            ..Default::default()
        };
        let json_none = serde_json::to_string(&base).unwrap();
        assert!(!json_none.contains("loop_interval_secs"), "{json_none}");
        let parsed_none: SessionInfo = serde_json::from_str(&json_none).unwrap();
        assert_eq!(parsed_none.loop_interval_secs, None);

        let with_iv = SessionInfo {
            loop_interval_secs: Some(900),
            ..base
        };
        let json_some = serde_json::to_string(&with_iv).unwrap();
        let parsed_some: SessionInfo = serde_json::from_str(&json_some).unwrap();
        assert_eq!(parsed_some.loop_interval_secs, Some(900));
    }

    #[test]
    fn wire_request_from_slice_matches_serde_without_content_buffer() {
        let list = br#"{"id":7,"action":"list"}"#;
        let w = WireRequest::from_slice(list).expect("list");
        assert_eq!(w.id, 7);
        assert!(matches!(w.action, Request::List));

        let wf = br#"{"id":42,"action":"write_file","path":"/tmp/x","data":"YWJj","expected_mtime_ms":123}"#;
        let w = WireRequest::from_slice(wf).expect("write_file");
        assert_eq!(w.id, 42);
        assert!(matches!(
            w.action,
            Request::WriteFile { path, data, expected_mtime_ms: Some(123) }
            if path == "/tmp/x" && data == "YWJj"
        ));

        let err = WireRequest::from_slice(br#"{"id":1,"action":"no_such_action"}"#)
            .expect_err("unknown action");
        assert!(err.to_string().contains("unknown variant"), "{err}");
        assert!(WireRequest::from_slice(br#"{"action":"list"}"#).is_err());
    }

    #[test]
    fn read_file_wire_shape() {
        let v = serde_json::to_value(Request::ReadFile {
            path: "/tmp/a.png".into(),
            offset: 5,
            len: READ_CHUNK,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"action": "read_file", "path": "/tmp/a.png", "offset": 5, "len": 1 << 20})
        );
        let c = FileChunk::new(9, b"\x00\xffpng");
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            serde_json::json!({"size": 9, "data": "AP9wbmc="})
        );
        assert_eq!(c.bytes().unwrap(), b"\x00\xffpng");
    }

    #[test]
    fn list_files_and_stat_wire_shape() {
        let v = serde_json::to_value(Request::ListFiles {
            path: "/tmp".into(),
            offset: 10,
            limit: 200,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"action": "list_files", "path": "/tmp", "offset": 10, "limit": 200})
        );
        let s = serde_json::to_value(Request::StatFile {
            path: "/tmp/a.rs".into(),
        })
        .unwrap();
        assert_eq!(
            s,
            serde_json::json!({"action": "stat_file", "path": "/tmp/a.rs"})
        );
        let entry = FileEntry {
            name: "a.rs".into(),
            path: "/tmp/a.rs".into(),
            kind: FileKind::File,
            size: 123,
            mode: 0o100644,
            mtime_ms: 1_700_000_000_000,
            ext: "rs".into(),
            hidden: false,
            symlink_target: None,
            symlink_broken: None,
            symlink_is_dir: None,
        };
        let listing = FileListing {
            path: "/tmp".into(),
            parent: Some("/".into()),
            entries: vec![entry.clone()],
            total: 1,
            truncated: false,
        };
        let back: FileListing =
            serde_json::from_value(serde_json::to_value(&listing).unwrap()).unwrap();
        assert_eq!(back, listing);
        assert_eq!(format_mode(0o040755), "drwxr-xr-x");
        assert_eq!(format_mode(0o100644), "-rw-r--r--");
        assert_eq!(format_mode(0o120777), "lrwxrwxrwx");
        assert_eq!(format_mode(0o104755), "-rwsr-xr-x");
        assert_eq!(format_mode(0o041777), "drwxrwxrwt");
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MB");

        assert_eq!(
            serde_json::to_value(Request::WriteFile {
                path: "/tmp/a.rs".into(),
                data: "aGk=".into(),
                expected_mtime_ms: Some(1_700_000_000_000),
            })
            .unwrap(),
            serde_json::json!({
                "action": "write_file",
                "path": "/tmp/a.rs",
                "data": "aGk=",
                "expected_mtime_ms": 1_700_000_000_000_i64
            })
        );
        assert_eq!(
            serde_json::to_value(Request::WriteFile {
                path: "/tmp/a.rs".into(),
                data: "aGk=".into(),
                expected_mtime_ms: None,
            })
            .unwrap(),
            serde_json::json!({
                "action": "write_file",
                "path": "/tmp/a.rs",
                "data": "aGk="
            })
        );
        assert_eq!(
            serde_json::to_value(Request::CreateDir {
                path: "/tmp/new".into()
            })
            .unwrap(),
            serde_json::json!({"action": "create_dir", "path": "/tmp/new"})
        );
        assert_eq!(
            serde_json::to_value(Request::RenamePath {
                from: "/tmp/a".into(),
                to: "/tmp/b".into()
            })
            .unwrap(),
            serde_json::json!({"action": "rename_path", "from": "/tmp/a", "to": "/tmp/b"})
        );
        assert_eq!(
            serde_json::to_value(Request::DeletePath {
                path: "/tmp/b".into(),
                recursive: true
            })
            .unwrap(),
            serde_json::json!({"action": "delete_path", "path": "/tmp/b", "recursive": true})
        );
    }

    #[test]
    fn attach_size_wire_shape() {
        let ev = AttachEvent::Size {
            cols: 120,
            rows: 40,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(json, r#"{"type":"size","cols":120,"rows":40}"#);
        assert!(matches!(
            serde_json::from_str(&json).unwrap(),
            AttachEvent::Size {
                cols: 120,
                rows: 40
            }
        ));
    }

    #[test]
    fn write_frame_survives_partial_writes() {
        let payload: Vec<u8> = (0..=255).collect();
        let mut whole = Vec::new();
        write_frame(&mut whole, &payload, true).unwrap();
        let mut t = Trickle(Vec::new());
        write_frame(&mut t, &payload, true).unwrap();
        assert_eq!(t.0, whole);
        let (binary, back) = read_frame(&mut std::io::Cursor::new(t.0)).unwrap();
        assert!(binary);
        assert_eq!(back, payload);
    }

    /// Records the slices of each vectored write; a plain `write` is a test failure.
    struct Slices(Vec<usize>);

    impl Write for Slices {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            panic!("write_frame must not glue the frame into one buffer");
        }
        fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> std::io::Result<usize> {
            self.0.push(bufs.len());
            Ok(bufs.iter().map(|b| b.len()).sum())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Header and payload go out as two slices of one writev, without a copied frame.
    #[test]
    fn write_frame_sends_header_and_payload_in_one_writev() {
        let mut w = Slices(Vec::new());
        write_frame(&mut w, b"payload", false).unwrap();
        assert_eq!(w.0, [2]);
    }

    #[test]
    fn project_create_and_list_dirs_wire_shape() {
        let req = Request::ProjectCreate {
            parent: "/home/mike/projects".into(),
            name: "billing".into(),
            desc: "API".into(),
            init_git: true,
        };
        let v: serde_json::Value = serde_json::to_value(&req).unwrap();
        assert_eq!(v["action"], "project_create");
        assert_eq!(v["parent"], "/home/mike/projects");
        assert_eq!(v["name"], "billing");
        assert_eq!(v["desc"], "API");
        assert_eq!(v["init_git"], true);
        let back: Request = serde_json::from_value(v).unwrap();
        assert!(matches!(
            back,
            Request::ProjectCreate { init_git: true, .. }
        ));

        let list = Request::ListDirs {
            path: "~/projects".into(),
        };
        let lv: serde_json::Value = serde_json::to_value(&list).unwrap();
        assert_eq!(lv["action"], "list_dirs");
        assert_eq!(lv["path"], "~/projects");
        let listing = DirListing {
            path: "/home/mike/projects".into(),
            parent: Some("/home/mike".into()),
            dirs: vec!["alpha".into(), "beta".into()],
            project_dirs: vec!["alpha".into()],
        };
        let raw = serde_json::to_string(&listing).unwrap();
        let parsed: DirListing = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed, listing);
    }

    #[test]
    fn handoff_verdict_wire_shape_and_capability() {
        assert!(cap::ALL.contains(&cap::HANDOFF_VERDICT));

        let plain = Request::Handoff {
            name: "s1".into(),
            blocked: None,
            verdict: None,
        };
        let v = serde_json::to_value(&plain).unwrap();
        assert_eq!(v, serde_json::json!({"action": "handoff", "name": "s1"}));
        assert!(v.get("verdict").is_none());

        let legacy: Request =
            serde_json::from_value(serde_json::json!({"action": "handoff", "name": "s1"})).unwrap();
        assert!(matches!(legacy, Request::Handoff { verdict: None, .. }));

        let rej = Request::Handoff {
            name: "s1".into(),
            blocked: None,
            verdict: Some(HandoffVerdict {
                ok: false,
                findings: vec!["bug at x.rs:4".into()],
                deliverables: Vec::new(),
            }),
        };
        let rv = serde_json::to_value(&rej).unwrap();
        assert_eq!(
            rv,
            serde_json::json!({
                "action": "handoff",
                "name": "s1",
                "verdict": {"ok": false, "findings": ["bug at x.rs:4"]}
            })
        );
        assert!(rv["verdict"].get("deliverables").is_none());
        let back: Request = serde_json::from_value(rv).unwrap();
        assert!(matches!(
            back,
            Request::Handoff {
                verdict: Some(HandoffVerdict { ok: false, ref findings, ref deliverables }),
                ..
            } if findings == &["bug at x.rs:4"] && deliverables.is_empty()
        ));

        let with_deliv = Request::Handoff {
            name: "s1".into(),
            blocked: None,
            verdict: Some(HandoffVerdict {
                ok: true,
                findings: Vec::new(),
                deliverables: vec![HandoffDeliverable {
                    kind: "report".into(),
                    label: "Audit summary".into(),
                    path: Some("docs/audit.md".into()),
                    summary: Some("All checks green".into()),
                    sha256: Some("a".repeat(64)),
                }],
            }),
        };
        let dv = serde_json::to_value(&with_deliv).unwrap();
        assert_eq!(
            dv["verdict"]["deliverables"][0]["kind"],
            serde_json::json!("report")
        );
        let dback: Request = serde_json::from_value(dv).unwrap();
        assert!(matches!(
            dback,
            Request::Handoff {
                ref name,
                blocked: None,
                verdict: Some(HandoffVerdict { ok: true, ref findings, ref deliverables }),
            } if name == "s1" && findings.is_empty() && deliverables == &[HandoffDeliverable {
                kind: "report".into(),
                label: "Audit summary".into(),
                path: Some("docs/audit.md".into()),
                summary: Some("All checks green".into()),
                sha256: Some("a".repeat(64)),
            }]
        ));

        let legacy_verdict: HandoffVerdict =
            serde_json::from_value(serde_json::json!({"ok": true})).unwrap();
        assert!(legacy_verdict.deliverables.is_empty());
    }

    #[test]
    fn run_start_ticket_and_run_link_wire_shape() {
        assert!(cap::ALL.contains(&cap::RUN_LINK));

        let plain = Request::RunStart {
            workdir: "/p".into(),
            pipeline: "issue".into(),
            task: "t".into(),
            trust: false,
            headless: false,
            ticket: String::new(),
        };
        let pv = serde_json::to_value(&plain).unwrap();
        assert!(pv.get("ticket").is_none());

        let legacy: Request = serde_json::from_value(serde_json::json!({
            "action": "run_start",
            "workdir": "/p",
            "pipeline": "issue",
            "task": "t",
        }))
        .unwrap();
        assert!(matches!(legacy, Request::RunStart { ref ticket, .. } if ticket.is_empty()));

        let with_ticket = Request::RunStart {
            workdir: "/p".into(),
            pipeline: "issue".into(),
            task: "t".into(),
            trust: true,
            headless: true,
            ticket: "https://github.com/o/r/issues/42".into(),
        };
        let tv = serde_json::to_value(&with_ticket).unwrap();
        assert_eq!(tv["ticket"], "https://github.com/o/r/issues/42");
        let back: Request = serde_json::from_value(tv).unwrap();
        assert!(matches!(
            back,
            Request::RunStart { ref ticket, .. } if ticket == "https://github.com/o/r/issues/42"
        ));

        let link = Request::RunLink {
            name: "s1".into(),
            key: "pr".into(),
            value: "https://github.com/o/r/pull/99".into(),
        };
        let lv = serde_json::to_value(&link).unwrap();
        assert_eq!(
            lv,
            serde_json::json!({
                "action": "run_link",
                "name": "s1",
                "key": "pr",
                "value": "https://github.com/o/r/pull/99",
            })
        );
        let back: Request = serde_json::from_value(lv).unwrap();
        assert!(matches!(
            back,
            Request::RunLink { ref name, ref key, ref value }
                if name == "s1" && key == "pr" && value == "https://github.com/o/r/pull/99"
        ));
    }
}
