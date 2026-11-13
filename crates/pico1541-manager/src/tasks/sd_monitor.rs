use embassy_sync::blocking_mutex::raw::RawMutex;
use embassy_sync::mutex::Mutex;
use embedded_hal::digital::InputPin;

use crate::driver::file_storage::FatStorage;

use crate::driver::ResettableBlockDevice;

pub struct SdMonitorTask<M, B, Det>
where
    M: RawMutex + 'static,
    B: fatfs::Read
        + fatfs::Write
        + fatfs::Seek
        + ResettableBlockDevice
        + Send
        + Sync
        + Clone
        + 'static,
    Det: InputPin + Send + 'static,
{
    sd_mutex: &'static Mutex<M, FatStorage<B, Det>>,
    mount_failed: bool,
    retry_count: u8,
}

impl<M, B, Det> SdMonitorTask<M, B, Det>
where
    M: RawMutex + 'static,
    B: fatfs::Read
        + fatfs::Write
        + fatfs::Seek
        + ResettableBlockDevice
        + Send
        + Sync
        + Clone
        + 'static,
    Det: InputPin + Send + 'static,
{
    pub fn new(sd_mutex: &'static Mutex<M, FatStorage<B, Det>>) -> Self {
        Self {
            sd_mutex,
            mount_failed: false,
            retry_count: 0,
        }
    }

    pub fn is_mount_failed(&self) -> bool {
        self.mount_failed
    }

    pub fn retry_count(&self) -> u8 {
        self.retry_count
    }

    pub async fn step(&mut self) -> u64 {
        let mut is_mounted = false;
        {
            let mut storage = self.sd_mutex.lock().await;
            let card_present = storage.det_pin.is_low().unwrap_or(false);

            if card_present {
                if storage.fat_fs.is_none() && !self.mount_failed {
                    match storage.ensure_mounted().await {
                        Ok(_) => {
                            self.mount_failed = false;
                            self.retry_count = 0;
                            is_mounted = true;
                        }
                        Err(_) => {
                            self.retry_count += 1;
                            if self.retry_count >= 2 {
                                self.mount_failed = true;
                                #[cfg(feature = "defmt")]
                                defmt::warn!("SD: Mount failed after retries; backing off until card is re-inserted.");
                            }
                        }
                    }
                } else if storage.fat_fs.is_some() {
                    is_mounted = true;
                }
            } else {
                // Card removed
                if storage.fat_fs.is_some()
                    || storage.card_init
                    || self.mount_failed
                    || self.retry_count > 0
                {
                    storage.fat_fs = None;
                    storage.card_init = false;
                    storage.volume_label = None;
                    storage.block_dev.reset();
                    self.mount_failed = false;
                    self.retry_count = 0;
                    #[cfg(feature = "defmt")]
                    defmt::info!("SD: Card removed.");
                }
            }
        }

        if is_mounted {
            250
        } else if self.mount_failed {
            500
        } else {
            100
        }
    }

    pub async fn run(&mut self) {
        loop {
            let delay_ms = self.step().await;
            embassy_time::Timer::after(embassy_time::Duration::from_millis(delay_ms)).await;
        }
    }
}
