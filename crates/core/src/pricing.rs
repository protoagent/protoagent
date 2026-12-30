//! Prompt-cache and cost econometrics for canonical [`TokenUsage`] across headless agents.
//!
//! Pure synchronous module (zero `tokio`, zero locks, zero threads) providing built-in model
//! rates with optional `~/.protoagent/pricing.toml` overrides, inclusive-input normalization for
//! OpenAI/Codex and Gemini drivers, and scope-aware aggregation honoring [`UsageScope`].

use protoagent_protocol::events::{TokenUsage, UsageScope};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// USD price per 1 million tokens for one model family.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PricingRate {
    pub input_per_m: f64,
    #[serde(default)]
    pub cache_read_per_m: f64,
    #[serde(default)]
    pub cache_write_per_m: f64,
    pub output_per_m: f64,
}

impl PricingRate {
    fn is_valid(&self) -> bool {
        self.input_per_m.is_finite()
            && self.cache_read_per_m.is_finite()
            && self.cache_write_per_m.is_finite()
            && self.output_per_m.is_finite()
            && self.input_per_m >= 0.0
            && self.cache_read_per_m >= 0.0
            && self.cache_write_per_m >= 0.0
            && self.output_per_m >= 0.0
    }

    /// Estimates USD cost for one [`TokenUsage`] snapshot.
    pub fn estimate_usd(&self, usage: &TokenUsage) -> f64 {
        let m = 1_000_000.0;
        let cost = (usage.uncached_input_tokens as f64 * self.input_per_m
            + usage.cache_read_tokens as f64 * self.cache_read_per_m
            + usage.cache_write_tokens as f64 * self.cache_write_per_m
            + usage.output_tokens as f64 * self.output_per_m)
            / m;
        if cost.is_finite() && cost >= 0.0 {
            cost
        } else {
            0.0
        }
    }
}

/// Built-in fallback rates matched by longest lowercased key match.
const BUILTIN_RATES: &[(&str, PricingRate)] = &[
    // Gemini / Agy models
    (
        "gemini-2.5-pro",
        PricingRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.31,
            cache_write_per_m: 1.25,
            output_per_m: 10.0,
        },
    ),
    (
        "gemini-2.5-flash",
        PricingRate {
            input_per_m: 0.30,
            cache_read_per_m: 0.075,
            cache_write_per_m: 0.30,
            output_per_m: 2.50,
        },
    ),
    (
        "gemini-4-neon",
        PricingRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.31,
            cache_write_per_m: 1.25,
            output_per_m: 10.0,
        },
    ),
    (
        "gemini-pro",
        PricingRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.31,
            cache_write_per_m: 1.25,
            output_per_m: 10.0,
        },
    ),
    (
        "gemini-flash",
        PricingRate {
            input_per_m: 0.30,
            cache_read_per_m: 0.075,
            cache_write_per_m: 0.30,
            output_per_m: 2.50,
        },
    ),
    // OpenAI / Codex models
    (
        "gpt-5-mini",
        PricingRate {
            input_per_m: 0.25,
            cache_read_per_m: 0.025,
            cache_write_per_m: 0.25,
            output_per_m: 2.0,
        },
    ),
    (
        "gpt-5-codex",
        PricingRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.125,
            cache_write_per_m: 1.25,
            output_per_m: 10.0,
        },
    ),
    (
        "gpt-5",
        PricingRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.125,
            cache_write_per_m: 1.25,
            output_per_m: 10.0,
        },
    ),
    (
        "o4-mini",
        PricingRate {
            input_per_m: 1.10,
            cache_read_per_m: 0.275,
            cache_write_per_m: 1.10,
            output_per_m: 4.40,
        },
    ),
    (
        "o3",
        PricingRate {
            input_per_m: 2.0,
            cache_read_per_m: 0.50,
            cache_write_per_m: 2.0,
            output_per_m: 8.0,
        },
    ),
    (
        "codex",
        PricingRate {
            input_per_m: 1.25,
            cache_read_per_m: 0.125,
            cache_write_per_m: 1.25,
            output_per_m: 10.0,
        },
    ),
    // Anthropic / Claude models
    (
        "claude-opus",
        PricingRate {
            input_per_m: 15.0,
            cache_read_per_m: 1.50,
            cache_write_per_m: 18.75,
            output_per_m: 75.0,
        },
    ),
    (
        "claude-sonnet",
        PricingRate {
            input_per_m: 3.0,
            cache_read_per_m: 0.30,
            cache_write_per_m: 3.75,
            output_per_m: 15.0,
        },
    ),
    (
        "claude-haiku",
        PricingRate {
            input_per_m: 0.80,
            cache_read_per_m: 0.08,
            cache_write_per_m: 1.0,
            output_per_m: 4.0,
        },
    ),
    // Qwen models
    (
        "qwen3-coder",
        PricingRate {
            input_per_m: 0.30,
            cache_read_per_m: 0.03,
            cache_write_per_m: 0.30,
            output_per_m: 1.50,
        },
    ),
    (
        "qwen",
        PricingRate {
            input_per_m: 0.50,
            cache_read_per_m: 0.05,
            cache_write_per_m: 0.50,
            output_per_m: 2.0,
        },
    ),
    // Mistral / Vibe models
    (
        "devstral",
        PricingRate {
            input_per_m: 0.40,
            cache_read_per_m: 0.04,
            cache_write_per_m: 0.40,
            output_per_m: 2.0,
        },
    ),
    (
        "mistral",
        PricingRate {
            input_per_m: 0.40,
            cache_read_per_m: 0.04,
            cache_write_per_m: 0.40,
            output_per_m: 2.0,
        },
    ),
    // Kimi / Moonshot models
    (
        "kimi-k2",
        PricingRate {
            input_per_m: 0.60,
            cache_read_per_m: 0.15,
            cache_write_per_m: 0.60,
            output_per_m: 2.50,
        },
    ),
    (
        "kimi",
        PricingRate {
            input_per_m: 0.60,
            cache_read_per_m: 0.15,
            cache_write_per_m: 0.60,
            output_per_m: 2.50,
        },
    ),
];

