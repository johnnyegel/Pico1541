# SD Card Mount Freeze & Unresponsiveness Fix — Design Document

## Problem Summary
When an SD card that cannot be read correctly (e.g. unformatted, exFAT, GPT partitioned, slow controller, or corrupted filesystem) is inserted into the Pico1541:
1. The entire user interface hangs completely and becomes unresponsive to all button inputs and display updates.
2. When the SD card is physically removed, the UI immediately resumes normal operation.
3. Users reported that SD cards prepared on a Mac (which commonly defaults to GUID Partition Table / GPT or exFAT) hung on Pico1541, and after removal, the Mac reported the card as unreadable/corrupted and required reformatting.

## Root Cause Analysis

### 1. Tight Infinite Re-Mount Loop in `SdMonitorTask`
In `crates/pico1541-manager/src/tasks/sd_monitor.rs`:
```rust
loop {
    let mut mounted = false;
    {
        let mut storage = self.sd_mutex.lock().await;
        if storage.det_pin.is_low().unwrap_or(false) && storage.fat_fs.is_none() {
            if storage.ensure_mounted().await.is_ok() {
                mounted = true;
            }
        } else if storage.det_pin.is_high().unwrap_or(false) {
            storage.fat_fs = None;
            storage.card_init = false;
            storage.block_dev.reset();
        }
    }
    if !mounted {
        embassy_time::Timer::after(embassy_time::Duration::from_millis(50)).await;
    } else {
        embassy_time::Timer::after(embassy_time::Duration::from_millis(100)).await;
    }
}
```
- Core 1 runs an Embassy cooperative async executor. All manager tasks (`SdMonitorTask`, `KeyboardTask`, `DisplayTask`, `MainMenuTask`, etc.) share this single thread.
- If a card is inserted (`det_pin.is_low()`) and `ensure_mounted()` fails:
  - `storage.fat_fs` remains `None`.
  - There is no failure flag, failure state, or retry limit.
  - `SdMonitorTask` sleeps for only 50ms, then immediately re-acquires `sd_mutex` and calls `ensure_mounted()` again.
  - `ensure_mounted()` performs synchronous, blocking SPI transfers (CMD0, CMD8, ACMD41 with up to 10,000 retries, CMD17 with up to 100,000 retries) which can take hundreds of milliseconds to several seconds per attempt.
  - As a result, `SdMonitorTask` starves all other Embassy tasks on Core 1 for 95%+ of the time. The buttons cannot be sampled and the OLED cannot be refreshed.
- When the card is removed, `det_pin.is_high()` becomes true, `SdMonitorTask` ceases mount attempts, and Core 1 unblocks, explaining why the UI recovers upon card removal.

### 2. Flawed Partition Table Detection in `FatStorage::ensure_mounted`
In `crates/pico1541-manager/src/driver/file_storage.rs`:
- Every FAT boot sector (including unpartitioned "superfloppy" SD cards) ends with `0x55, 0xAA` at bytes 510-511.
- `ensure_mounted` checked `sector0[510] == 0x55 && sector0[511] == 0xAA`, and then unconditionally checked offset 450 (`sector0[446 + 4]`) as a partition type. In superfloppy images, offset 450 is arbitrary x86 bootstrap code. If non-zero, it read bytes 454..458 as an LBA offset, pointing to garbage sectors.
- On macOS, formatting an SD card in Disk Utility defaults to GUID Partition Table (GPT). The protective MBR has partition type `0xEE` at offset 450 and LBA start `1`. `ensure_mounted` treated LBA 1 (the GPT Header) as the FAT partition start, causing `FileSystem::new` to fail every time.
- If reading sector 0 failed (`raw_dev.read(&mut sector0).is_err()`), `ensure_mounted` did not abort early; instead, it fell through to sector 0 and invoked `FileSystem::new`, initiating a second redundant failing read cycle.

### 3. Suboptimal SPI Initialization and Polling in `blockdevsdcard.rs`
In `crates/pico1541-rp-common/src/driver/blockdevsdcard.rs`:
- `SdCard::init` ran the ACMD41 loop for 10,000 iterations with **zero delay** between attempts. The SD physical layer specification requires delaying between ACMD41 polls (e.g. 10ms) with a 1-second overall timeout. Without delays, slow-initializing cards exhaust retries or get stuck in transient states.
- `wait_not_busy` spun for 100,000 iterations. At 400kHz SPI, a stuck MISO line blocked for 2 seconds per command.
- In `read_block`, data token polling spun for 100,000 iterations and did not recognize error tokens (`0b0000_xxxx`), causing long lockups on read failure.
- When the device hung, continuous SPI transactions kept CS LOW and signals pulsing. Removing the card under active clock/data drive caused contact bounce and flash controller / FTL corruption, rendering the card unreadable on Mac.

