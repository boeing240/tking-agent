use serde::{Deserialize, Serialize};

use crate::config::Config;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost: f64,
}

impl Usage {
    pub fn add(&mut self, input: u64, output: u64) {
        self.input_tokens += input;
        self.output_tokens += output;
    }

    pub fn add_cost(&mut self, cost: f64) {
        self.cost += cost;
    }

    pub fn apply_cost(&mut self, model: &str, config: &Config) {
        if let Some(entry) = config.cost.get(model) {
            let input = self.input_tokens as f64 * entry.input / 1_000_000.0;
            let output = self.output_tokens as f64 * entry.output / 1_000_000.0;
            self.cost = input + output;
        }
    }

    pub fn summary(&self) -> String {
        format!(
            "in {} / out {} tokens, ${:.4}",
            self.input_tokens, self.output_tokens, self.cost
        )
    }
}

pub fn estimate_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CostEntry;

    #[test]
    fn costs_use_the_config_table_per_million() {
        let mut config = Config::default();
        config.cost.insert(
            "m".to_owned(),
            CostEntry {
                input: 2.0,
                output: 8.0,
            },
        );
        let mut usage = Usage::default();
        usage.add(1_000_000, 500_000);
        usage.apply_cost("m", &config);
        assert!((usage.cost - 6.0).abs() < 1e-9);
    }

    #[test]
    fn estimates_are_roughly_four_chars_per_token() {
        assert_eq!(estimate_tokens("abcdefgh"), 2);
        assert_eq!(estimate_tokens(""), 1);
    }
}
