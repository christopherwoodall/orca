//! `rf_anomaly`: passive RF power anomaly detection — sudden in-band power
//! spikes or front-end saturation on a monitored carrier. CSS devices are
//! often nearby and loud; a spike coincident with cell-identity changes is
//! the strongest passive signature available to a bare SDR.

use crate::event::{Alert, AlertDetail, AnalyzerId, ControlPlaneEvent, RfPower, Severity};
use crate::heuristic::Analyzer;

/// Baseline multiplier above which an in-band jump is a spike.
const SPIKE_FACTOR_NUM: u32 = 4;
const SPIKE_FACTOR_DEN: u32 = 1;

#[derive(Default)]
pub struct RfAnomaly {
    baseline: Option<u32>,
    /// Consecutive saturated samples (saturation alone may be a strong
    /// neighbor, so require persistence).
    sat_ctr: u8,
}

impl Analyzer for RfAnomaly {
    fn id(&self) -> AnalyzerId {
        AnalyzerId::RfAnomaly
    }
    fn key(&self) -> &'static str {
        "rf_anomaly"
    }

    fn analyze(&mut self, event: &ControlPlaneEvent) -> [Option<Alert>; 2] {
        let ControlPlaneEvent::RfPower { sample, arfcn } = event else {
            return [None, None];
        };
        let sample: &RfPower = sample;

        // Saturation persistence.
        if sample.saturated {
            self.sat_ctr += 1;
            if self.sat_ctr == 3 {
                return [
                    Some(Alert {
                        analyzer: AnalyzerId::RfAnomaly,
                        severity: Severity::Low,
                        detail: AlertDetail::RfSaturation,
                    }),
                    None,
                ];
            }
        } else {
            self.sat_ctr = 0;
        }

        // Spike vs running baseline (saturating baseline update — slow to
        // rise, instant to fall below).
        let out = match self.baseline {
            None => {
                self.baseline = Some(sample.in_band);
                None
            }
            Some(base)
                if sample.in_band > base.saturating_mul(SPIKE_FACTOR_NUM) / SPIKE_FACTOR_DEN
                    && base > 0 =>
            {
                Some(Alert {
                    analyzer: AnalyzerId::RfAnomaly,
                    severity: Severity::Low,
                    detail: AlertDetail::PowerSpike { arfcn: *arfcn },
                })
            }
            Some(base) => {
                // Exponential-ish bounded update: 3/4 old + 1/4 new.
                let next = base / 4 * 3 + sample.in_band / 4;
                self.baseline = Some(next);
                None
            }
        };
        [out, None]
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}
