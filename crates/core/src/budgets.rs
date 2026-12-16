//! Resource budgets (4.5.2): size parsing, mode detection, launch wrapper.

use crate::profiles::Budgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetMode {
    /// `systemd-run --user --scope` is available — full cgroup budgets.
    Cgroup,
    /// Fallback: prlimit (pids only).
    Prlimit,
    /// Nothing available — no limits applied (session tracking by sid remains).
    None,
}

pub fn detect_mode() -> BudgetMode {
    static MODE: std::sync::OnceLock<BudgetMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        // cgroup: memory+pids controllers available in our view and systemd-run present
        let ctl = std::fs::read_to_string("/sys/fs/cgroup/cgroup.controllers").unwrap_or_default();
        let has_memory = ctl.split_whitespace().any(|c| c == "memory");
        let has_pids = ctl.split_whitespace().any(|c| c == "pids");
        let systemd_run = which("systemd-run");
        if has_memory && has_pids && systemd_run {
            return BudgetMode::Cgroup;
        }
        if which("prlimit") {
            return BudgetMode::Prlimit;
        }
        BudgetMode::None
    })
}

pub fn mode_str() -> &'static str {
    match detect_mode() {
        BudgetMode::Cgroup => "cgroup",
        BudgetMode::Prlimit => "prlimit",
        BudgetMode::None => "none",
    }
}

fn which(bin: &str) -> bool {
    std::env::var("PATH")
        .map(|p| {
            p.split(':')
                .any(|dir| std::path::Path::new(dir).join(bin).is_file())
        })
        .unwrap_or(false)
}

/// "2G" | "512M" | "1024K" | "none" -> bytes (None = unlimited).
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_uppercase();
    if s == "NONE" || s.is_empty() {
        return None;
    }
    let (num, mult) = if let Some(n) = s.strip_suffix('G') {
        (n, 1024u64 * 1024 * 1024)
    } else if let Some(n) = s.strip_suffix('M') {
        (n, 1024 * 1024)
    } else if let Some(n) = s.strip_suffix('K') {
        (n, 1024)
    } else {
        (s.as_str(), 1)
    };
    num.trim().parse::<u64>().ok()?.checked_mul(mult)
}

/// Command-line wrapper for budget enforcement (for `sh -c`).
pub fn wrap_command(cmd: &str, budgets: &Budgets) -> String {
    match detect_mode() {
        BudgetMode::Cgroup => {
            let mut props: Vec<String> = Vec::new();
            if let Some(mem) = budgets.memory_max.as_deref().and_then(parse_size) {
                props.push(format!("-p MemoryMax={mem}"));
                let high = budgets
                    .memory_high
                    .as_deref()
                    .and_then(parse_size)
                    .unwrap_or((mem as f64 * 0.8) as u64);
                props.push(format!("-p MemoryHigh={high}"));
            }
            if let Some(pids) = budgets.pids_max {
                props.push(format!("-p PIDsMax={pids}"));
            }
            // scope even without limits: own cgroup gives accurate session resource accounting
            format!(
                "systemd-run --user --scope -q {} sh -c {}",
                props.join(" "),
                shell_quote(cmd)
            )
        }
        BudgetMode::Prlimit => {
            if let Some(pids) = budgets.pids_max {
                format!("prlimit --nproc={pids}:{pids} sh -c {}", shell_quote(cmd))
            } else {
                cmd.to_string()
            }
        }
        BudgetMode::None => cmd.to_string(),
    }
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_sizes() {
        assert_eq!(parse_size("none"), None);
        assert_eq!(parse_size("2G"), Some(2 * 1024 * 1024 * 1024));
        assert_eq!(parse_size("512M"), Some(512 * 1024 * 1024));
        assert_eq!(parse_size("1024K"), Some(1024 * 1024));
        assert_eq!(parse_size("123"), Some(123));
        assert_eq!(parse_size("99999999999G"), None);
    }

    #[test]
    fn wrap_none() {
        let b = Budgets::default();
        let cmd = wrap_command("echo hi", &b);
        if mode_str() == "cgroup" {
            assert_eq!(cmd, "systemd-run --user --scope -q  sh -c 'echo hi'");
        } else {
            assert_eq!(cmd, "echo hi");
        }
    }

    #[test]
    fn wrap_prlimit_pids() {
        let b = Budgets {
            memory_max: None,
            memory_high: None,
            pids_max: Some(64),
        };
        let cmd = wrap_command("echo hi", &b);
        if mode_str() == "prlimit" {
            assert!(cmd.starts_with("prlimit"));
        }
    }

    #[test]
    fn wrap_cgroup_memory() {
        let b = Budgets {
            memory_max: Some("1G".into()),
            memory_high: None,
            pids_max: Some(100),
        };
        let cmd = wrap_command("echo hi", &b);
        match mode_str() {
            "cgroup" => {
                assert!(cmd.contains("systemd-run"));
                assert!(cmd.contains("MemoryMax="));
            }
            "prlimit" => assert!(cmd.starts_with("prlimit")),
            // no limits available (macOS): the command runs as is
            _ => assert_eq!(cmd, "echo hi"),
        }
    }
}
