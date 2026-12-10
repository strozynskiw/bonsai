/// Types that can produce a one-line textual summary.
pub trait Summary {
    fn summary(&self) -> String;
}

/// A plain collection of numeric measurements.
#[derive(Debug, Clone, Default)]
pub struct Measurements {
    pub values: Vec<f64>,
}

impl Summary for Measurements {
    fn summary(&self) -> String {
        if self.values.is_empty() {
            return "n=0".to_string();
        }
        let n = self.values.len();
        let sum: f64 = self.values.iter().sum();
        let mean = sum / n as f64;
        let min = self.values.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = self.values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        format!("n={n} mean={mean:.2} min={min:.2} max={max:.2}")
    }
}

/// A collection of values with a weight per value.
#[derive(Debug, Clone, Default)]
pub struct Weighted {
    pub values: Vec<f64>,
    pub weights: Vec<f64>,
}

impl Summary for Weighted {
    fn summary(&self) -> String {
        let n = self.values.len().min(self.weights.len());
        if n == 0 {
            return "n=0".to_string();
        }
        let values = &self.values[..n];
        let weights = &self.weights[..n];
        let total_weight: f64 = weights.iter().sum();
        let weighted_mean = if total_weight == 0.0 {
            0.0
        } else {
            values
                .iter()
                .zip(weights.iter())
                .map(|(v, w)| v * w)
                .sum::<f64>()
                / total_weight
        };
        let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        format!("n={n} weighted_mean={weighted_mean:.2} min={min:.2} max={max:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_measurements() {
        let m = Measurements {
            values: vec![1.0, 2.0, 3.0],
        };
        assert_eq!(m.summary(), "n=3 mean=2.00 min=1.00 max=3.00");
    }

    #[test]
    fn empty_measurements() {
        assert_eq!(Measurements::default().summary(), "n=0");
    }
}
