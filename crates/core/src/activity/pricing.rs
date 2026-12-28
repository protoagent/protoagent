//! Per-model token pricing table for estimating USD spend when an agent transcript reports
//! tokens without a dollar total (`agy`, `codex`). Built-in rates can be overridden with
//! `<home>/pricing.toml`; a missing or malformed override falls back to built-in rates.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// USD price per 1 million tokens for one model family.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelRate {
    pub input_per_m: f64,
    #[serde(default)]
    pub cache_read_per_m: f64,
    pub output_per_m: f64,
}

impl ModelRate {
    /// Estimates USD cost for the given uncached input, cache-read input, and output token counts.
    pub fn estimate_usd(&self, input: u64, cache_read: u64, output: u64) -> f64 {
        let m = 1_000_000.0;
        let cost = (input as f64 * self.input_per_m
            + cache_read as f64 * self.cache_read_per_m
            + output as f64 * self.output_per_m)
            / m;
        if cost.is_finite() && cost >= 0.0 {
            cost
        } else {
            0.0
        }
    }
}

/// Built-in fallback rates (longest prefix match on lowercased model name).
const BUILTIN_RATES: &[(&str, ModelRate)] = &[
    // Gemini / Agy models
    (
        "gemini-2.5-pro",
        ModelRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.31,
            output_per_m: 10.0,
        },
    ),
    (
        "gemini-2.5-flash",
        ModelRate {
            input_per_m: 0.30,
            cache_read_per_m: 0.075,
            output_per_m: 2.50,
        },
    ),
    (
        "gemini-4-neon",
        ModelRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.31,
            output_per_m: 10.0,
        },
    ),
    (
        "gemini-pro",
        ModelRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.31,
            output_per_m: 10.0,
        },
    ),
    (
        "gemini-flash",
        ModelRate {
            input_per_m: 0.30,
            cache_read_per_m: 0.075,
            output_per_m: 2.50,
        },
    ),
    // OpenAI / Codex models
    (
        "gpt-5-mini",
        ModelRate {
            input_per_m: 0.25,
            cache_read_per_m: 0.025,
            output_per_m: 2.0,
        },
    ),
    (
        "gpt-5-codex",
        ModelRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.125,
            output_per_m: 10.0,
        },
    ),
    (
        "gpt-5",
        ModelRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.125,
            output_per_m: 10.0,
        },
    ),
    (
        "o4-mini",
        ModelRate {
            input_per_m: 1.10,
            cache_read_per_m: 0.275,
            output_per_m: 4.40,
        },
    ),
    (
        "o3",
        ModelRate {
            input_per_m: 2.0,
            cache_read_per_m: 0.50,
            output_per_m: 8.0,
        },
    ),
    (
        "codex",
        ModelRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.125,
            output_per_m: 10.0,
        },
    ),
];

/// Pricing table combining built-in rates with optional user overrides from `pricing.toml`.
#[derive(Debug, Clone, Default)]
pub struct PricingTable {
    overrides: BTreeMap<String, ModelRate>,
}

#[derive(Debug, Deserialize)]
struct PricingFile {
    #[serde(default)]
    models: BTreeMap<String, ModelRate>,
}

impl PricingTable {
    /// Parses a TOML override string into a table. Returns an error on malformed TOML.
    pub fn from_toml(raw: &str) -> anyhow::Result<Self> {
        let parsed: PricingFile = toml::from_str(raw)?;
        let overrides = parsed
            .models
            .into_iter()
            .filter(|(_, r)| {
                r.input_per_m.is_finite()
                    && r.cache_read_per_m.is_finite()
                    && r.output_per_m.is_finite()
                    && r.input_per_m >= 0.0
                    && r.cache_read_per_m >= 0.0
                    && r.output_per_m >= 0.0
            })
            .map(|(k, v)| (k.to_ascii_lowercase(), v))
            .collect();
        Ok(Self { overrides })
    }

    /// Loads `<home>/pricing.toml` if present. On read or parse failure, falls back to built-in
    /// rates and returns a warning message instead of failing.
    pub fn load(home: &Path) -> (Self, Option<String>) {
        let path = home.join("pricing.toml");
        let raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (Self::default(), None);
            }
            Err(e) => {
                return (
                    Self::default(),
                    Some(format!(
                        "read {}: {e}; using built-in pricing",
                        path.display()
                    )),
                );
            }
        };
        match Self::from_toml(&raw) {
            Ok(table) => (table, None),
            Err(e) => (
                Self::default(),
                Some(format!(
                    "parse {}: {e}; using built-in pricing",
                    path.display()
                )),
            ),
        }
    }

    /// Looks up the best matching rate for `model` (checks overrides first, then built-ins).
    pub fn rate_for(&self, model: &str) -> Option<ModelRate> {
        let lower = model.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        if let Some((_, rate)) = self
            .overrides
            .iter()
            .filter(|(k, _)| lower.starts_with(k.as_str()) || lower.contains(k.as_str()))
            .max_by_key(|(k, _)| k.len())
        {
            return Some(*rate);
        }
        BUILTIN_RATES
            .iter()
            .filter(|(k, _)| lower.starts_with(k) || lower.contains(k))
            .max_by_key(|(k, _)| k.len())
            .map(|(_, rate)| *rate)
    }

    /// Estimates USD cost for `model` using this table; returns `0.0` for unknown models.
    pub fn estimate_usd(&self, model: &str, input: u64, cache_read: u64, output: u64) -> f64 {
        self.rate_for(model)
            .map_or(0.0, |r| r.estimate_usd(input, cache_read, output))
    }
}

/// Estimates USD cost using the built-in pricing table; returns `0.0` for unknown models.
pub fn estimate_usd(model: &str, input: u64, cache_read: u64, output: u64) -> f64 {
    PricingTable::default().estimate_usd(model, input, cache_read, output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_lookup_and_unknown_model() {
        let cost = estimate_usd("gemini-4-neon-medium", 1_000_000, 1_000_000, 500_000);
        assert!((cost - (1.25 + 0.31 + 5.0)).abs() < 1e-9, "got {cost}");

        let codex = estimate_usd("gpt-5-codex", 1_000_000, 0, 1_000_000);
        assert!((codex - 11.25).abs() < 1e-9, "got {codex}");

        assert_eq!(
            estimate_usd("completely-unknown-model", 1000, 500, 200),
            0.0
        );
        assert_eq!(estimate_usd("", 1000, 500, 200), 0.0);
    }

    #[test]
    fn override_toml_replaces_builtin_rate() {
        let raw = r#"
[models.gemini-4-neon]
input_per_m = 2.0
cache_read_per_m = 0.5
output_per_m = 8.0

[models.custom-local]
input_per_m = 0.0
output_per_m = 0.0
"#;
        let table = PricingTable::from_toml(raw).expect("parse pricing");
        let cost = table.estimate_usd("gemini-4-neon-high", 1_000_000, 1_000_000, 1_000_000);
        assert!((cost - 10.5).abs() < 1e-9, "got {cost}");
        assert_eq!(table.estimate_usd("custom-local", 500_000, 0, 500_000), 0.0);
    }

    #[test]
    fn malformed_override_file_falls_back_with_warning() {
        let dir = std::env::temp_dir().join(format!("pa-pricing-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("pricing.toml"), "[models\nbroken = ").expect("write");
        let (table, warn) = PricingTable::load(&dir);
        assert!(warn.is_some(), "expected warning for malformed TOML");
        assert!(table.estimate_usd("gpt-5-codex", 1_000_000, 0, 0) > 0.0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
