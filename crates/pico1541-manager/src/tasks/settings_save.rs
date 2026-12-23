use crate::driver::SettingsDriver;
use crate::SettingsCommand;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Receiver;
use pico1541_common::DriveLocation;

/// Debounce and deduplication state machine for `SaveLastLocation` flash writes.
///
/// Rapid navigation commands are coalesced while the debounce window is open, and
/// a location identical to the last persisted one (for example right after a boot
/// restore) is skipped without writing flash.
pub struct LocationSaveState {
    last_saved: DriveLocation,
    pending: Option<DriveLocation>,
}

impl LocationSaveState {
    /// Creates a new state machine seeded with the location already on flash.
    pub fn new(initial: DriveLocation) -> Self {
        Self {
            last_saved: initial,
            pending: None,
        }
    }

    /// Starts a debounce burst with the first `SaveLastLocation` location.
    pub fn begin(&mut self, location: DriveLocation) {
        self.pending = Some(location);
    }

    /// Replaces the pending location with a newer one received during the window.
    pub fn coalesce(&mut self, location: DriveLocation) {
        self.pending = Some(location);
    }

    /// Returns true while a debounce burst is pending.
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Ends the debounce window and returns the final location if it differs
    /// from the last saved location. Updates the last-saved value on return.
    pub fn finish_debounce(&mut self) -> Option<DriveLocation> {
        let pending = self.pending.take()?;
        if pending == self.last_saved {
            None
        } else {
            self.last_saved = pending.clone();
            Some(pending)
        }
    }

    /// Ends the debounce window because a non-location command arrived.
    /// Returns any location that must still be saved and the command to process.
    pub fn finish_for_command(
        &mut self,
        command: SettingsCommand,
    ) -> (Option<DriveLocation>, SettingsCommand) {
        (self.finish_debounce(), command)
    }

    /// Returns the last location recorded as saved.
    pub fn last_saved(&self) -> &DriveLocation {
        &self.last_saved
    }
}

pub struct SettingsSaveTask<D: SettingsDriver> {
    driver: D,
    rx: Receiver<'static, CriticalSectionRawMutex, SettingsCommand, 8>,
}

impl<D: SettingsDriver> SettingsSaveTask<D> {
    pub fn new(driver: D, rx: Receiver<'static, CriticalSectionRawMutex, SettingsCommand, 8>) -> Self {
        Self { driver, rx }
    }

    pub async fn run(&mut self) {
        loop {
            let cmd = self.rx.receive().await;

            match cmd {
                SettingsCommand::SaveDriveId(id) => {
                    self.driver.save_drive_id(id).await;
                }
                SettingsCommand::SaveBootRom(name) => {
                    self.driver.save_boot_rom(name.as_str()).await;
                }
                SettingsCommand::DeleteRom(name) => {
                    self.driver.delete_rom(name.as_str()).await;
                }
                SettingsCommand::InstallRomStart {
                    filename,
                    size,
                    offset,
                } => {
                    self.driver
                        .install_rom_start(filename.as_str(), size, offset)
                        .await;

                    loop {
                        let inner_cmd = self.rx.receive().await;
                        match inner_cmd {
                            SettingsCommand::InstallRomChunk(data) => {
                                self.driver.install_rom_chunk(&data).await;
                            }
                            SettingsCommand::InstallRomFinish => {
                                self.driver.install_rom_finish().await;
                                break;
                            }
                            _ => {
                                // Ignore other commands during installation
                            }
                        }
                    }
                }
                SettingsCommand::LoadRomToMemory(name) => {
                    self.driver.load_rom_to_memory(name.as_str()).await;
                }
                SettingsCommand::SaveSoundSettings(settings) => {
                    self.driver.save_sound_settings(&settings).await;
                }
                SettingsCommand::SaveDloadFix(enabled) => {
                    self.driver.save_dload_fix(enabled).await;
                }
                SettingsCommand::SaveLastLocation(location) => {
                    self.driver.save_last_location(&location).await;
                }
                _ => {}
            }
        }
    }
}
