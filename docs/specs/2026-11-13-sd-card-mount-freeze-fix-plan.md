# SD Card Mount Freeze & Unresponsiveness Fix — Implementation Plan

## Proposed Changes

### 1. `pico1541-manager`: Update `SdMonitorTask` (`crates/pico1541-manager/src/tasks/sd_monitor.rs`)
- Add fields to `SdMonitorTask`:
  - `mount_failed: bool`
  - `retry_count: u8`
- On each loop:
  - If card is present (`det_pin.is_low()`):
    - If `fat_fs.is_none()` and `!self.mount_failed`:
      - Call `storage.ensure_mounted().await`.
      - If Ok: `self.mount_failed = false`, `self.retry_count = 0`.
      - If Err:
        - `self.retry_count += 1`.
        - If `self.retry_count >= 2`: `self.mount_failed = true`.
    - If `self.mount_failed`:
      - Do not call `ensure_mounted()`. Sleep for 500ms to yield Core 1 CPU entirely to other tasks.
  - If card is removed (`det_pin.is_high()`):
    - Reset `storage.fat_fs = None`, `storage.card_init = false`, `storage.block_dev.reset()`.
    - Reset `self.mount_failed = false`, `self.retry_count = 0`.
    - Sleep for 250ms.
  - If mounted:
    - Sleep for 250ms.

### 2. `pico1541-manager`: Improve Partition & Boot Sector Handling (`crates/pico1541-manager/src/driver/file_storage.rs`)
- In `ensure_mounted()`:
  - If `raw_dev.read(&mut sector0)` fails:
    - Return `Err(ManagerError::Io)` immediately instead of defaulting to sector 0 and trying again.
  - Check whether sector 0 is a FAT VBR (superfloppy):
    - Conditions: `(sector0[0] == 0xEB || sector0[0] == 0xE9)` AND `sector0[510] == 0x55 && sector0[511] == 0xAA` AND bytes_per_sector == 512.
    - If superfloppy: `partition_start = 0`.
  - Otherwise, if sector 0 has MBR signature `0x55, 0xAA`:
    - Scan partition table entries 0..4 (offsets `446 + i * 16`):
      - Check partition type.
      - If `part_type == 0xEE`: log warning that GPT partition table was found.
      - Recognized FAT types: `0x01` (FAT12), `0x04` (FAT16), `0x06` (FAT16B), `0x0B` (FAT32 CHS), `0x0C` (FAT32 LBA), `0x0E` (FAT16X).
      - If a FAT type is found, read LBA start from offset `446 + i * 16 + 8..+12`.
      - If non-zero, select this partition start.
    - If no recognized FAT partition found:
      - Default `partition_start = 0` only if sector 0 has FAT BPB characteristics; otherwise return `Err(ManagerError::Io)`.
  - If `FileSystem::new` fails:
    - Set `self.fat_fs = None`, `self.card_init = false`.
    - Return `Err(ManagerError::Io)`.

### 3. `pico1541-rp-common`: SD Card SPI Driver Robustness (`crates/pico1541-rp-common/src/driver/blockdevsdcard.rs`)
- In `SdCard::init`:
  - CMD8: Track whether card returned `0x01` (v2+) or `0x05` (v1/SDSC).
  - ACMD41 loop:
    - Set argument to `0x40000000` (HCS) only if v2+ card; otherwise `0x00000000`.
    - Loop max 100 iterations.
    - Add `self.delay.delay_us(10_000)` (10ms) per iteration.
    - If `r1 != 0x01 && r1 != 0x00`: fail fast.
  - `wait_not_busy`:
    - Reduce loop retry count to 10,000, avoiding 2-second deadlocks when MISO is held low.
  - In `read_block`:
    - Check token: if token is error token (`(res[0] & 0xE0) == 0 && res[0] != 0`), abort immediately with `SdError::CommandError(res[0])`.
- In `SdBlockIo::write`:
  - Return `Err(fatfs::Error::Io(()))` to guarantee physical write protection.

### 4. Verification & Testing
- Unit tests for:
  - `SdMonitorTask`:
    - Card insertion with failing mount stops after 2 retries and does not re-attempt while card remains inserted.
    - Card removal resets failed state, and subsequent re-insertion allows fresh mount attempt.
  - Partition detection:
    - Superfloppy (FAT VBR at sector 0) correctly detected as partition start 0.
    - MBR with FAT32 partition 1 (LBA 2048) correctly detected.
    - MBR with FAT32 partition 2 correctly detected.
    - MBR with GPT protective (0xEE) correctly rejected.
    - Read sector 0 error fails fast without falling through.
- Run `cargo test` across all crates.
- Build `--release` for `rp2350` target.
- Run code review via reviewer subagent.
