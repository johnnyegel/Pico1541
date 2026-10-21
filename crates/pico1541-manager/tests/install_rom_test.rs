use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use pico1541_manager::driver::{DisplayDriver, FileInfo, FileStorageDriver};
use pico1541_manager::storage::MemoryStorage;
use pico1541_manager::tasks::ui::browser::install_rom_from_sd;
use pico1541_manager::SettingsCommand;

static TIME_NOW: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[no_mangle]
fn _embassy_time_now() -> u64 {
    TIME_NOW.load(core::sync::atomic::Ordering::Acquire)
}

#[no_mangle]
fn _embassy_time_schedule_wake(at: u64, waker: &core::task::Waker) {
    TIME_NOW.fetch_max(at, core::sync::atomic::Ordering::AcqRel);
    waker.wake_by_ref();
}

struct MockDisplay;

impl DisplayDriver for MockDisplay {
    async fn clear(&mut self) {}
    async fn print(&mut self, _line: u8, _text: &str) {}
    async fn print_large(&mut self, _line: u8, _text: &str) {}
    async fn update(&mut self) {}
    async fn redraw(&mut self) {}
    fn request_redraw(&mut self) {}
    fn is_dirty(&self) -> bool {
        false
    }
}

struct MockFileStorage {
    data: &'static [u8],
}

impl FileStorageDriver for MockFileStorage {
    type File = MemoryStorage<'static>;

    async fn is_available(&self) -> bool {
        true
    }

    async fn list_dir(
        &mut self,
        _path: &str,
        _cb: impl FnMut(FileInfo),
    ) -> Result<(), pico1541_manager::formats::Error> {
        Ok(())
    }

    async fn open_file(&mut self, _path: &str) -> Result<(), pico1541_manager::formats::Error> {
        Ok(())
    }

    fn open_file_handle(&self, _path: &str) -> Self::File {
        MemoryStorage::new(self.data)
    }
}

#[test]
fn test_install_rom_from_sd_single_bank() {
    pollster::block_on(async {
        static CHANNEL: Channel<CriticalSectionRawMutex, SettingsCommand, 8> = Channel::new();

        static FILE_DATA: [u8; 16384] = {
            let mut data = [0u8; 16384];
            let mut i = 0;
            while i < 16384 {
                data[i] = (i % 251) as u8;
                i += 1;
            }
            data
        };

        let mut storage = MockFileStorage { data: &FILE_DATA };
        let mut display = MockDisplay;

        let sender = CHANNEL.sender();
        let install_future = install_rom_from_sd(
            &mut display,
            &mut storage,
            &sender,
            "/",
            "1541-II.bin",
            1,
            1,
        );

        let receiver_future = async {
            let start = CHANNEL.receive().await;
            match start {
                SettingsCommand::InstallRomStart {
                    filename,
                    size,
                    offset,
                } => {
                    assert_eq!(filename.as_str(), "1541-II.bin");
                    assert_eq!(size, 16384);
                    assert_eq!(offset, 0);
                }
                other => panic!("Expected InstallRomStart, got {:?}", other),
            }

            let mut received_bytes = std::vec::Vec::new();
            loop {
                match CHANNEL.receive().await {
                    SettingsCommand::InstallRomChunk(chunk) => {
                        received_bytes.extend_from_slice(&chunk);
                    }
                    SettingsCommand::InstallRomFinish => {
                        break;
                    }
                    other => panic!("Expected InstallRomChunk or Finish, got {:?}", other),
                }
            }

            assert_eq!(received_bytes.len(), 16384);
            assert_eq!(&received_bytes[..], &FILE_DATA[..]);
        };

        embassy_futures::join::join(install_future, receiver_future).await;
    });
}

#[test]
fn test_install_rom_from_sd_multi_bank() {
    pollster::block_on(async {
        static CHANNEL: Channel<CriticalSectionRawMutex, SettingsCommand, 8> = Channel::new();

        static FILE_DATA: [u8; 32768] = {
            let mut data = [0u8; 32768];
            let mut i = 0;
            while i < 32768 {
                data[i] = (i % 241) as u8;
                i += 1;
            }
            data
        };

        let mut storage = MockFileStorage { data: &FILE_DATA };
        let mut display = MockDisplay;

        // Install Bank 2
        let sender = CHANNEL.sender();
        let install_future = install_rom_from_sd(
            &mut display,
            &mut storage,
            &sender,
            "/",
            "jiffydos.bin",
            2,
            2,
        );

        let receiver_future = async {
            let start = CHANNEL.receive().await;
            match start {
                SettingsCommand::InstallRomStart {
                    filename,
                    size,
                    offset,
                } => {
                    assert_eq!(filename.as_str(), "jiffydos-B2.bin");
                    assert_eq!(size, 16384);
                    assert_eq!(offset, 0);
                }
                other => panic!("Expected InstallRomStart, got {:?}", other),
            }

            let mut received_bytes = std::vec::Vec::new();
            loop {
                match CHANNEL.receive().await {
                    SettingsCommand::InstallRomChunk(chunk) => {
                        received_bytes.extend_from_slice(&chunk);
                    }
                    SettingsCommand::InstallRomFinish => {
                        break;
                    }
                    other => panic!("Expected InstallRomChunk or Finish, got {:?}", other),
                }
            }

            assert_eq!(received_bytes.len(), 16384);
            assert_eq!(&received_bytes[..], &FILE_DATA[16384..32768]);
        };

        embassy_futures::join::join(install_future, receiver_future).await;
    });
}
