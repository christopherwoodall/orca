# Clean-room approach

How ORCA relates to the GPL-licensed reference repositories.

## What we do

Reference repositories (esp-sdr, esp32-space-observatory, rayhunter,
espsoup-firmware, and the MIT/Apache-licensed newmodem) are **read
only**: we never build, execute, or vendor them. Clones live outside the
workspace (`./refs/`, gitignored). From reading them we learn:

1. **Hardware facts** — register addresses, bit meanings, LO envelopes,
   sequencing requirements. Recorded with attribution in
   [hardware-facts.md](hardware-facts.md).
2. **Approach understanding** — e.g. "the RX pipeline needs the ROM
   work-mode calls re-run after every retune".

All code in this repository — Rust, build scripts, HTML/JS, tooling — is
written from scratch against 3GPP TS 36.211/36.212/36.331 and the fact
notes. Where a reference project's behavior is replicated (e.g. the
1.2×-PLL LO plan), the implementation is written from the documented
behavior, with the origin noted in code comments and
[SOURCES.md](SOURCES.md).

## Intent, honestly stated

The goal is to keep this MIT-No-Claude repository free of code copied
from GPL-licensed projects, and to document what was learned from where.
We believe reading GPL source for interoperability facts and writing our
own implementation is a widely accepted practice, but we are not lawyers
and this is not legal advice; nothing here is a guarantee about how any
license question would resolve. If your use case demands certainty,
consult counsel familiar with open-source licensing.

## For contributors

- Read `refs/` for facts; write code from the spec +
  `notes/hardware-facts.md`.
- Don't paste from reference repos into issues, PRs, or chat — describe
  behavior instead.
- If a contribution looks transcribed from a reference repo, it gets
  rewritten from the documented behavior before merge.
