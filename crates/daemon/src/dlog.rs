//! Lightweight structured stderr logger for `protoagent-daemon`.
//!
//! Formats lines as `[<rfc3339> <LEVEL> <target>] <message>`.
//! Controlled by `PROTOAGENT_LOG` (`error` | `warn` | `info` | `debug`; default `info`).

use std::fmt;
use std::sync::OnceLock;

/// Log severity ordered from highest (`Error`) to lowest (`Debug`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error = 0,
    Warn = 1,
    Info = 2,
    Debug = 3,
}

impl Level {
    /// Parses a level name (case-insensitive), returning `None` for unknown values.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "error" | "err" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" | "trace" => Some(Self::Debug),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }
}

fn max_level() -> Level {
    static MAX: OnceLock<Level> = OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("PROTOAGENT_LOG")
            .ok()
            .and_then(|v| Level::parse(&v))
            .unwrap_or(Level::Info)
    })
}

/// Formats one structured log line without printing it.
pub fn format_line(ts: &str, level: Level, target: &str, args: fmt::Arguments<'_>) -> String {
    format!("[{ts} {} {target}] {args}", level.as_str())
}

/// Emits a structured log line to stderr if `level` passes `PROTOAGENT_LOG`.
pub fn emit(level: Level, target: &str, args: fmt::Arguments<'_>) {
    if level <= max_level() {
        let ts = protoagent_protocol::now_rfc3339();
        eprintln!("{}", format_line(&ts, level, target, args));
    }
}

#[allow(unused_macros)]
macro_rules! derror {
    ($target:expr, $($arg:tt)+) => {
        $crate::dlog::emit($crate::dlog::Level::Error, $target, format_args!($($arg)+))
    };
}

macro_rules! dwarn {
    ($target:expr, $($arg:tt)+) => {
        $crate::dlog::emit($crate::dlog::Level::Warn, $target, format_args!($($arg)+))
    };
}

macro_rules! dinfo {
    ($target:expr, $($arg:tt)+) => {
        $crate::dlog::emit($crate::dlog::Level::Info, $target, format_args!($($arg)+))
    };
}

macro_rules! ddebug {
    ($target:expr, $($arg:tt)+) => {
        $crate::dlog::emit($crate::dlog::Level::Debug, $target, format_args!($($arg)+))
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_parse_and_ordering() {
        assert_eq!(Level::parse("ERROR"), Some(Level::Error));
        assert_eq!(Level::parse("warn"), Some(Level::Warn));
        assert_eq!(Level::parse("Info"), Some(Level::Info));
        assert_eq!(Level::parse("debug"), Some(Level::Debug));
        assert_eq!(Level::parse("unknown"), None);
        assert!(
            Level::Error < Level::Warn && Level::Warn < Level::Info && Level::Info < Level::Debug
        );
    }

    #[test]
    fn format_line_includes_timestamp_level_and_target() {
        let line = format_line(
            "2026-11-28T12:00:00Z",
            Level::Warn,
            "engine",
            format_args!("run {}: kept worktree", "r-1"),
        );
        assert_eq!(
            line,
            "[2026-11-28T12:00:00Z WARN engine] run r-1: kept worktree"
        );
    }
}
