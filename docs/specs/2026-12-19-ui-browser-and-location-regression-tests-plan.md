# UI Browser & Last-Location Regression Tests Plan

**Date:** 2026-12-19  
**Goal:** Prevent regressions in file-browser navigation, `ACTIVE_CHILDREN` cache coherence, `LOCATION_CHANGED` handling, and boot-time location persistence/restoration — catching bugs in `cargo test` before flashing RP2350 hardware.

---

## Background: Why the Bug Slipped Past Unit Tests

When fixing the UI double-load / cursor-jump bug, our initial unit tests only exercised the pure function `reconcile_location_change(...)` in isolation. On real hardware, navigating into a subdirectory updated the title while leaving the old directory's file list on screen because:

1. `VirtualDirectoryManager::ensure_block_loaded` read from the global `ACTIVE_CHILDREN` cache without verifying which `(path, use_internal)` owned it.
2. `reconcile_location_change` then suppressed the delayed `LOCATION_CHANGED` signal from `TrackCacheTask::mount_sequence`, which had previously masked the stale first pass (at the cost of reloading the directory and jumping the cursor to 0).

Testing the **integrated async flow** (UI browser + `VirtualDirectoryManager` + `MountControllerTask` + simulated delayed `LOCATION_CHANGED` + multi-directory mock storage + recording display) would have caught this immediately in `cargo test`.

---

## Regression Test Plan

### Phase 1: End-to-End File Browser Navigation (`crates/pico1541-manager/tests/browser_navigation_test.rs`)

Create a reusable test harness with:
- **`TreeMockStorage`**: Implements `FileStorageDriver` backed by an in-memory map of directory paths -> `Vec<FileInfo>`, plus a `list_dir_calls` counter per path so tests can assert exact load counts (catching double-loads!).
- **`RecordingDisplay`**: Implements `DisplayDriver` and records the current screen lines (`title` + rows `1..=5`) and `selected_line` on each `request_redraw()`.

**Test cases:**
1. **`test_enter_subdir_shows_subdir_entries_and_preserves_cursor_on_delayed_location_changed`**
   - Pre-populate `ACTIVE_CHILDREN` for `/` (simulating previous `TrackCacheTask` mount).
   - Start `run_sd_card_menu` at `/`.
   - Send `UiAction::Select` on `GAMES/`, then immediately send `UiAction::ScrollDown` twice.
   - Fire a delayed `LOCATION_CHANGED` (simulating `TrackCacheTask::mount_sequence` finishing ~400ms later).
   - **Assert:**
     - Display title is `GAMES` and rendered rows are the entries of `/GAMES` (not `/`).
     - Selected cursor remains at index 2 after `LOCATION_CHANGED` (no jump to 0).
     - `TreeMockStorage` was not queried a second time for `/GAMES` on the echo `LOCATION_CHANGED`.
2. **`test_back_navigation_restores_parent_entries_and_cursor_stack`**
   - Start at `/`, scroll down to index 2 (`GAMES/`), enter `GAMES/`, then send `UiAction::Back` and fire delayed `LOCATION_CHANGED`.
   - **Assert:** Display shows `/` entries and cursor is restored to index 2 (not reset to 0).
3. **`test_mount_and_unmount_disk_image_preserves_cursor`**
   - Scroll to `ELITE.D64` at index 1, press `Select`, fire delayed `LOCATION_CHANGED`.
   - **Assert:** Row shows `*ELITE.D64` and cursor remains at index 1.
   - Press `Select` again to unmount, fire delayed `LOCATION_CHANGED`.
   - **Assert:** `*` marker is cleared and cursor remains at index 1.
4. **`test_external_cd_commands_sync_browser`**
   - While browsing `/GAMES` at index 2:
     - External `DriveLocation::DiskImage("/GAMES/ELITE.D64")` + `LOCATION_CHANGED` -> `*ELITE.D64` appears, cursor stays at 2.
     - External `DriveLocation::VirtualDirectory("/GAMES")` + `LOCATION_CHANGED` -> `*` clears, cursor stays at 2.
     - External `DriveLocation::VirtualDirectory("/DEMOS")` + `LOCATION_CHANGED` -> switches to `/DEMOS`, renders `/DEMOS` entries, resets cursor to 0.
     - External `DriveLocation::Root` or switched `use_internal` + `LOCATION_CHANGED` -> returns `PageState::MainMenu`.
5. **`test_empty_subdirectory_and_back`**
   - Enter an empty subdirectory -> renders `"No files found"` -> press `Back` -> restores parent directory entries and cursor.

---

### Phase 2: `ACTIVE_CHILDREN` Ownership & Cache Coherence (`crates/pico1541-manager/tests/menu_test.rs`)

