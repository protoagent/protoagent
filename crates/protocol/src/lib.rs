//! protoagent-protocol — wire-протокол v2 (фрейминг + типы).
//!
//! Фрейм: `[u32 LE len][u8 flags][payload]`; flags bit0 = binary payload
//! (сырые данные PTY), иначе payload — JSON. Управляющие сообщения — JSON.

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
pub mod client;

pub const PROTO_VERSION: u16 = 2;

pub const FLAG_BINARY: u8 = 0b0000_0001;
pub const MAX_FRAME: u32 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub proto: u16,
    pub client: String,
    #[serde(default)]
    pub auth: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelloAck {
    pub proto: u16,
    pub server: String,
}

/// Session lifecycle state. Same strings on the wire as before ("running", …); a value from a
/// newer daemon that this build does not know reads as `Stopped` instead of failing the list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Failed,
    Restarting,
    #[default]
    #[serde(other)]
    Stopped,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Stopped => "stopped",
            Status::Failed => "failed",
            Status::Restarting => "restarting",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub name: String,
    pub cmd: String,
    pub workdir: String,
    pub status: Status,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub pid: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub started_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub finished_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_id: Option<String>,
    /// Session id агента (claude/opencode) — для resume после рестарта демона.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent_session_id: String,
    /// memory_max профиля при запуске ("" = без лимита, режим наблюдения).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mem_limit: String,
    /// Живые метрики дерева процессов сессии (только в ответе list).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub rss_kb: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub peak_kb: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pids: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub out_bytes: u64,
    /// CPU (user+sys) дерева процессов за текущий запуск, мс.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cpu_ms: u64,
    /// загрузка CPU за последнюю секунду, % одного ядра
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cpu_pct: u64,
    /// диск за текущий запуск, байты
    #[serde(default, skip_serializing_if = "is_zero")]
    pub disk_read: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub disk_write: u64,
    /// tmpfs (/tmp, /dev/shm) на счету cgroup сессии, КБ — входит в rss_kb
    #[serde(default, skip_serializing_if = "is_zero")]
    pub shmem_kb: u64,
    /// cgroup, по которой мерится сессия ("" — по session id процессов)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub scope: String,
    /// временная папка агента и её размер (байты)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tmp_dir: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub tmp_bytes: u64,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Health {
    pub pid: i32,
    pub budget_mode: String,
    pub sessions: usize,
    pub zombies: usize,
    pub daemon_rss_kb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    List,
    Health,
    Create {
        name: String,
        profile: String,
        workdir: String,
        #[serde(default)]
        env: std::collections::BTreeMap<String, String>,
    },
    Ensure {
        name: String,
        profile: String,
        workdir: String,
        session_id: Option<String>,
        #[serde(default)]
        env: std::collections::BTreeMap<String, String>,
        /// создать сессию форком чужого разговора (шаблон `fork` профиля)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fork_from: Option<String>,
    },
    Stop {
        name: String,
    },
    Artifacts {
        name: String,
    },
    Signal {
        name: String,
        sig: i32,
    },
    Restart {
        name: String,
        #[serde(default)]
        profile: Option<String>,
    },
    Delete {
        name: String,
    },
    Input {
        name: String,
        data: Vec<u8>,
    },
    Resize {
        name: String,
        cols: u16,
        rows: u16,
    },
    /// Assignments: the daemon is their only writer, clients only read the files.
    /// Each returns the assignment as written.
    AssignmentNew {
        workdir: String,
        spec: NewAssignment,
        /// start the session right away (and record what the daemon reports)
        #[serde(default)]
        start: bool,
        /// start it as a fork of this agent conversation (profile `fork` template)
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fork_from: Option<String>,
    },
    /// Starts (or reuses) the session; records the agent session id, opened time, running.
    AssignmentOpen {
        workdir: String,
        key: String,
    },
    AssignmentUpdate {
        workdir: String,
        key: String,
        patch: AssignmentPatch,
    },
    /// The daemon session, its logs and the assignment with all its data.
    AssignmentDelete {
        workdir: String,
        key: String,
    },
    /// Turns the connection into a stream of `SessionsUpdate` frames: the full session list
    /// right away and again whenever it changes — clients stop polling `List`.
    Watch,
    Attach {
        name: String,
        /// cursor of the previous connection (log offset); 0 = from the tail
        #[serde(default)]
        after_off: u64,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Response {
    #[serde(default)]
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Machine-readable kind of `error` (`ERR_NOT_FOUND`); clients must not parse the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// What a client decides about a new assignment; id, times and status are the daemon's.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewAssignment {
    pub name: String,
    /// name taken: add " (2)", " (3)"… instead of failing
    #[serde(default)]
    pub unique_name: bool,
    pub agent: String,
    #[serde(default)]
    pub agent_session_id: String,
    #[serde(default)]
    pub adhoc: bool,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub prompt: String,
}

/// Fields of an assignment a client may change; `None` keeps the current value.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AssignmentPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adhoc: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
}