### 4. Read-Only Protection for Emulated Drive Storage
Pico1541 only reads disk images and programs from the SD card. Emulator settings are saved to on-board flash via littlefs.
However, `SdBlockIo` implemented `fatfs::Write` with physical CMD24 write commands. Making `SdBlockIo::write` reject write operations ensures physical blocks on the SD card can never be modified or corrupted by any firmware operation.

## Architecture & Proposed Solution

```
+---------------------------------------------------------------------------------------+
| Core 1: Manager & UI (Embassy Async Executor)                                         |
|                                                                                       |
|  +--------------------+    Card Inserted    +--------------------------------------+  |
|  |   SdMonitorTask    | -----------------> |       FatStorage::ensure_mounted     |  |
|  |                    |                     |                                      |  |
|  | - Max 2 attempts   |                     | 1. Read Sector 0 (fail fast on err)  |  |
|  | - If failed:       |                     | 2. Check FAT VBR vs MBR partitions   |  |
|  |   mount_failed=true|                     |    (FAT12/16/32 types: 01,04,06,0B,0C)|  |
|  | - Backoff: 500ms   |                     | 3. Reject GPT protective (0xEE) with |  |
|  |   no retry until   |                     |    clear defmt log                   |  |
|  |   card removed     |                     | 4. Attempt FatFs mount               |  |
|  +--------------------+                     +--------------------------------------+  |
|            |                                                    |                     |
|            | No tight busy-loop                                 |                     |
|            v                                                    v                     |
|  +--------------------+                     +--------------------------------------+  |
|  | Keyboard & Display |                     |          SdCard SPI Driver           |  |
|  | Tasks Stay 100%    |                     | - ACMD41: 10ms delay, 100 retries    |  |
|  | Responsive!        |                     | - Fast error token detection         |  |
|  +--------------------+                     | - SdBlockIo: Read-only safe          |  |
|                                             +--------------------------------------+  |
+---------------------------------------------------------------------------------------+
```

### Detailed Design Changes

1. **`SdMonitorTask` (`crates/pico1541-manager/src/tasks/sd_monitor.rs`):**
   - Add `mount_failed: bool` and `retry_count: u8` (limit: 2 attempts).
   - If `ensure_mounted()` succeeds: `mounted = true`, `mount_failed = false`, `retry_count = 0`.
   - If `ensure_mounted()` fails:
     - Increment `retry_count`.
     - If `retry_count >= 2`, set `mount_failed = true`.
   - If `mount_failed` is true, skip calling `ensure_mounted()` until the card is removed.
   - When unmounted or failed, sleep for 500ms before checking the pin again, keeping Core 1 CPU load near 0%.
   - When card is removed (`det_pin.is_high()`), reset all state: `fat_fs = None`, `card_init = false`, `mount_failed = false`, `retry_count = 0`, and call `block_dev.reset()`.

2. **Partition Detection (`crates/pico1541-manager/src/driver/file_storage.rs`):**
   - Fail fast if `raw_dev.read(&mut sector0)` returns `Err`.
   - Distinguish FAT Boot Sector (superfloppy) vs MBR:
     - Check for FAT VBR indicators: `sector0[0]` is `0xEB` or `0xE9`, and bytes per sector (`u16::from_le_bytes([sector0[11], sector0[12]])`) is 512. If so, treat as partition start 0.
     - If MBR (`sector0[510] == 0x55 && sector0[511] == 0xAA`):
       - Scan all 4 partition entries (offsets 446, 462, 478, 494).
       - Look for recognized FAT partition types: `0x01` (FAT12), `0x04` (FAT16), `0x06` (FAT16B), `0x0B` (FAT32 CHS), `0x0C` (FAT32 LBA), `0x0E` (FAT16X).
       - If partition type is `0xEE` (GPT protective), log an explicit error that GPT partitioning is not supported and card should be formatted with MBR.
       - Use the LBA of the first valid FAT partition found. If none found, fallback to sector 0 if sector 0 has a valid FAT signature.

3. **`SdCard` Driver Robustness (`crates/pico1541-rp-common/src/driver/blockdevsdcard.rs`):**
   - In ACMD41 loop: add 10ms delay between attempts (`self.delay.delay_us(10_000)`), with 100 retries (1 second timeout total).
   - Check if `r1 == 0x05` on CMD8 (SDSC v1 card) and use `0x00000000` argument for ACMD41 instead of `0x40000000`.
   - In `read_block`: detect SD error tokens (`token & 0xE0 == 0`) and fail immediately rather than waiting 100,000 retries.
   - In `SdBlockIo::write`: return `Err(fatfs::Error::Io(()))` to ensure the physical SD card is strictly read-only and cannot be corrupted.

4. **UI Behavior Verification:**
   - In `home::run_main_menu`, when `storage.is_available().await` is false, it already renders `SD Card (X)`.
   - The user can navigate to "Settings" or "Internal" without any lag or freeze.
