# ORCA Polish & Ship Plan

## Why
The project works end-to-end but was built fast: tests cover some paths incidentally rather than by design, some code carries debug scaffolding, and the repo needs public-facing polish (README, preview image, sanitized history) before GitHub publication.

## What Changes
- Audit + strengthen the test suite around critical algorithms (CFO, PSS, Viterbi, decimator, analyzers, SCAN parser).
- Remove debug scaffolding from firmware; clippy + fmt clean across host and firmware targets.
- Write the social preview image, README badges/screenshot, LICENSE, .gitignore.
- Push to GitHub (public), verify from a fresh clone.

## Impact
- Specs: review (new)
- Code: crates/rayhunter-core, crates/dsp-phy, crates/sim-harness, firmware/, panel/
- Docs: README.md, docs/

## Supporting Docs
- `openspec/changes/polish-ship/specs/review/spec.md` — verification requirements