/// Converts an inclusive prompt-token total (as emitted by OpenAI/Codex and Gemini) into
/// `uncached_input_tokens` by saturating-subtracting cached read and write tokens.
pub fn normalize_inclusive_input_tokens(
    total_input: u64,
    cache_read: u64,
    cache_write: u64,
) -> u64 {
    total_input
        .saturating_sub(cache_read)
        .saturating_sub(cache_write)
}

/// Built-in model pricing catalog with optional user overrides from `pricing.toml`.
#[derive(Debug, Clone, Default)]
pub struct PricingCatalog {
    overrides: BTreeMap<String, PricingRate>,
}

#[derive(Debug, Deserialize)]
struct PricingCatalogFile {
    #[serde(default)]
    models: BTreeMap<String, PricingRate>,
}

impl PricingCatalog {
    /// Parses a TOML override string into a catalog. Returns an error on malformed TOML.
    pub fn from_toml(raw: &str) -> anyhow::Result<Self> {
        let parsed: PricingCatalogFile = toml::from_str(raw)?;
        let overrides = parsed
            .models
            .into_iter()
            .filter(|(_, r)| r.is_valid())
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
            Ok(catalog) => (catalog, None),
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
    pub fn rate_for(&self, model: &str) -> Option<PricingRate> {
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

    /// Estimates USD cost for `model` and `usage`; returns `None` for unknown models.
    pub fn estimate_usd(&self, model: &str, usage: &TokenUsage) -> Option<f64> {
        self.rate_for(model).map(|r| r.estimate_usd(usage))
    }

    /// Populates `usage.cost_usd` and marks `usage.cost_estimated = true` only when the CLI did
    /// not already report a `cost_usd`.
    pub fn apply_estimate(&self, model: &str, usage: &mut TokenUsage) {
        if usage.cost_usd.is_none() {
            if let Some(est) = self.estimate_usd(model, usage) {
                usage.cost_usd = Some(est);
                usage.cost_estimated = true;
            }
        }
    }
}

/// Scope-aware running token and cost accumulator.
///
/// Sums [`UsageScope::TurnDelta`] reports and replaces the running total on
/// [`UsageScope::SessionCumulative`] reports so cumulative agents (`codex`, `auggie`) never
/// quadratically overcount `max_usd` budgets.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageAggregator {
    total: TokenUsage,
}

impl UsageAggregator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a [`TokenUsage`] report honoring its [`UsageScope`].
    pub fn record(&mut self, usage: &TokenUsage) {
        match usage.scope {
            UsageScope::TurnDelta => {
                self.total.uncached_input_tokens = self
                    .total
                    .uncached_input_tokens
                    .saturating_add(usage.uncached_input_tokens);
                self.total.output_tokens =
                    self.total.output_tokens.saturating_add(usage.output_tokens);
                self.total.cache_read_tokens = self
                    .total
                    .cache_read_tokens
                    .saturating_add(usage.cache_read_tokens);
                self.total.cache_write_tokens = self
                    .total
                    .cache_write_tokens
                    .saturating_add(usage.cache_write_tokens);
                self.total.reasoning_tokens = self
                    .total
                    .reasoning_tokens
                    .saturating_add(usage.reasoning_tokens);
                if usage.context_used.is_some() {
                    self.total.context_used = usage.context_used;
                }
                if usage.context_window.is_some() {
                    self.total.context_window = usage.context_window;
                }
                if let Some(cost) = usage.cost_usd {
                    self.total.cost_usd = Some(self.total.cost_usd.unwrap_or(0.0) + cost);
                    self.total.cost_estimated |= usage.cost_estimated;
                }
            }
            UsageScope::SessionCumulative => {
                self.total = usage.clone();
            }
        }
    }

    /// Returns the current aggregated usage snapshot.
    pub fn total(&self) -> &TokenUsage {
        &self.total
    }

