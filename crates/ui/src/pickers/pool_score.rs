//! Shared by the local route service and the native model picker.
use serde::Deserialize;

#[derive(Deserialize, Copy, Clone, Debug, PartialEq, Eq)]
pub enum Role {
    Balanced,
    Deep,
    Fast,
    Value,
}

#[derive(Deserialize, Copy, Clone, Default)]
pub struct Metrics {
    pub int: Option<f64>,
    pub tps: Option<f64>,
    pub price: Option<f64>,
}

impl Metrics {
    pub fn score(self, role: Role) -> f64 {
        let quality = self.int.unwrap_or_default();
        let speed = (self.tps.unwrap_or_default() / 3.0).min(100.0);
        let economy = self.price.map_or(0.0, |p| 100.0 / (1.0 + p / 2.0));
        match role {
            Role::Deep => quality,
            Role::Fast => 0.8 * speed + 0.2 * quality,
            Role::Value => 0.6 * economy + 0.4 * quality,
            Role::Balanced => 0.7 * quality + 0.15 * speed + 0.15 * economy,
        }
    }
}
