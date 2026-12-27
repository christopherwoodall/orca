# sync-monitor Specification

## Purpose

TBD - created by archiving change add-sync-monitor-and-scope. Update Purpose after archive.

## Requirements

### Requirement: per-band sync health

The system SHALL report per-band PSS sync health in telemetry and on the dashboard.

#### Scenario: per-band sync health
- **WHEN** the scan loop completes a PSS search on a band
- **THEN** the telemetry record includes the correlation peak-to-mean ratio, winning root, and a boolean "sync" flag (peak/mean > 10 sustained)
- **AND** the panel shows a per-band SYNC indicator that is green when the flag is set and grey otherwise

### Requirement: capture liveness

The firmware SHALL detect a stalled DMA capture ring and flag it in telemetry.

#### Scenario: capture liveness
- **WHEN** a scan cycle reads the DMA ring
- **THEN** the firmware verifies the ring write position advanced since the last cycle and reports a "stale" flag if it did not
