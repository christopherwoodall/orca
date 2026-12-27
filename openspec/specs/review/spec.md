# review Specification

## Purpose

TBD - created by archiving change polish-ship. Update Purpose after archive.

## Requirements

### Requirement: Lean, verification-focused test suite
The test suite MUST verify important functions and algorithms with lean, purposeful tests — every test must assert a specific, meaningful property of the code under test (a decoded value, an error signal, an edge case), never just "it runs."

#### Scenario: DSP algorithms verified against known inputs
- **WHEN** the CFO estimator, PSS correlator, Viterbi decoder, or FIR decimator runs in `cargo test`
- **THEN** results are asserted against independently computable expectations (e.g., CFO within tolerance of a synthesized offset, Viterbi bit-error count ≤ 2 under injected noise, decimator stopband rejection ≥ threshold)
- **AND** edge cases are covered: empty input, saturated samples, zero-mean noise, wraparound

#### Scenario: Heuristic state machines verified for benign vs attack sequences
- **WHEN** rayhunter-core analyzers are fed scripted event sequences
- **THEN** benign sequences produce zero alerts, each attack vector fires the specific expected analyzer+severity+detail
- **AND** debounce/reset behavior is asserted (repeat decodes don't spam, state resets cleanly)

#### Scenario: Firmware UART command channel verified
- **WHEN** the SCAN parser receives valid lists, out-of-range frequencies, malformed numbers, overflow-length lines
- **THEN** valid lists commit atomically, invalid ones are rejected without partial state changes, and no path panics

### Requirement: Professional code quality
The codebase MUST be clippy-clean with zero warnings on host and firmware targets, use idiomatic patterns (no needless unsafe, no dead code, no placeholder comments), and pass `cargo fmt --check`.

#### Scenario: Static analysis gates pass
- **WHEN** `cargo clippy --all-targets` and the firmware build run
- **THEN** zero warnings are emitted
- **WHEN** `cargo fmt --check` runs
- **THEN** zero diffs are reported

### Requirement: Repository is publishable
The repo MUST have a professional README (badge, screenshot, quickstart), a social preview image (1280×640) for GitHub/insta/twitter, sanitized history (no local paths, scratch references, or device identifiers beyond the MAC in commits if any), a LICENSE file, and a clean `.gitignore`.

#### Scenario: GitHub publication
- **WHEN** the repo is pushed to a new GitHub repository
- **THEN** the social preview renders (og:image meta via repo card), the README screenshot displays, and `cargo test` passes from a fresh clone