    /// Returns the current total USD cost, if any report carried or estimated cost.
    pub fn total_cost_usd(&self) -> Option<f64> {
        self.total.cost_usd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inclusive_input_subtraction_prevents_double_counting() {
        // OpenAI / Gemini report total prompt tokens including cached reads/writes.
        assert_eq!(
            normalize_inclusive_input_tokens(10_000, 6_000, 1_500),
            2_500
        );
        // Saturates cleanly instead of underflowing on malformed telemetry.
        assert_eq!(normalize_inclusive_input_tokens(500, 1_000, 0), 0);
    }

    #[test]
    fn cache_hit_ratio_includes_cache_write_tokens() {
        let u = TokenUsage {
            uncached_input_tokens: 200,
            cache_read_tokens: 600,
            cache_write_tokens: 200,
            ..TokenUsage::default()
        };
        let ratio = u.cache_hit_ratio().expect("non-zero denominator");
        assert!((ratio - 0.6).abs() < 1e-9, "got {ratio}");

        assert_eq!(TokenUsage::default().cache_hit_ratio(), None);
    }

    #[test]
    fn apply_estimate_sets_cost_estimated_only_when_missing() {
        let catalog = PricingCatalog::default();
        let mut usage = TokenUsage {
            uncached_input_tokens: 1_000_000,
            cache_read_tokens: 1_000_000,
            cache_write_tokens: 1_000_000,
            output_tokens: 1_000_000,
            ..TokenUsage::default()
        };
        catalog.apply_estimate("claude-sonnet-4", &mut usage);
        assert!(usage.cost_estimated);
        let expected = 3.0 + 0.30 + 3.75 + 15.0;
        assert!(
            (usage.cost_usd.expect("estimated cost") - expected).abs() < 1e-9,
            "got {:?}",
            usage.cost_usd
        );

        let mut reported = TokenUsage {
            uncached_input_tokens: 1_000_000,
            cost_usd: Some(0.42),
            cost_estimated: false,
            ..TokenUsage::default()
        };
        catalog.apply_estimate("claude-sonnet-4", &mut reported);
        assert_eq!(reported.cost_usd, Some(0.42));
        assert!(!reported.cost_estimated);
    }

    #[test]
    fn usage_aggregator_honors_turn_delta_and_session_cumulative() {
        let mut delta_agg = UsageAggregator::new();
        delta_agg.record(&TokenUsage {
            uncached_input_tokens: 100,
            output_tokens: 50,
            cost_usd: Some(0.10),
            cost_estimated: true,
            scope: UsageScope::TurnDelta,
            ..TokenUsage::default()
        });
        delta_agg.record(&TokenUsage {
            uncached_input_tokens: 200,
            output_tokens: 80,
            cost_usd: Some(0.25),
            scope: UsageScope::TurnDelta,
            ..TokenUsage::default()
        });
        assert_eq!(delta_agg.total().uncached_input_tokens, 300);
        assert_eq!(delta_agg.total().output_tokens, 130);
        assert!((delta_agg.total_cost_usd().unwrap_or(0.0) - 0.35).abs() < 1e-9);
        assert!(delta_agg.total().cost_estimated);

        let mut cum_agg = UsageAggregator::new();
        cum_agg.record(&TokenUsage {
            uncached_input_tokens: 100,
            output_tokens: 50,
            cost_usd: Some(0.10),
            scope: UsageScope::SessionCumulative,
            ..TokenUsage::default()
        });
        cum_agg.record(&TokenUsage {
            uncached_input_tokens: 180,
            output_tokens: 90,
            cost_usd: Some(0.22),
            scope: UsageScope::SessionCumulative,
            ..TokenUsage::default()
        });
        // Replaced, never summed.
        assert_eq!(cum_agg.total().uncached_input_tokens, 180);
        assert_eq!(cum_agg.total().output_tokens, 90);
        assert!((cum_agg.total_cost_usd().unwrap_or(0.0) - 0.22).abs() < 1e-9);
    }

    #[test]
    fn toml_override_and_malformed_fallback() {
        let raw = r#"
[models.gpt-5-codex]
input_per_m = 2.0
cache_read_per_m = 0.2
cache_write_per_m = 2.5
output_per_m = 8.0
"#;
        let catalog = PricingCatalog::from_toml(raw).expect("valid toml");
        let u = TokenUsage {
            uncached_input_tokens: 1_000_000,
            cache_read_tokens: 1_000_000,
            cache_write_tokens: 1_000_000,
            output_tokens: 1_000_000,
            ..TokenUsage::default()
        };
        let cost = catalog.estimate_usd("gpt-5-codex", &u).expect("rate");
        assert!((cost - 12.7).abs() < 1e-9, "got {cost}");

        let dir = std::env::temp_dir().join(format!("pa-pricing-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("pricing.toml"), "[models\nbroken =").expect("write");
        let (fallback, warn) = PricingCatalog::load(&dir);
        assert!(warn.is_some());
        assert!(fallback.estimate_usd("gpt-5-codex", &u).is_some());
        assert!(fallback.estimate_usd("unknown-model-xyz", &u).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
