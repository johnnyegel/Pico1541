use embassy_futures::select::{select, Either};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use heapless::String;
use pico1541_common::sound::SoundSettings;
use pico1541_common::DriveLocation;
use pico1541_manager::driver::SettingsDriver;
use pico1541_manager::tasks::settings_save::{LocationSaveState, SettingsSaveTask};
use pico1541_manager::SettingsCommand;

#[no_mangle]
fn _embassy_time_now() -> u64 {
    0
}

#[no_mangle]
fn _embassy_time_schedule_wake(_at: u64, _waker: &core::task::Waker) {}

fn dir(path: &str) -> DriveLocation {
    DriveLocation::VirtualDirectory {
        path: String::try_from(path).unwrap(),
        use_internal: false,
    }
}

fn image(path: &str) -> DriveLocation {
    DriveLocation::DiskImage {
        path: String::try_from(path).unwrap(),
        use_internal: false,
    }
}

#[test]
fn test_location_save_state_coalesces_rapid_commands() {
    let initial = DriveLocation::Root;
    let mut state = LocationSaveState::new(initial);
    assert!(!state.is_pending());

    state.begin(dir("/GAMES"));
    assert!(state.is_pending());
    state.coalesce(dir("/GAMES/DEMOS"));
    state.coalesce(image("/GAMES/DEMOS/ELITE.D64"));

    assert_eq!(
        state.finish_debounce(),
        Some(image("/GAMES/DEMOS/ELITE.D64")),
        "Only the final location of a burst must be written"
    );
    assert_eq!(state.finish_debounce(), None);
    assert_eq!(state.last_saved(), &image("/GAMES/DEMOS/ELITE.D64"));
}

#[test]
fn test_location_save_state_skips_initial_location() {
    let initial = dir("/GAMES");
    let mut state = LocationSaveState::new(initial.clone());

    state.begin(initial.clone());
    assert_eq!(
        state.finish_debounce(),
        None,
        "Saving the already-persisted boot location must trigger zero writes"
    );
    assert_eq!(state.finish_debounce(), None);

    state.begin(initial);
    assert_eq!(state.finish_debounce(), None);
}

#[test]
fn test_location_save_state_flushes_for_non_location_command() {
    let mut state = LocationSaveState::new(DriveLocation::Root);
    state.begin(dir("/GAMES"));

    let (save, command) = state.finish_for_command(SettingsCommand::SaveDriveId(9));
    assert_eq!(save, Some(dir("/GAMES")));
    assert_eq!(command, SettingsCommand::SaveDriveId(9));
    assert!(!state.is_pending());

    // The flushed location becomes the new last-saved location.
    state.begin(dir("/GAMES"));
    assert_eq!(state.finish_debounce(), None);
}

struct MockSettingsDriver {
    saved_location: std::sync::Arc<std::sync::Mutex<Option<DriveLocation>>>,
}

impl SettingsDriver for MockSettingsDriver {
    async fn save_drive_id(&mut self, _: u8) {}
    async fn save_boot_rom(&mut self, _: &str) {}
    async fn delete_rom(&mut self, _: &str) {}
    async fn install_rom_start(&mut self, _: &str, _: u32, _: u32) {}
    async fn install_rom_chunk(&mut self, _: &[u8]) {}
    async fn install_rom_finish(&mut self) {}
    async fn load_rom_to_memory(&mut self, _: &str) {}
    async fn save_sound_settings(&mut self, _settings: &SoundSettings) {}
    async fn save_last_location(&mut self, location: &DriveLocation) {
        *self.saved_location.lock().unwrap() = Some(location.clone());
    }
}

#[test]
fn test_settings_save_task_dispatches_save_last_location() {
    pollster::block_on(async {
        static CHANNEL: Channel<CriticalSectionRawMutex, SettingsCommand, 8> = Channel::new();
        let saved_location = std::sync::Arc::new(std::sync::Mutex::new(None));
        let driver = MockSettingsDriver {
            saved_location: saved_location.clone(),
        };
        let mut task = SettingsSaveTask::new(driver, CHANNEL.receiver());

        let target = image("/GAMES/ELITE.D64");
        let task_runner = task.run();
        let test_logic = async {
            CHANNEL
                .send(SettingsCommand::SaveLastLocation(target.clone()))
                .await;
            while saved_location.lock().unwrap().is_none() {
                embassy_futures::yield_now().await;
            }
            assert_eq!(*saved_location.lock().unwrap(), Some(target));
        };

        match select(task_runner, test_logic).await {
            Either::First(_) => panic!("Task exited unexpectedly"),
            Either::Second(_) => {}
        }
    });
}
