## Why
The dashboard shows per-band power but never verifies the receive pipeline end-to-end, and the sync detection (PSS correlation) runs invisibly. A per-band sync monitor plus a live RF scope (waveform/FFT/waterfall) would (a) prove capture is genuinely live on every band, (b) showcase the SDR nature of the project (Hackaday appeal).

## What Changes
- Firmware: per-band PSS-sync health telemetry (peak/mean ratio, root, confidence) + a raw-IQ dump command for the panel.
- Panel: "Sync Monitor" per band (green when PSS correlation exceeds threshold on any root); new "Scope" tab with live I/Q waveform, 256-bin FFT spectrum, and scrolling waterfall spectrogram.
- README: credit the three reference projects (newmodem, esp32-space-observatory/esp-sdr, EFF Rayhunter) with links and what was learned from each.

## Capabilities
### Added
- sync-health telemetry (firmware + panel)
- scope tab: waveform, FFT, waterfall (panel)
- raw IQ streaming endpoint (panel)

## Impact
Firmware (rx dump command), panel (new tab + endpoints), README. No protocol changes to existing telemetry (additive fields only).
