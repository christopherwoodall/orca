//! `cell_change`: passive CSS detection from broadcast metadata — unexpected
//! PCI/TAC/PLMN changes on the same carrier, and abnormal neighbor lists.
//! Our SDR-native extension of Rayhunter's cell-metadata collection.

use crate::event::{Alert, AlertDetail, AnalyzerId, CellIdentity, ControlPlaneEvent, Severity};
use crate::heuristic::Analyzer;

#[derive(Default)]
pub struct CellChange {
    last_cell: Option<CellIdentity>,
    /// Alerts fired since the last baseline reset (debounce).
    alerted_since_change: u8,
}

impl Analyzer for CellChange {
    fn id(&self) -> AnalyzerId {
        AnalyzerId::CellChange
    }
    fn key(&self) -> &'static str {
        "cell_change"
    }

    fn analyze(&mut self, event: &ControlPlaneEvent) -> [Option<Alert>; 2] {
        let cell = match event {
            ControlPlaneEvent::CellBroadcast { cell } => Some(*cell),
            ControlPlaneEvent::Rrc {
                msg: crate::event::RrcMsg::Sib1(cell),
                ..
            } => Some(*cell),
            _ => None,
        };
        let Some(cell) = cell else {
            return [None, None];
        };

        match self.last_cell {
            None => {
                self.last_cell = Some(cell);
                self.alerted_since_change = 0;
            }
            Some(prev) if prev.arfcn == cell.arfcn => {
                // Same carrier: identity shifts are the interesting signal.
                let alert = if prev.pci != cell.pci && prev.pci != 0 && cell.pci != 0 {
                    // PCI flip-flop on one frequency = potential CSS injection.
                    // Debounce: alert once, then re-baseline so repeated
                    // decodes of the same takeover don't spam.
                    let fire = self.alerted_since_change < 1;
                    self.alerted_since_change += 1;
                    if fire {
                        Some(Alert {
                            analyzer: AnalyzerId::CellChange,
                            severity: Severity::Medium,
                            detail: AlertDetail::UnexpectedCellChange {
                                old_pci: prev.pci,
                                new_pci: cell.pci,
                            },
                        })
                    } else {
                        None
                    }
                } else if prev.tac.is_some()
                    && cell.tac.is_some()
                    && prev.tac != cell.tac
                    && prev.pci == cell.pci
                {
                    // Same cell advertising a different TAC.
                    Some(Alert {
                        analyzer: AnalyzerId::CellChange,
                        severity: Severity::Medium,
                        detail: AlertDetail::UnexpectedTacChange {
                            old_tac: prev.tac.unwrap(),
                            new_tac: cell.tac.unwrap(),
                        },
                    })
                } else if prev.plmn.is_some()
                    && cell.plmn.is_some()
                    && prev.plmn != cell.plmn
                    && prev.pci == cell.pci
                {
                    Some(Alert {
                        analyzer: AnalyzerId::CellChange,
                        severity: Severity::Medium,
                        detail: AlertDetail::UnexpectedPlmnChange,
                    })
                } else {
                    None
                };
                // Identity changed (or would have alerted): re-baseline.
                if alert.is_some() || prev.pci != cell.pci {
                    self.last_cell = Some(cell);
                    self.alerted_since_change = 0;
                }
                return [alert, None];
            }
            Some(_) => {
                // Different carrier — legitimate handover/scan territory,
                // re-baseline silently.
                self.last_cell = Some(cell);
                self.alerted_since_change = 0;
            }
        }
        [None, None]
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}
