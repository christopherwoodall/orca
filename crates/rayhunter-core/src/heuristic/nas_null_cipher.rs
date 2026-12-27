//! `nas_null_cipher`: NAS EMM SecurityModeCommand with ciph_algo == EEA0.

use crate::event::{
    Alert, AlertDetail, AnalyzerId, CipherAlgo, ControlPlaneEvent, NasMsg, Severity,
};
use crate::heuristic::Analyzer;

#[derive(Default)]
pub struct NasNullCipher;

impl Analyzer for NasNullCipher {
    fn id(&self) -> AnalyzerId {
        AnalyzerId::NasNullCipher
    }
    fn key(&self) -> &'static str {
        "nas_null_cipher"
    }

    fn analyze(&mut self, event: &ControlPlaneEvent) -> [Option<Alert>; 2] {
        if let ControlPlaneEvent::Nas {
            msg:
                NasMsg::SecurityModeCommand {
                    cipher: CipherAlgo::Eea0,
                },
            ..
        } = event
        {
            return [
                Some(Alert {
                    analyzer: AnalyzerId::NasNullCipher,
                    severity: Severity::High,
                    detail: AlertDetail::NasNullCipher,
                }),
                None,
            ];
        }
        [None, None]
    }
}
