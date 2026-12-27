//! `null_cipher`: DL SecurityModeCommand / reconfiguration commanding
//! EEA0 (null ciphering) → the cell wants unencrypted traffic.
//! NR NEA0 equivalent included via the same CipherAlgo::Eea0 code point.

use crate::event::{
    Alert, AlertDetail, AnalyzerId, CipherAlgo, ControlPlaneEvent, RrcMsg, Severity,
};
use crate::heuristic::Analyzer;

#[derive(Default)]
pub struct NullCipher;

fn is_null(c: &CipherAlgo) -> bool {
    matches!(c, CipherAlgo::Eea0)
}

impl Analyzer for NullCipher {
    fn id(&self) -> AnalyzerId {
        AnalyzerId::NullCipher
    }
    fn key(&self) -> &'static str {
        "null_cipher"
    }

    fn analyze(&mut self, event: &ControlPlaneEvent) -> [Option<Alert>; 2] {
        let cipher = match event {
            ControlPlaneEvent::Rrc {
                msg: RrcMsg::SecurityModeCommand { cipher } | RrcMsg::ReconfigSecurity { cipher },
                ..
            } => Some(cipher),
            _ => None,
        };
        if let Some(_c) = cipher.filter(|c| is_null(c)) {
            return [
                Some(Alert {
                    analyzer: AnalyzerId::NullCipher,
                    severity: Severity::High,
                    detail: AlertDetail::NullCipherCommanded,
                }),
                None,
            ];
        }
        [None, None]
    }
}
