# Pico1541 Host Regression Suite Plan (Inspired by `picod64/host/*.sh`)

**Date:** 2026-12-19  
**Reference:** `temp/picod64/host/` (`check.sh`, `run.sh`, `equiv.sh`, `mutate.sh`, `f4c.sh`, `f6.sh`, `fwtwin.sh`, `linetime.sh`)  
**Related:** [2026-12-19-ui-browser-and-location-regression-tests-plan.md](./2026-12-19-ui-browser-and-location-regression-tests-plan.md)

---

## Current Coverage vs. `picod64` Host Scripts

| `picod64` Script | What It Verifies | Pico1541 Status | Priority |
|---|---|---|---|
| `host/check.sh` | Single fail-fast runner (`set -e`, no exit-code-hiding pipes) running every host check + negative controls + firmware build. | **Missing** (manual `cargo test` + `cargo build --release`). | **P0** |
| `host/run.sh` | Klaus Dormann 6502 functional test + bus-level CPU diff + golden cycle fingerprints. | **Partial** (`racc6502v4/tests/functional.rs` exists but is `#[ignore]`; no `perfect6502` bus diff or golden fingerprints). | **P1** |
| `host/mutate.sh` | **Mutation testing** in a scratch copy: plants 1 bug at a time in VIA6522 / drive mechanics / GCR / swap sensor and requires the test suite to catch every mutant. | **Missing** (no proof that our VIA/6502/mechanics tests actually fail on off-by-one regressions). | **P1** |
| `host/equiv.sh` (`f4b`) | Real 1541 DOS reads all **683 sectors** across all 35 tracks, verifies disk swap (WPSW), and tests D64 error bytes / no-SYNC tracks. | **Partial** (`disk_validation.rs` & `boot.rs` exist, but two `boot.rs` tests are `#[ignore]` and there is no full 683-sector read/swap check). | **P1** |
| `host/fwtwin.sh` | **Firmware Host Twin**: real `FatStorage` on a real FAT32 image (`mkfs.vfat`) + UI + `MountControllerTask` + `TrackCacheTask` + settings persistence across restarts + huge folders (2500 entries) + long filenames (>63 chars) + device ID 8/9/11 + sound output checks. | **Missing** (manager tests use in-memory mocks, not real FAT32 images or full multi-task host twin). | **P0** |
| `host/f4c.sh` / `host/f6.sh` | **Real C64 KERNAL + Real 1541 DOS** over simulated IEC: boundary-size PRG LOADs vs `c1541`, physical disk swap vs. **silent swap negative control**, browse mode `CD:`/`CD←`, missing file (`62`), drive code (`M-W`/`M-E`), and optional `FB64`/`VICE=1` oracle. | **Partial** (`crates/pico1541-emulator/tests/iec.rs` & `fastloader.rs` use scripted IEC helpers, not a real C64 KERNAL ROM). | **P2** |
| `host/linetime.sh` | IEC line-timing sweep against a C64 timing model. | **Missing** (hardware timing is validated manually via logic analyzer scripts in `scripts/`). | **P3** |

---

## Implementation Plan

### Phase 1: Single Fail-Fast Verification Runner (`scripts/check.sh`) — **P0**
Adopt the `picod64/host/check.sh` discipline:
- Create `scripts/check.sh` with `set -euo pipefail` (no silent pipe swallowing).
- Steps run in order:
  1. `cargo test` (all workspace unit + integration tests, including un-ignored Klaus Dormann functional test).
  2. `cargo test --package racc6502v4 --test functional -- --ignored` (or un-ignore it if fast in `--release`).
  3. Sound negative-control check (verifying sound tests fail when stepper knock / motor output is disabled, matching `check.sh` lines 14–15).
  4. Real-FAT32 host twin script (`scripts/fwtwin.sh`, Phase 2).
  5. RP2350 release firmware build (`cargo build --package pico1541-rp2350 --target thumbv8m.main-none-eabihf --release`).
  6. Optional `--mutate` flag to also run `scripts/mutate.sh` (Phase 4).

---

