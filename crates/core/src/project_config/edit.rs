//! Write-only `.env.proto` integration secret management.

use super::{IntegrationStatus, SecretKeyStatus, MAX_SECRET_KEY_LEN};
use anyhow::{bail, Context, Result};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Serializes read-modify-write updates to `.env.proto`.
static ENV_WRITE: Mutex<()> = Mutex::new(());

struct BuiltinIntegration {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    keys: &'static [(&'static str, &'static str, bool)],
}

const BUILTIN_INTEGRATIONS: &[BuiltinIntegration] = &[BuiltinIntegration {
    id: "linear",
    name: "Linear",
    description: "Issue status cards and links in the session inspector",
    keys: &[(crate::linear::KEY_VAR, "API key", true)],
}];

/// Reads `<workdir>/.env.proto` and returns integration statuses containing only key names and
/// `configured: bool` flags (never secret values).
pub fn scan_integrations(workdir: &Path) -> Vec<IntegrationStatus> {
    let env_path = workdir.join(crate::linear::ENV_FILE);
    let configured_keys = std::fs::read_to_string(env_path)
        .map(|txt| parse_env_keys(&txt))
        .unwrap_or_default();
    build_integration_statuses(&configured_keys)
}

/// Atomically sets (`Some(val)`) or clears (`None`) a single key in `<workdir>/.env.proto` with
/// mode `0o600`, preserving comments and unrelated keys. Returns the updated integration statuses
/// without ever returning or logging the secret value.
pub fn set_project_secret(
    workdir: &Path,
    key: &str,
    value: Option<&str>,
) -> Result<Vec<IntegrationStatus>> {
    validate_secret_key(key)?;
    if let Some(val) = value {
        if val.is_empty() {
            bail!("secret value cannot be empty; pass null to clear");
        }
        if val.contains(['\n', '\r', '\0']) {
            bail!("secret value cannot contain newlines or NUL bytes");
        }
    }

    let _guard = ENV_WRITE.lock().unwrap();
    let path = workdir.join(crate::linear::ENV_FILE);
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };

    let updated = update_env_text(&existing, key, value);
    write_private_atomic(&path, updated.as_bytes())?;
    Ok(build_integration_statuses(&parse_env_keys(&updated)))
}

// ── Integrations & `.env.proto` ──

fn validate_secret_key(key: &str) -> Result<()> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SECRET_KEY_LEN {
        bail!("invalid secret key name");
    }
    let first_ok = bytes[0].is_ascii_uppercase() || bytes[0] == b'_';
    let rest_ok = bytes[1..]
        .iter()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_');
    if !first_ok || !rest_ok {
        bail!("invalid secret key name `{key}`: expected [A-Z_][A-Z0-9_]*");
    }
    Ok(())
}

fn parse_env_keys(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        let unquoted = val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(val);
        if !key.is_empty() && !unquoted.is_empty() {
            out.insert(key.to_string());
        }
    }
    out
}

fn build_integration_statuses(configured_keys: &BTreeSet<String>) -> Vec<IntegrationStatus> {
    let mut known: BTreeSet<&str> = BTreeSet::new();
    let mut out = Vec::new();
    for spec in BUILTIN_INTEGRATIONS {
        let mut keys = Vec::with_capacity(spec.keys.len());
        let mut all_required_set = true;
        for &(key, label, required) in spec.keys {
            known.insert(key);
            let is_set = configured_keys.contains(key);
            if required && !is_set {
                all_required_set = false;
            }
            keys.push(SecretKeyStatus {
                key: key.to_string(),
                label: label.to_string(),
                configured: is_set,
                required,
            });
        }
        out.push(IntegrationStatus {
            id: spec.id.to_string(),
            name: spec.name.to_string(),
            description: spec.description.to_string(),
            configured: all_required_set,
            keys,
            builtin: true,
        });
    }

    let custom_keys: Vec<SecretKeyStatus> = configured_keys
        .iter()
        .filter(|k| !known.contains(k.as_str()))
        .map(|k| SecretKeyStatus {
            key: k.clone(),
            label: k.clone(),
            configured: true,
            required: false,
        })
        .collect();
    if !custom_keys.is_empty() {
        out.push(IntegrationStatus {
            id: "custom".into(),
            name: "Custom keys".into(),
            description: "Additional keys stored in .env.proto".into(),
            configured: true,
            keys: custom_keys,
            builtin: false,
        });
    }
    out
}

fn line_matches_key(line: &str, key: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let body = trimmed.strip_prefix("export ").unwrap_or(trimmed);
    body.split_once('=').is_some_and(|(k, _)| k.trim() == key)
}

fn format_env_value(value: &str) -> String {
    let needs_quote = value
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '#' | '$' | '\'' | '"' | '\\'));
    if !needs_quote {
        return value.to_string();
    }
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn update_env_text(existing: &str, key: &str, value: Option<&str>) -> String {
    let formatted = value.map(|v| format!("{key}={}", format_env_value(v)));
    let mut lines: Vec<String> = Vec::new();
    let mut replaced = false;

    for raw_line in existing.lines() {
        if line_matches_key(raw_line, key) {
            if let Some(ref replacement) = formatted {
                if !replaced {
                    lines.push(replacement.clone());
                    replaced = true;
                }
            }
            continue;
        }
        lines.push(raw_line.to_string());
    }

    if let Some(replacement) = formatted {
        if !replaced {
            lines.push(replacement);
        }
    }

    if lines.is_empty() {
        String::new()
    } else {
        let mut out = lines.join("\n");
        out.push('\n');
        out
    }
}

fn write_private_atomic(path: &Path, data: &[u8]) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}.{seq}", std::process::id()));
    let tmp = PathBuf::from(tmp);

    let res = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}
