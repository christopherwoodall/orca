# capture-tab Specification

## Purpose

TBD - created by archiving change add-sync-monitor-and-scope. Update Purpose after archive.

## Requirements

### Requirement: full telemetry record

The panel SHALL display the full telemetry record with kind coloring.

#### Scenario: full telemetry record
- **WHEN** the Capture tab is open
- **THEN** the panel shows every non-debug telemetry record received since page load, newest first, color-coded by kind

### Requirement: export

The panel SHALL export the captured record as a JSONL file.

#### Scenario: export
- **WHEN** the user clicks Download .jsonl
- **THEN** the browser downloads the full record as newline-delimited JSON
