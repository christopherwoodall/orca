//! `incomplete_sib`: SIB1 schedulingInfoList with fewer than 2 entries —
//! fake eNBs typically broadcast only SIB1/SIB2. Passive-capable.

use crate::event::{Alert, AlertDetail, AnalyzerId, ControlPlaneEvent, RrcMsg, Severity};
use crate::heuristic::Analyzer;

#[derive(Default)]
pub struct IncompleteSib;

impl Analyzer for IncompleteSib {
    fn id(&self) -> AnalyzerId {
        AnalyzerId::IncompleteSib
    }
    fn key(&self) -> &'static str {
        "incomplete_sib"
    }

    fn analyze(&mut self, event: &ControlPlaneEvent) -> [Option<Alert>; 2] {
        let cell = match event {
            ControlPlaneEvent::Rrc {
                msg: RrcMsg::Sib1(cell),
                ..
            } => Some(cell),
            ControlPlaneEvent::CellBroadcast { cell } => Some(cell),
            _ => None,
        };
        if let Some(cell) = cell {
            if cell.sib_count < 2 {
                return [
                    Some(Alert {
                        analyzer: AnalyzerId::IncompleteSib,
                        severity: Severity::Informational,
                        detail: AlertDetail::IncompleteSib1 {
                            entries: cell.sib_count,
                        },
                    }),
                    None,
                ];
            }
        }
        [None, None]
    }
}
