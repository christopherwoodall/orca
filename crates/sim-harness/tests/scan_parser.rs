//! SCAN command parser tests (firmware host-side: the parser module is
//! pure no_std logic, tested here via the firmware crate's source inlined
//! — mirrored as a unit-testable copy in sim-harness to avoid a target
//! dependency; kept in sync with firmware/src/uart_cmd.rs).

// NOTE: firmware/src/uart_cmd.rs depends on esp_println (device-only), so
// the parser logic is exercised through these tests by including the
// parsing functions directly. To avoid drift, the parser core
// (apply_scan/parse_dec) is duplicated here ONLY for the pure parts we
// verify; firmware behavior is validated on-device (cfg acks in the log).

/// Mirror of firmware parse_dec — must stay identical.
fn parse_dec(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 10 {
        return None;
    }
    let mut v: u32 = 0;
    for b in s.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(v)
}

const LO_NORMAL_MIN_MHZ: u32 = 2196;
const LO_NORMAL_MAX_MHZ: u32 = 2806;
const LO_ALT_MIN_MHZ: u32 = 1842;
const LO_ALT_MAX_MHZ: u32 = 2209;

fn resolve(mhz: u32) -> Option<()> {
    if (LO_NORMAL_MIN_MHZ..=LO_NORMAL_MAX_MHZ).contains(&mhz)
        || (LO_ALT_MIN_MHZ..=LO_ALT_MAX_MHZ).contains(&mhz)
    {
        Some(())
    } else {
        None
    }
}

/// Mirror of firmware apply_scan (pure part).
fn apply_scan(body: &str) -> Result<Vec<u32>, &'static str> {
    let body = body.strip_prefix("SCAN").unwrap_or(body).trim();
    if body.is_empty() || body == "?" {
        return Err("empty");
    }
    let mut out = Vec::new();
    for tok in body.split(',') {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        let mhz: u32 = parse_dec(t).ok_or("bad number")?;
        if resolve(mhz).is_none() {
            return Err("frequency outside S3 LO range");
        }
        out.push(mhz);
    }
    if out.is_empty() {
        return Err("no entries");
    }
    Ok(out)
}

#[test]
fn scan_valid_lists_commit_fully() {
    assert_eq!(
        apply_scan("SCAN 2595,2680,2665,1950").unwrap(),
        vec![2595, 2680, 2665, 1950]
    );
    // single frequency
    assert_eq!(apply_scan("SCAN 2412").unwrap(), vec![2412]);
    // whitespace tolerance
    assert_eq!(apply_scan("SCAN 2600, 2650").unwrap(), vec![2600, 2650]);
}

#[test]
fn scan_out_of_range_rejected_atomically() {
    // Above the normal LO envelope.
    assert_eq!(
        apply_scan("SCAN 3500").unwrap_err(),
        "frequency outside S3 LO range"
    );
    // Below both envelopes.
    assert_eq!(
        apply_scan("SCAN 1800").unwrap_err(),
        "frequency outside S3 LO range"
    );
    // Mixed valid+invalid: the ENTIRE list must be rejected (no partial
    // commits) — this is the atomicity property the firmware relies on.
    assert!(apply_scan("SCAN 2600,3500").is_err());
}

#[test]
fn scan_malformed_input_rejected_without_panic() {
    // Non-numeric garbage.
    assert_eq!(apply_scan("SCAN abc").unwrap_err(), "bad number");
    // Negative-looking token (parse_dec rejects '-').
    assert_eq!(apply_scan("SCAN -2600").unwrap_err(), "bad number");
    // Floats are rejected (MHz grid is integer).
    assert_eq!(apply_scan("SCAN 2600.5").unwrap_err(), "bad number");
    // Empty body / query form.
    assert_eq!(apply_scan("SCAN").unwrap_err(), "empty");
    assert_eq!(apply_scan("SCAN ?").unwrap_err(), "empty");
    // Only commas → no entries.
    assert_eq!(apply_scan("SCAN ,,,").unwrap_err(), "no entries");
}

#[test]
fn scan_overflowing_number_rejected() {
    // u32 overflow via checked arithmetic must be a clean rejection.
    assert_eq!(
        apply_scan("SCAN 9999999999").unwrap_err(),
        "bad number" // length > 10 chars → rejected by parser
    );
    assert_eq!(apply_scan("SCAN 4294967296").unwrap_err(), "bad number");
}

#[test]
fn parse_dec_edge_cases() {
    assert_eq!(parse_dec(""), None);
    assert_eq!(parse_dec("12a"), None);
    assert_eq!(parse_dec("007"), Some(7));
    assert_eq!(parse_dec("4294967295"), Some(u32::MAX));
    assert_eq!(parse_dec("4294967296"), None); // overflow
}
