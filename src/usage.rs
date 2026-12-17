use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::config::Config;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost: f64,
    #[serde(default)]
    pub models: BTreeMap<String, ModelUsage>,
    #[serde(skip)]
    pub live: Option<(u64, u64)>,
}

impl Usage {
    pub fn set_live(&mut self, input: u64, output: u64) {
        self.live = Some((input, output));
    }

    pub fn clear_live(&mut self) {
        self.live = None;
    }

    /// Committed totals plus the in-flight stream estimate, priced at
    /// `model`'s rate.
    pub fn display(&self, model: &str, config: &Config) -> (u64, u64, f64) {
        match self.live {
            Some((input, output)) => (
                self.input_tokens + input,
                self.output_tokens + output,
                self.cost + cost_delta(model, input, output, config),
            ),
            None => (self.input_tokens, self.output_tokens, self.cost),
        }
    }

    /// Adds tokens for one model and prices them with that model's `cost`
    /// entry, so switching models does not reprice earlier turns.
    pub fn add_for(&mut self, model: &str, input: u64, output: u64, config: &Config) {
        self.input_tokens += input;
        self.output_tokens += output;
        let cost = cost_delta(model, input, output, config);
        let entry = self.models.entry(model.to_owned()).or_default();
        entry.input_tokens += input;
        entry.output_tokens += output;
        entry.cost += cost;
        self.cost += cost;
    }

    /// Recomputes every model's cost from its tokens and the current config
    /// table, e.g. after the config was reloaded.
    pub fn reprice(&mut self, config: &Config) {
        let mut total = 0.0;
        for (model, entry) in &mut self.models {
            entry.cost = cost_delta(model, entry.input_tokens, entry.output_tokens, config);
            total += entry.cost;
        }
        self.cost = total;
    }

    pub fn summary(&self) -> String {
        let mut out = format!(
            "in {} / out {} tokens, ${:.4}",
            self.input_tokens, self.output_tokens, self.cost
        );
        for (model, entry) in &self.models {
            out.push_str(&format!(
                "\n  {model}: in {} / out {} tokens, ${:.4}",
                entry.input_tokens, entry.output_tokens, entry.cost
            ));
        }
        out
    }
}

/// Cost of `input`/`output` tokens for `model` from the config table (rates
/// are per million tokens); unknown models cost zero.
pub fn cost_delta(model: &str, input: u64, output: u64, config: &Config) -> f64 {
    match config.cost.get(model) {
        Some(entry) => {
            input as f64 * entry.input / 1_000_000.0 + output as f64 * entry.output / 1_000_000.0
        }
        None => 0.0,
    }
}

pub fn estimate_tokens(text: &str) -> u64 {
    estimate_bytes(text.len())
}

pub fn estimate_bytes(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(4).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CostEntry;

    fn priced_config() -> Config {
        let mut config = Config::default();
        config.cost.insert(
            "big".to_owned(),
            CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        config.cost.insert(
            "small".to_owned(),
            CostEntry {
                input: 0.5,
                output: 1.0,
            },
        );
        config
    }

    #[test]
    fn costs_use_the_config_table_per_million() {
        let config = priced_config();
        let mut usage = Usage::default();
        usage.add_for("big", 1_000_000, 500_000, &config);
        assert_eq!(usage.input_tokens, 1_000_000);
        assert_eq!(usage.output_tokens, 500_000);
        assert!((usage.cost - 6.0).abs() < 1e-9);
    }

    #[test]
    fn usage_tracks_models_separately_and_summarizes_them() {
        let config = priced_config();
        let mut usage = Usage::default();
        usage.add_for("big", 1_000_000, 500_000, &config);
        usage.add_for("small", 2_000_000, 1_000_000, &config);
        usage.add_for("unknown", 1_000_000, 1_000_000, &config);

        assert_eq!(usage.input_tokens, 4_000_000);
        assert_eq!(usage.output_tokens, 2_500_000);
        assert!((usage.cost - 8.0).abs() < 1e-9);
        let big = &usage.models["big"];
        assert_eq!((big.input_tokens, big.output_tokens), (1_000_000, 500_000));
        assert!((big.cost - 6.0).abs() < 1e-9);
        let small = &usage.models["small"];
        assert!((small.cost - 2.0).abs() < 1e-9);
        assert_eq!(usage.models["unknown"].cost, 0.0);

        let text = usage.summary();
        assert!(
            text.starts_with("in 4000000 / out 2500000 tokens, $8.0000"),
            "{text}"
        );
        assert!(
            text.contains("\n  big: in 1000000 / out 500000 tokens, $6.0000"),
            "{text}"
        );
        assert!(
            text.contains("\n  small: in 2000000 / out 1000000 tokens, $2.0000"),
            "{text}"
        );
        assert!(
            text.contains("\n  unknown: in 1000000 / out 1000000 tokens, $0.0000"),
            "{text}"
        );

        let mut cheaper = config.clone();
        cheaper.cost.get_mut("big").unwrap().input = 1.0;
        cheaper.cost.get_mut("big").unwrap().output = 4.0;
        usage.reprice(&cheaper);
        assert!((usage.models["big"].cost - 3.0).abs() < 1e-9);
        assert!((usage.cost - 5.0).abs() < 1e-9);
    }

    #[test]
    fn display_merges_the_live_estimate_at_the_model_rate() {
        let config = priced_config();
        let mut usage = Usage::default();
        usage.add_for("big", 1_000_000, 0, &config);
        assert_eq!(usage.display("big", &config), (1_000_000, 0, 2.0));
        usage.set_live(500_000, 250_000);
        let (input, output, cost) = usage.display("big", &config);
        assert_eq!((input, output), (1_500_000, 250_000));
        assert!((cost - 5.0).abs() < 1e-9);
        usage.clear_live();
        assert_eq!(usage.display("big", &config), (1_000_000, 0, 2.0));
    }

    #[test]
    fn estimates_are_roughly_four_chars_per_token() {
        assert_eq!(estimate_tokens("abcdefgh"), 2);
        assert_eq!(estimate_tokens(""), 1);
        assert_eq!(estimate_bytes(0), 1);
        assert_eq!(estimate_bytes(9), 3);
    }

    #[test]
    fn serde_keeps_legacy_usage_and_skips_the_live_estimate() {
        let legacy: Usage =
            serde_json::from_str(r#"{"input_tokens":10,"output_tokens":5,"cost":1.5}"#).unwrap();
        assert_eq!(legacy.input_tokens, 10);
        assert_eq!(legacy.output_tokens, 5);
        assert!((legacy.cost - 1.5).abs() < 1e-9);
        assert!(legacy.models.is_empty());
        assert_eq!(legacy.live, None);

        let mut usage = Usage::default();
        usage.add_for("big", 1_000_000, 0, &priced_config());
        usage.set_live(10, 20);
        let json = serde_json::to_string(&usage).unwrap();
        assert!(!json.contains("\"live\""), "{json}");
        let round: Usage = serde_json::from_str(&json).unwrap();
        assert_eq!(round.live, None);
        assert_eq!(round.models["big"].input_tokens, 1_000_000);
    }
}
