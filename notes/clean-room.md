# Clean-room policy

How ORCA uses GPL-licensed reference repositories without copying them.

## The rule

Reference repositories (esp-sdr, esp32-space-observatory, rayhunter,
espsoup-firmware, and the MIT/Apache newmodem) are **audited statically
only**: read, never built, never executed, never vendored. From them we
extract two categories of information:

1. **Hardware facts** — register addresses, bit meanings, LO envelopes,
   sequencing requirements. These are facts about the chip, not
   copyrightable expression, and are recorded (with attribution) in
   [hardware-facts.md](hardware-facts.md).
2. **Architecture/approach understanding** — e.g. "the RX pipeline needs
   the ROM work-mode calls re-run after every retune". Ideas, not code.

All *code* — Rust, build scripts, HTML/JS, tooling — is written from
scratch against 3GPP TS 36.211/36.212/36.331 and the fact table. Where a
GPL project's behavior was replicated (e.g. the `rx_lo_plan` 1.2× PLL
math), the implementation was written from the documented behavior, not
transcribed, and the origin is cited in code comments and
[cites.md](cites.md).

## Why it matters

ORCA is MIT-No-Claude licensed. Keeping the GPL sources at arm's length
(read-only, facts-only) keeps the license honest: no GPL code or
expression flows into this repository, and the audit trail in `notes/`
documents exactly what was learned from where.

## Handling

- Reference clones live outside the workspace (`./refs/`, gitignored,
  never built).
- New contributors: read `refs/` for facts, write code from the spec +
  `notes/hardware-facts.md`.
- If a contribution appears to be transcribed from a reference repo, it
  gets rewritten clean-room before merge.
