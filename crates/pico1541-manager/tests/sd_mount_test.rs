use pico1541_manager::driver::file_storage::detect_partition_start;
use pico1541_manager::formats::Error as ManagerError;

#[test]
fn test_detect_superfloppy_fat_vbr() {
    let mut sector0 = [0u8; 512];
    sector0[510] = 0x55;
    sector0[511] = 0xAA;
    // FAT jump instruction
    sector0[0] = 0xEB;
    sector0[1] = 0x58;
    sector0[2] = 0x90;
    // Bytes per sector = 512 (little endian: 0x00, 0x02)
    sector0[11] = 0x00;
    sector0[12] = 0x02;
    // Sectors per cluster = 8
    sector0[13] = 8;

    // Put some non-zero byte at offset 450 (which an older naive parser mistook for part_type)
    sector0[446 + 4] = 0x83;
    sector0[446 + 8] = 0x34;
    sector0[446 + 9] = 0x12;

    let res = detect_partition_start(&sector0);
    assert_eq!(res, Ok(0), "Superfloppy FAT VBR must be detected as partition start 0");
}

#[test]
fn test_detect_mbr_fat32_partition_1() {
    let mut sector0 = [0u8; 512];
    sector0[510] = 0x55;
    sector0[511] = 0xAA;

    // Partition 1 at offset 446:
    // Type 0x0C (FAT32 LBA)
    sector0[446 + 4] = 0x0C;
    // LBA start = 2048 (0x00000800)
    sector0[446 + 8] = 0x00;
    sector0[446 + 9] = 0x08;
    sector0[446 + 10] = 0x00;
    sector0[446 + 11] = 0x00;
    // Sector count = 100,000
    sector0[446 + 12] = 0xA0;
    sector0[446 + 13] = 0x86;
    sector0[446 + 14] = 0x01;
    sector0[446 + 15] = 0x00;

    let res = detect_partition_start(&sector0);
    assert_eq!(res, Ok(2048));
}

#[test]
fn test_detect_mbr_fat16_partition_1() {
    let mut sector0 = [0u8; 512];
    sector0[510] = 0x55;
    sector0[511] = 0xAA;

    // Type 0x06 (FAT16)
    sector0[446 + 4] = 0x06;
    // LBA start = 128
    sector0[446 + 8] = 128;
    sector0[446 + 12] = 10;

    let res = detect_partition_start(&sector0);
    assert_eq!(res, Ok(128));
}

#[test]
fn test_detect_mbr_fat32_partition_2() {
    let mut sector0 = [0u8; 512];
    sector0[510] = 0x55;
    sector0[511] = 0xAA;

    // Partition 1 at offset 446 is Linux native (0x83)
    sector0[446 + 4] = 0x83;
    sector0[446 + 8] = 0x00;
    sector0[446 + 9] = 0x08;
    sector0[446 + 12] = 100;

    // Partition 2 at offset 462 is FAT32 (0x0B)
    let p2 = 446 + 16;
    sector0[p2 + 4] = 0x0B;
    // LBA start = 4096 (0x00001000)
    sector0[p2 + 8] = 0x00;
    sector0[p2 + 9] = 0x10;
    sector0[p2 + 10] = 0x00;
    sector0[p2 + 11] = 0x00;
    sector0[p2 + 12] = 100;

    let res = detect_partition_start(&sector0);
    assert_eq!(res, Ok(4096), "Should find FAT32 on partition 2");
}

#[test]
fn test_detect_mbr_gpt_protective_rejected() {
    let mut sector0 = [0u8; 512];
    sector0[510] = 0x55;
    sector0[511] = 0xAA;

    // Partition 1 at offset 446 is GPT Protective (0xEE)
    sector0[446 + 4] = 0xEE;
    // LBA start = 1
    sector0[446 + 8] = 1;
    sector0[446 + 12] = 0xFF;

    let res = detect_partition_start(&sector0);
    assert_eq!(res, Err(ManagerError::Io), "GPT protective MBR should be explicitly rejected");
}

#[test]
fn test_detect_no_signature_defaults_to_zero() {
    let sector0 = [0u8; 512];
    let res = detect_partition_start(&sector0);
    assert_eq!(res, Ok(0));
}

