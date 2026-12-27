//! Analyzer trait + engine: drives every heuristic over the event stream.

pub mod cell_change;
pub mod diagnostic;
pub mod imsi_requested;
pub mod incomplete_sib;
pub mod nas_null_cipher;
pub mod null_cipher;
pub mod redirect_2g;
pub mod rf_anomaly;
pub mod sib67_downgrade;

use crate::event::{Alert, ControlPlaneEvent};

/// One detection heuristic. Implementations are stateful state machines
/// with bounded, static state (no heap).
pub trait Analyzer {
    /// Stable id for alert attribution.
    fn id(&self) -> crate::event::AnalyzerId;

    /// Human-readable analyzer key (matches Rayhunter naming).
    fn key(&self) -> &'static str;

    /// Feed one event; return up to two alerts.
    fn analyze(&mut self, event: &ControlPlaneEvent) -> [Option<Alert>; 2];

    /// Feed a "skipped packet" tick (time-based analyzers only).
    fn on_skip(&mut self) -> Option<Alert> {
        None
    }

    /// Reset state (e.g. between recordings).
    fn reset(&mut self) {}
}

/// Bounded alert vector (no heap in no_std hot paths; 16 slots is plenty
/// for one event across 9 analyzers).
pub type AlertVec = [Option<Alert>; 16];

/// Runs all analyzers over an event, collecting alerts. Stack-only.
pub struct Engine {
    imsi: imsi_requested::ImsiRequested,
    redirect: redirect_2g::ConnectionRedirect2gDowngrade,
    sib67: sib67_downgrade::LteSib6And7Downgrade,
    nullcipher: null_cipher::NullCipher,
    nascipher: nas_null_cipher::NasNullCipher,
    incsib: incomplete_sib::IncompleteSib,
    diag: diagnostic::Diagnostic,
    cellchg: cell_change::CellChange,
    rfanom: rf_anomaly::RfAnomaly,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        Self {
            imsi: imsi_requested::ImsiRequested::default(),
            redirect: redirect_2g::ConnectionRedirect2gDowngrade,
            sib67: sib67_downgrade::LteSib6And7Downgrade::default(),
            nullcipher: null_cipher::NullCipher,
            nascipher: nas_null_cipher::NasNullCipher,
            incsib: incomplete_sib::IncompleteSib,
            diag: diagnostic::Diagnostic,
            cellchg: cell_change::CellChange::default(),
            rfanom: rf_anomaly::RfAnomaly::default(),
        }
    }

    /// Feed one event to all analyzers; alerts are appended to `out`
    /// (bounded — overflow is dropped, matching the frame-drop policy).
    pub fn feed(&mut self, event: &ControlPlaneEvent, out: &mut AlertVec) {
        let results = [
            self.imsi.analyze(event),
            self.redirect.analyze(event),
            self.sib67.analyze(event),
            self.nullcipher.analyze(event),
            self.nascipher.analyze(event),
            self.incsib.analyze(event),
            self.diag.analyze(event),
            self.cellchg.analyze(event),
            self.rfanom.analyze(event),
        ];
        for pair in results {
            for alert in pair.into_iter().flatten() {
                if let Some(slot) = out.iter_mut().find(|s| s.is_none()) {
                    *slot = Some(alert);
                }
            }
        }
    }

    /// Propagate a skipped-packet tick to time-based analyzers.
    pub fn on_skip(&mut self, out: &mut AlertVec) {
        if let Some(alert) = self.imsi.on_skip() {
            if let Some(slot) = out.iter_mut().find(|s| s.is_none()) {
                *slot = Some(alert);
            }
        }
    }

    /// Reset all analyzers.
    #[allow(dead_code)] // used by firmware/long recordings; host uses new()
    pub fn reset(&mut self) {
        self.imsi.reset();
        self.sib67.reset();
        self.cellchg.reset();
        self.rfanom.reset();
    }
}