### Phase 2: Real-FAT32 Firmware Host Twin (`scripts/fwtwin.sh` + `pico1541-manager` host test) — **P0**
Adopt the core value of `picod64/host/fwtwin.sh` for Pico1541's Rust architecture:
- Build a host-side integration test binary (or `#[test]` invoked by `scripts/fwtwin.sh`) that mounts a **real FAT32 disk image** (created with `mkfs.vfat` + `mtools`/`fatfs` in a `mktemp -d` scratch dir) through the real `FatStorage` + `StorageWrapper` + `MountControllerTask` + `TrackCacheTask` + `MainMenuTask`/`browser.rs`.
- **Scenarios to verify:**
  1. **Directory browsing & navigation** (from [2026-12-19-ui-browser-and-location-regression-tests-plan.md](./2026-12-19-ui-browser-and-location-regression-tests-plan.md)):
     - Enter subdir, scroll immediately, survive delayed `LOCATION_CHANGED` without cursor jump or double-load.
     - `Back` restores `cursor_stack` and real parent entries.
     - Mount/unmount `.d64` / `.g64` / `.prg` preserves cursor and `*` indicator.
  2. **Settings & last-location persistence across simulated restarts**:
     - Navigate to `/GAMES`, mount `ELITE.D64`, restart the host twin with the same backing settings store -> boots directly into `/GAMES` with `*ELITE.D64` mounted.
     - Delete `ELITE.D64` from the FAT32 image and restart -> falls back cleanly to `/GAMES`.
     - Remove SD card (unavailable) and restart -> falls back cleanly to `MainMenu`.
  3. **Real-world SD card edge cases (borrowed directly from `fwtwin.sh`)**:
     - **Large directory** (e.g. 500–2500 entries): paged browsing forward to the end and back to start without panicking or losing entries.
     - **Long filenames (>63 chars)** and names that share the first 16+ characters (e.g. `Last Ninja ... Disk 1 of 2` vs `Disk 2 of 2`): both listed distinctly and each mounts its own file.
     - **Hidden dot-files** (e.g. `.DS_Store`, `.pico1541.cfg`): never appear in UI or C64 directory listings.
     - **Device ID 8 / 9 / 11**: drive responds on configured ID and ignores other IDs.
     - **Sound output sanity**: motor + stepper events produce non-zero PWM duty; idle produces silence.

---

### Phase 3: Full-Disk 683-Sector Read & Disk-Swap Negative Control (`crates/pico1541-emulator/tests/`) — **P1**
Adopt `equiv.sh` (`f4b`) and `f4c.sh`'s disk-swap checks:
1. **All 683 sectors across tracks 1–35**: Generate a deterministic D64 with `c1541` (or in Rust), boot the real 1541 DOS ROM in `pico1541-emulator`, read every sector across all 35 tracks (testing all 4 speed zones and every stepper transition), and assert byte-for-byte identity.
2. **Physical disk swap vs. silent swap negative control**:
   - Swapping a D64 *with* the optical write-protect sensor toggle (`simulate_disk_swap`) -> 1541 DOS detects the new disk ID and reads files from the new disk.
   - Swapping a D64 *without* toggling the write-protect sensor -> 1541 DOS must **not** notice (negative control proving DOS actually relies on the WP sensor, not a shortcut).
3. **No-SYNC track / weak bits**: Verify the 1541 DOS times out cleanly on a track with no SYNC without hanging the emulator.

---

### Phase 4: Mutation Testing Script (`scripts/mutate.sh`) — **P1**
Adopt `picod64/host/mutate.sh` ("a check that cannot fail proves nothing"):
- Operates strictly on a **private `mktemp -d` copy** of the workspace (never mutating live source files!).
- First runs the baseline test suite and aborts if the baseline is red.
- Plants targeted single-line mutants one at a time in:
  - `crates/pico1541-emulator/src/via6522.rs` (T1 free-run `N+2` -> `N+3`, T1 one-shot off-by-one, T2 latch/read off-by-one, IRQ flag dropped).
  - `crates/racc6502v4/src/cpu.rs` / `opcodes.rs` (CLI 1-instruction IRQ delay, RMW dummy write, page-cross cycle).
  - `crates/pico1541-emulator/src/drivemechanics.rs` (stepper stop off by one half-track, WP sensor never toggling, SOE ignored).
  - `crates/pico1541-manager/src/tasks/ui/browser.rs` & `virtual_directory.rs` (ignoring `ACTIVE_CHILDREN_OWNER`, resetting `cursor = 0` on `LocationChanged`).
- Asserts **every single mutant is caught** by `cargo test` (exits non-zero if any mutant survives).

---

### Phase 5: Real C64 KERNAL End-to-End IEC Harness (`scripts/f4c.sh` / `scripts/f6.sh`) — **P2**
Adopt `picod64/host/f4c.sh` and `f6.sh` when ROMs are available locally (`DOS1541`, `KERNAL`, `BASIC` env vars, skipped cleanly if absent):
- Pair `pico1541-emulator` with a minimal host C64 6502+CIA2 runner executing the real C64 KERNAL over virtual IEC lines.
- Verify:
  - `LOAD"$",8` and `LOAD` of boundary-size PRGs (1, 252, 253, 254, 508, 9KB, 30KB) match `c1541` byte-for-byte.
  - Browse mode: `CD:folder`, `CD←`, `CD:disk.d64`, missing file (`62 FILE NOT FOUND`), and `M-W`/`M-E` fastloader handoff.
  - Optional `VICE=1` oracle comparison against `x64sc -drive8truedrive`.

---

## Recommended Rollout Order

1. **First:** `scripts/check.sh` (Phase 1) + UI/browser/boot-restore tests ([2026-12-19-ui-browser-and-location-regression-tests-plan.md](./2026-12-19-ui-browser-and-location-regression-tests-plan.md)).
2. **Second:** `scripts/mutate.sh` (Phase 4) on VIA6522, 6502, drive mechanics, and browser cache ownership — immediately validates that our existing tests actually catch real bugs.
3. **Third:** `scripts/fwtwin.sh` (Phase 2) with real FAT32 images (large folders, >63-char names, restart persistence).
4. **Fourth:** Full 683-sector + disk-swap negative control (Phase 3), and optionally the C64 KERNAL IEC harness (Phase 5).
