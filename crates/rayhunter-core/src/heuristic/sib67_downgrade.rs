//! `lte_sib6_and_7_downgrade`: legacy (2G/3G) cellReselectionPriority set
//! above the LTE priority across SIB3/5 vs SIB6/7 → the cell is steering
//! idle UEs toward an interceptable legacy network. Pure broadcast — the
//! headline passive-capable CSS heuristic ("Why We Cannot Win", T7).

use crate::event::{Alert, AlertDetail, AnalyzerId, ControlPlaneEvent, RrcMsg, Severity};
use crate::heuristic::Analyzer;

#[derive(Default)]
pub struct LteSib6And7Downgrade {
    /// Max LTE priority seen since the last SIB1.
    lte_priority: Option<u8>,
    /// Max legacy (UTRA/GERAN) priority seen since the last SIB1.
    legacy_priority: Option<u8>,
}

impl Analyzer for LteSib6And7Downgrade {
    fn id(&self) -> AnalyzerId {
        AnalyzerId::LteSib6And7Downgrade
    }
    fn key(&self) -> &'static str {
        "lte_sib6_and_7_downgrade"
    }

    fn analyze(&mut self, event: &ControlPlaneEvent) -> [Option<Alert>; 2] {
        match event {
            ControlPlaneEvent::Rrc {
                msg:
                    RrcMsg::SysInfo {
                        lte_priority,
                        legacy_priority,
                    },
                ..
            } => {
                if *lte_priority > self.lte_priority {
                    self.lte_priority = *lte_priority;
                }
                if *legacy_priority > self.legacy_priority {
                    self.legacy_priority = *legacy_priority;
                }
            }
            ControlPlaneEvent::Rrc {
                msg: RrcMsg::Sib1(cell),
                ..
            } => {
                // SIB1 itself can carry the priorities (SIB3/5/6/7 data
                // summarized into the CellIdentity by the decode layer).
                if cell.lte_priority > self.lte_priority {
                    self.lte_priority = cell.lte_priority;
                }
                if cell.legacy_priority > self.legacy_priority {
                    self.legacy_priority = cell.legacy_priority;
                }
                return self.evaluate();
            }
            ControlPlaneEvent::CellBroadcast { cell } => {
                if cell.lte_priority > self.lte_priority {
                    self.lte_priority = cell.lte_priority;
                }
                if cell.legacy_priority > self.legacy_priority {
                    self.legacy_priority = cell.legacy_priority;
                }
                return self.evaluate();
            }
            _ => {}
        }
        [None, None]
    }
}

impl LteSib6And7Downgrade {
    fn evaluate(&mut self) -> [Option<Alert>; 2] {
        // Evaluate on SIB1 boundary, then reset per Rayhunter.
        let out = match (self.lte_priority, self.legacy_priority) {
            (Some(lte), Some(legacy)) if legacy > lte => Some(Alert {
                analyzer: AnalyzerId::LteSib6And7Downgrade,
                severity: Severity::High,
                detail: AlertDetail::LegacyPriorityOverLte,
            }),
            (None, Some(_)) => Some(Alert {
                analyzer: AnalyzerId::LteSib6And7Downgrade,
                severity: Severity::Informational,
                detail: AlertDetail::LegacyNeighborsNoLte,
            }),
            _ => None,
        };
        self.lte_priority = None;
        self.legacy_priority = None;
        [out, None]
    }

    #[allow(dead_code)] // used by firmware/long recordings; host uses new()
    fn reset(&mut self) {
        *self = Self::default();
    }
}