Expand the cache-ownership tests alongside the existing `test_virtual_directory_manager_ignores_stale_active_children_for_other_dir`:
1. **`test_active_children_owner_isolates_sd_vs_internal`**: Cache owned by `("/", false)` (SD) is ignored when browsing `("/", true)` (Internal).
2. **`test_active_children_owner_case_insensitive_match`**: Cache owned by `("/GAMES", false)` is used when browsing `"/games"`.
3. **`test_mount_controller_clears_active_children_owner_on_mount_and_unmount`**: Verify `MountControllerTask` clears both `ACTIVE_CHILDREN` and `ACTIVE_CHILDREN_OWNER` on `InternalCommand::Mount` and `InternalCommand::Unmount`.

---

### Phase 3: Boot Location Restoration (`crates/pico1541-manager/tests/boot_restore_test.rs`)

Test `MainMenuTask::restore_initial_location` (either by making a thin helper method `pub` or driving `MainMenuTask` with mock drivers and a 0ms/mocked timer):
1. **`test_restore_root_returns_main_menu`**: Saved `DriveLocation::Root` -> returns `PageState::MainMenu`.
2. **`test_restore_existing_sd_directory`**: Saved `VirtualDirectory("/GAMES", false)` with SD available and `/GAMES` present -> sends `MountPayload::VirtualDirectory("/GAMES", false)` and returns `PageState::SdCardMenu`.
3. **`test_restore_existing_d64_and_g64`**:
   - Saved `DiskImage("/GAMES/ELITE.D64", false)` -> sends `MountPayload::D64`.
   - Saved `DiskImage("/GAMES/DEMO.G64", false)` -> sends `MountPayload::G64` (including lowercase `.g64`).
4. **`test_restore_deleted_disk_image_falls_back_to_parent_dir`**: Saved `DiskImage("/GAMES/MISSING.D64", false)` where `/GAMES` still exists -> sends `MountPayload::VirtualDirectory("/GAMES", false)`.
5. **`test_restore_deleted_directory_falls_back_to_storage_root`**:
   - Saved SD `VirtualDirectory("/DELETED", false)` -> falls back to `"/"`.
   - Saved Internal `VirtualDirectory("/files/DELETED", true)` -> falls back to `"/files"`.
6. **`test_restore_sd_unavailable_falls_back_to_main_menu`**: Saved SD location when `storage.is_available()` stays `false` -> returns `PageState::MainMenu` cleanly without sending `Mount`.

---

### Phase 4: `MountControllerTask` Persistence Emission (`crates/pico1541-manager/tests/mount_manager_integration.rs`)

Add tests verifying `MountControllerTask::with_settings_tx(...)`:
1. **`test_mount_controller_emits_save_last_location_on_change`**:
   - `Mount(VirtualDirectory)` -> emits `SettingsCommand::SaveLastLocation(VirtualDirectory)`.
   - `Mount(D64)` -> emits `SettingsCommand::SaveLastLocation(DiskImage)`.
   - `Unmount` -> emits `SettingsCommand::SaveLastLocation(Root)`.
2. **`test_mount_controller_skips_duplicate_save_last_location`**:
   - Sending the exact same `Mount(VirtualDirectory("/GAMES", false))` twice only emits one `SaveLastLocation`.
3. **`test_mount_controller_emits_save_last_location_on_cd`**:
   - C64 `InternalCommand::Cd(...)` changing directory emits `SaveLastLocation` with the resolved path.

---

### Phase 5: Settings Save Dispatch & Debounce Behavior (`crates/pico1541-manager/tests/sound_settings_test.rs` or `settings_save_test.rs`)

1. **`test_settings_save_task_dispatches_save_last_location`**:
   - Extend the mock `SettingsDriver` test to verify `SettingsSaveTask` forwards `SettingsCommand::SaveLastLocation` to `SettingsDriver::save_last_location`.
2. **Optional refactor for debounce unit testing**:
   - Extract the debounce/coalesce + deduplication state machine from `crates/pico1541-rp-common/src/tasks/settings.rs` into a small `no_std` helper in `pico1541-manager` so host `cargo test` can verify:
     - Multiple rapid `SaveLastLocation` commands coalesce into a single write of the final location.
     - A `SaveLastLocation` identical to `initial_location` (e.g., right after boot restore) triggers zero flash writes.
     - A non-location command (e.g., `SaveDriveId`) arriving during the debounce window flushes the pending location and processes the command without dropping either.

---

## Implementation Order & Verification

1. Create a feature branch (e.g. `test/ui-browser-and-location-regression-tests`).
2. Implement Phases 1–4 first (highest value, zero production code churn except minimal `pub` visibility if needed for `restore_initial_location`).
3. Implement Phase 5 (and optionally extract the debounce helper).
4. Verify:
   - `cargo test` passes with zero warnings.
   - `cargo build --package pico1541-rp2350 --target thumbv8m.main-none-eabihf --release` builds cleanly with zero warnings.
