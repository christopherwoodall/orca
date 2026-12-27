# scope-tab Specification

## Purpose

TBD - created by archiving change add-sync-monitor-and-scope. Update Purpose after archive.

## Requirements

### Requirement: live waveform

The panel SHALL render live I/Q captures as an oscilloscope-style waveform.

#### Scenario: live waveform
- **WHEN** the Scope tab is open
- **THEN** the panel renders the latest I and Q sample pairs as an oscilloscope-style trace, refreshed at >= 1 Hz

### Requirement: live spectrum

The panel SHALL render live FFT spectrum and waterfall views of the captures.

#### Scenario: live spectrum
- **WHEN** the Scope tab is open
- **THEN** the panel computes a 256-bin FFT over the latest capture and renders magnitude vs frequency, plus a scrolling waterfall (time x frequency heatmap)

### Requirement: raw IQ access

The panel SHALL expose the latest raw I/Q capture via HTTP.

#### Scenario: raw IQ access
- **WHEN** the panel requests /api/iq
- **THEN** it receives the most recent capture's raw I/Q samples (as pairs) from the currently tuned band
