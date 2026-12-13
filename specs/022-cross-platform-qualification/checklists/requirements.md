# Requirements checklist: 022-cross-platform-qualification

| ID | Requirement | Task coverage | Status |
|----|-------------|---------------|--------|
| FR-001 | Dated matrix under docs/readiness | T004, T008–T011 | met — `docs/readiness/PLATFORM_MATRIX.md` (2026-12-13) |
| FR-002 | Distribution ≠ runtime | T008, T009 | met — eight archive rows, runtime cells separate |
| FR-003 | Native/VM required for pass | T012–T015, rules in matrix | met — no cell marked pass; cross-compile and cargo CI labeled non-qualifying |
| FR-004 | Packaged digest preferred | T003, T012 | met — gnu/musl x64 archive and binary digests recorded; shapes NOT-RUN |
| FR-005 | WSL2 distinct cell | T010 | met — separate rows from Windows-native; both NOT-RUN |
| FR-006 | Core config shapes | T007, T012–T013 | met as NOT-RUN — no container runtime; script exits 2 |
| FR-007 | Extended surfaces | T020 | met — each surface NOT-RUN with a cause |
| FR-008 | Podman limitations explicit | T014, T019 | met — GPU unsupported, BuildKit refused, socket prerequisite, TCP-only forward |
| FR-009 | Windows Podman assessment | T011 | met — preview only; #773 and #774 both closed; lane stays non-required |
| FR-010 | Support tiers match evidence | T017–T019 | met — no "supported" claim; README aligned |
| FR-011 | LEDGER updates | T025 | met — tasks 10, 25, 26, 33 and G05 updated in place |
| FR-012 | Remo record | T022–T024 | met as NOT-RUN/blocker — pin checked; live surfaces not run; no Remo spec copy |
| FR-013 | Bug→scenario before fix | T012–T014 notes | met — no product defect reproduced (runtime absent); no Rust change |
| FR-014 | No unauthorized publish | T029 | met — no tag, no release, no Remo announcement |
| FR-015 | Qualify scripts cleanup | T007 | met — `scripts/qualify/run-shapes.sh` traps `down --remove` (plain `down` only stops) and removes the temp dir; missing runtime exits 2 with JSON `NOT-RUN` and creates nothing; a Podman socket gap with no failed command is top-level `NOT-RUN` (exit 2), not a product fail |
| SC-001 | Primary cells complete | T009, T012–T015 | met — every primary cell is NOT-RUN with a cause; none empty |
| SC-002 | Supported⇒pass mapping | T017–T018 | met — supported claims removed; allowed tiers are unverified or preview |
| SC-003 | Win Podman / GPU honesty | T011, T019 | met — preview and unsupported, including in README |
| SC-004 | Core shapes on available primaries | T012–T013 | met — no primary runtime was available; recorded NOT-RUN, not pass |
| SC-005 | Task 33 Remo | T022–T023 | met — LEDGER row cites Remo SHA, pin, command, and NOT-RUN |
| SC-006 | LEDGER schema | T025 | met — status/result vocabulary unchanged; commands and environments filled |
| SC-007 | No unauthorized tag/publish | T029 | met |