#[derive(Clone)]
struct MockDetPin {
    is_low: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl embedded_hal::digital::ErrorType for MockDetPin {
    type Error = core::convert::Infallible;
}

impl embedded_hal::digital::InputPin for MockDetPin {
    fn is_high(&mut self) -> Result<bool, Self::Error> {
        Ok(!self.is_low.load(std::sync::atomic::Ordering::SeqCst))
    }
    fn is_low(&mut self) -> Result<bool, Self::Error> {
        Ok(self.is_low.load(std::sync::atomic::Ordering::SeqCst))
    }
}

#[derive(Clone)]
struct MockFailingBlockDev {
    reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    resets: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl fatfs::IoBase for MockFailingBlockDev {
    type Error = fatfs::Error<()>;
}

impl fatfs::Read for MockFailingBlockDev {
    fn read(&mut self, _buf: &mut [u8]) -> Result<usize, Self::Error> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(fatfs::Error::Io(()))
    }
}

impl fatfs::Write for MockFailingBlockDev {
    fn write(&mut self, _buf: &[u8]) -> Result<usize, Self::Error> {
        Err(fatfs::Error::Io(()))
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl fatfs::Seek for MockFailingBlockDev {
    fn seek(&mut self, _pos: fatfs::SeekFrom) -> Result<u64, Self::Error> {
        Ok(0)
    }
}

impl pico1541_manager::driver::ResettableBlockDevice for MockFailingBlockDev {
    fn reset(&mut self) {
        self.resets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn test_sd_monitor_task_mount_failure_backoff() {
    use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
    use embassy_sync::mutex::Mutex;
    use pico1541_manager::driver::file_storage::FatStorage;
    use pico1541_manager::tasks::SdMonitorTask;
    use pollster::block_on;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    let pin_low = Arc::new(AtomicBool::new(true)); // Card inserted
    let pin = MockDetPin {
        is_low: pin_low.clone(),
    };

    let reads = Arc::new(AtomicUsize::new(0));
    let resets = Arc::new(AtomicUsize::new(0));
    let block_dev = MockFailingBlockDev {
        reads: reads.clone(),
        resets: resets.clone(),
    };

    let storage = FatStorage::new(block_dev, pin);
    let mutex: &'static _ = Box::leak(Box::new(Mutex::<CriticalSectionRawMutex, _>::new(storage)));
    let mut task = SdMonitorTask::new(mutex);

    // Step 1: First attempt fails
    let delay1 = block_on(task.step());
    assert_eq!(task.retry_count(), 1);
    assert_eq!(task.is_mount_failed(), false);
    assert_eq!(delay1, 100);
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    // Step 2: Second attempt fails -> backoff triggers
    let delay2 = block_on(task.step());
    assert_eq!(task.retry_count(), 2);
    assert_eq!(task.is_mount_failed(), true);
    assert_eq!(delay2, 500);
    assert_eq!(reads.load(Ordering::SeqCst), 2);

    // Step 3: While card remains inserted and mount_failed=true, no further read attempts occur
    let delay3 = block_on(task.step());
    assert_eq!(task.is_mount_failed(), true);
    assert_eq!(delay3, 500);
    assert_eq!(reads.load(Ordering::SeqCst), 2, "Must not retry read while mount_failed");

    // Step 4: Card is removed
    pin_low.store(false, Ordering::SeqCst);
    let delay4 = block_on(task.step());
    assert_eq!(task.is_mount_failed(), false, "Removal resets mount_failed");
    assert_eq!(task.retry_count(), 0);
    assert_eq!(resets.load(Ordering::SeqCst), 1);
    assert_eq!(delay4, 100);

    // Step 5: Card is re-inserted -> allows fresh attempt
    pin_low.store(true, Ordering::SeqCst);
    let _delay5 = block_on(task.step());
    assert_eq!(task.retry_count(), 1);
    assert_eq!(reads.load(Ordering::SeqCst), 3, "Re-insertion allows fresh attempt");

    // Step 6: Pulling card after only 1 failed attempt resets retry_count immediately
    pin_low.store(false, Ordering::SeqCst);
    let _ = block_on(task.step());
    assert_eq!(task.retry_count(), 0, "Removal after single failure must reset retry_count");
}
