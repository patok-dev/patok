//! The review finding severities: the one shared spelling of the reviewer
//! report's JSON buckets, the verdict computation and the multipass merge.

use patok_core::settings::config_enum;
use schemars::JsonSchema;

config_enum! {
    /// One review finding's severity: the buckets of the reviewer report's
    /// findings JSON block, the verdict computation and the multipass merge
    /// all read the same three spellings -- `high`, `medium` and `low` --
    /// from here. The JSON block's field names are the file format and stay
    /// strings; unknown severity keys in a parsed block are dropped as before.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, JsonSchema)]
    #[schemars(rename_all = "lowercase")]
    pub enum Severity {
        High => "high",
        #[default]
        Medium => "medium",
        Low => "low",
    }
}

impl Severity {
    /// Whether `self` is `min` or more severe (high > medium > low).
    pub fn at_least(self, min: Severity) -> bool {
        let rank = |severity| match severity {
            Severity::High => 2,
            Severity::Medium => 1,
            Severity::Low => 0,
        };
        rank(self) >= rank(min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_least_orders_high_over_medium_over_low() {
        use Severity::{High, Low, Medium};
        for (severity, min, expected) in [
            (High, High, true),
            (High, Low, true),
            (Medium, High, false),
            (Medium, Medium, true),
            (Medium, Low, true),
            (Low, Medium, false),
            (Low, Low, true),
        ] {
            assert_eq!(severity.at_least(min), expected, "{severity} >= {min}");
        }
    }
}