/// A frame on a `Watch` connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionsUpdate {
    pub sessions: Vec<SessionInfo>,
}

/// `Response::code`: the named session does not exist (deleted from the CLI or another window).
pub const ERR_NOT_FOUND: &str = "not_found";

/// An error the daemon answered with; `code` tells kinds apart without reading the message.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct DaemonError {
    pub code: Option<String>,
    pub message: String,
}

impl DaemonError {
    pub fn from_response(resp: Response, fallback: &str) -> Self {
        Self {
            code: resp.code,
            message: resp.error.unwrap_or_else(|| fallback.into()),
        }
    }
}

/// The daemon said the session does not exist.
pub fn is_not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DaemonError>()
        .is_some_and(|d| d.code.as_deref() == Some(ERR_NOT_FOUND))
}

/// События на attach-соединении (JSON-фреймы).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AttachEvent {
    Status {
        status: String,
        exit_code: i32,
    },
    /// Конец хвоста истории; offset — позиция в логе для cursor-реконнекта.
    TailEnd {
        #[serde(default)]
        offset: u64,
    },
    /// Cursor протух: дальше идёт полный хвост, клиенту надо сбросить экран.
    Gap {
        dropped: u64,
    },
}

// ---------- фрейминг ----------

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

pub fn write_frame<W: Write>(w: &mut W, payload: &[u8], binary: bool) -> Result<(), FrameError> {
    let len = payload.len() as u32;
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    let flags = if binary { FLAG_BINARY } else { 0 };
    // one write per frame: header and payload in separate writes were three syscalls
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.push(flags);
    frame.extend_from_slice(payload);
    w.write_all(&frame)?;
    w.flush()?;
    Ok(())
}

pub fn read_frame<R: Read>(r: &mut R) -> Result<(bool, Vec<u8>), FrameError> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)?;
    let len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(len));
    }
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload)?;
    Ok((hdr[4] & FLAG_BINARY != 0, payload))
}

pub fn write_json<W: Write, T: Serialize>(w: &mut W, value: &T) -> Result<(), FrameError> {
    let payload = serde_json::to_vec(value)?;
    write_frame(w, &payload, false)
}

pub fn read_json<R: Read, T: for<'de> Deserialize<'de>>(r: &mut R) -> Result<T, FrameError> {
    let (_bin, payload) = read_frame(r)?;
    Ok(serde_json::from_slice(&payload)?)
}

/// Формат запроса на проводе: {id, ...action}.
#[derive(Debug, Deserialize)]
pub struct WireRequest {
    pub id: u64,
    #[serde(flatten)]
    pub action: Request,
}

// ---------- окружение ----------

/// Маркеры *чужой* сессии агента в окружении: если демон запустили изнутри
/// Claude Code (или opencode), агенты унаследовали бы их и считали себя её
/// дочерними — Claude тогда выключает сохранение истории («Transcript saving
/// is off — inherited CLAUDE_CODE_CHILD_SESSION»). Пользовательская
/// конфигурация (CLAUDE_CONFIG_DIR, ANTHROPIC_*, CLAUDE_CODE_USE_* …) не трогается.
pub fn is_foreign_session_var(name: &str) -> bool {
    matches!(
        name,
        "CLAUDECODE" | "AI_AGENT" | "CLAUDE_PID" | "CLAUDE_EFFORT" | "OPENCODE" | "OPENCODE_PID"
    ) || (name.starts_with("CLAUDE_CODE_")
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

/// Имена таких переменных в текущем окружении.
pub fn foreign_session_vars() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| is_foreign_session_var(k))
        .collect()
}

// ---------- вспомогательное ----------

pub fn now_rfc3339() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    // Лёгкий RFC3339 без внешних крейтов: секунды → ISO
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
