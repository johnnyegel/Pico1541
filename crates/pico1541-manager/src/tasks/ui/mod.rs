use crate::driver::{DisplayDriver, FileStorageDriver, IndicatorDriver, RgbLedDriver};
// Removed HardwareTestTask
use crate::{InternalCommand, MountPayload, SettingsCommand, UiAction, LOCATION_CHANGED};
use core::str::FromStr;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::{Receiver, Sender};
use embassy_sync::mutex::Mutex;
use embassy_time::{with_timeout, Duration, Timer};
use embedded_io_async::Read;
use heapless::String;
use pico1541_common::snooper::SnooperConfig;
use pico1541_common::sound::SoundSettings;
use pico1541_common::DriveLocation;

pub mod boot;
pub mod browser;
pub mod home;
pub mod monitor;
pub mod settings;
pub mod virtual_directory;

#[derive(Clone, Copy)]
pub struct UiContext {
    pub action_rx: Receiver<'static, CriticalSectionRawMutex, UiAction, 16>,
    pub cmd_tx: Sender<'static, CriticalSectionRawMutex, InternalCommand, 32>,
    pub settings_tx: Sender<'static, CriticalSectionRawMutex, SettingsCommand, 8>,
}

pub struct MenuContext<'a, D, L, Ind, S, Internal>
where
    Internal: FileStorageDriver,
{
    pub display: &'a mut D,
    pub leds: &'a mut L,
    pub _indicator: &'a mut Ind,
    pub storage: &'a mut S,
    pub internal: &'a mut Internal,
    pub location: &'static Mutex<CriticalSectionRawMutex, DriveLocation>,
    pub config: &'a SnooperConfig,
    pub sd_path: &'a mut String<128>,
    pub internal_path: &'a mut String<128>,
    pub usb_path: &'a mut String<128>,
    pub mounted_file_path: &'a mut Option<String<128>>,
    pub rom_name: &'a mut String<32>,
    pub sys_clock_freq: u32,
    pub context: UiContext,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageState {
    BootScreen,
    MainMenu,
    SdCardMenu,
    InternalMenu,
    Settings,
    SoundSettings,
    Monitor,
    DeviceIdSelect,
    BootRomSelect,
}

fn parent_dir(path: &str) -> &str {
    if path == "/" {
        return "/";
    }
    let p = if path.ends_with('/') && path.len() > 1 {
        &path[..path.len() - 1]
    } else {
        path
    };
    if let Some(idx) = p.rfind('/') {
        if idx == 0 {
            "/"
        } else {
            &p[..idx]
        }
    } else {
        "/"
    }
}

fn join_path(current: &str, sub: &str) -> String<128> {
    let mut new_path = String::<128>::new();
    if current == "/" {
        let _ = new_path.push_str("/");
        let _ = new_path.push_str(sub);
    } else {
        let _ = new_path.push_str(current);
        let _ = new_path.push_str("/");
        let _ = new_path.push_str(sub);
    }
    new_path
}

#[allow(clippy::type_complexity)]
pub struct MainMenuTask<D, L, Ind, S, Internal: FileStorageDriver> {
    display: D,
    leds: L,
    _indicator: Ind,
    storage: S,
    internal: Internal,
    location: &'static Mutex<CriticalSectionRawMutex, DriveLocation>,
    config: &'static SnooperConfig,
    sd_path: String<128>,
    internal_path: String<128>,
    usb_path: String<128>,
    mounted_file_path: Option<String<128>>,
    rom_name: String<32>,
    sys_clock_freq: u32,
    context: UiContext,
    sound_settings: SoundSettings,
    dload_fix_enabled: bool,
    initial_location: Option<DriveLocation>,
}

#[allow(clippy::type_complexity)]
impl<D, L, Ind, S, Internal> MainMenuTask<D, L, Ind, S, Internal>
where
    D: DisplayDriver + Clone,
    L: RgbLedDriver + Clone,
    Ind: IndicatorDriver + Clone,
    S: FileStorageDriver + Clone,
    Internal: FileStorageDriver,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        display: D,
        leds: L,
        indicator: Ind,
        storage: S,
        internal: Internal,
        location: &'static Mutex<CriticalSectionRawMutex, DriveLocation>,
        config: &'static SnooperConfig,
        rom_name: String<32>,
        sys_clock_freq: u32,
        context: UiContext,
        sound_settings: SoundSettings,
    ) -> Self {
        Self {
            display,
            leds,
            _indicator: indicator,
            storage,
            internal,
            location,
            config,
            sd_path: String::from_str("/").unwrap(),
            internal_path: String::from_str("/files").unwrap(),
            usb_path: String::from_str("/").unwrap(),
            mounted_file_path: None,
            rom_name,
            sys_clock_freq,
            context,
            sound_settings,
            dload_fix_enabled: true,
            initial_location: None,
        }
    }

    pub fn with_dload_fix(mut self, enabled: bool) -> Self {
        self.dload_fix_enabled = enabled;
        self
    }

    pub fn with_initial_location(mut self, location: DriveLocation) -> Self {
        self.initial_location = Some(location);
        self
    }

    async fn dir_exists(&mut self, path: &str, use_internal: bool) -> bool {
        if use_internal {
            self.internal.list_dir_range(path, 0, 1, |_| {}).await.is_ok()
        } else {
            self.storage.list_dir_range(path, 0, 1, |_| {}).await.is_ok()
        }
    }

    async fn file_exists(&self, path: &str, use_internal: bool) -> bool {
        let mut buf = [0u8; 1];
        if use_internal {
            let mut file = self.internal.open_file_handle(path);
            file.read(&mut buf).await.is_ok()
        } else {
            let mut file = self.storage.open_file_handle(path);
            file.read(&mut buf).await.is_ok()
        }
    }

    pub async fn restore_initial_location(&mut self) -> PageState {
        let Some(saved) = self.initial_location.take() else {
            return PageState::MainMenu;
        };

        if saved.is_root() {
            return PageState::MainMenu;
        }

        let use_internal = saved.use_internal();
        if use_internal {
            if !self.internal.is_available().await {
                return PageState::MainMenu;
            }
        } else {
            // Give SdMonitorTask a brief grace period if the SD card is still initializing.
            let mut ready = self.storage.is_available().await;
            for _ in 0..10 {
                if ready {
                    break;
                }
                Timer::after(Duration::from_millis(50)).await;
                ready = self.storage.is_available().await;
            }
            if !ready {
                #[cfg(feature = "defmt")]
                defmt::info!("Boot restore skipped: SD card not available");
                log::info!("Boot restore skipped: SD card not available");
                return PageState::MainMenu;
            }
        }

        let fallback_root = if use_internal { "/files" } else { "/" };

        let payload = match saved {
            DriveLocation::Root => return PageState::MainMenu,
            DriveLocation::VirtualDirectory { path, use_internal } => {
                if self.dir_exists(path.as_str(), use_internal).await {
                    MountPayload::VirtualDirectory(path, use_internal)
                } else {
                    #[cfg(feature = "defmt")]
                    defmt::warn!(
                        "Saved directory '{}' no longer exists; falling back to '{}'",
                        path.as_str(),
                        fallback_root
                    );
                    log::warn!(
                        "Saved directory '{}' no longer exists; falling back to '{}'",
                        path.as_str(),
                        fallback_root
                    );
                    MountPayload::VirtualDirectory(
                        String::from_str(fallback_root).unwrap_or_default(),
                        use_internal,
                    )
                }
            }
            DriveLocation::DiskImage { path, use_internal } => {
                if self.file_exists(path.as_str(), use_internal).await {
                    let p_str = path.as_str();
                    let is_g64 =
                        p_str.len() >= 4 && p_str[p_str.len() - 4..].eq_ignore_ascii_case(".g64");
                    if is_g64 {
                        MountPayload::G64(path, use_internal)
                    } else {
                        MountPayload::D64(path, use_internal)
                    }
                } else {
                    let parent = parent_dir(path.as_str());
                    let fallback = if self.dir_exists(parent, use_internal).await {
                        parent
                    } else {
                        fallback_root
                    };
                    #[cfg(feature = "defmt")]
                    defmt::warn!(
                        "Saved disk image '{}' no longer exists; falling back to '{}'",
                        path.as_str(),
                        fallback
                    );
                    log::warn!(
                        "Saved disk image '{}' no longer exists; falling back to '{}'",
                        path.as_str(),
                        fallback
                    );
                    MountPayload::VirtualDirectory(
                        String::from_str(fallback).unwrap_or_default(),
                        use_internal,
                    )
                }
            }
        };

        #[cfg(feature = "defmt")]
        defmt::info!("Restoring last location: {:?}", payload.path());
        log::info!("Restoring last location: {}", payload.path());

        LOCATION_CHANGED.reset();
        let _ = self.context.cmd_tx.send(InternalCommand::Mount(payload)).await;
        let _ = with_timeout(Duration::from_millis(200), LOCATION_CHANGED.wait()).await;

        if use_internal {
            PageState::InternalMenu
        } else {
            PageState::SdCardMenu
        }
    }

    pub async fn run(&mut self) -> ! {
        let mut state = PageState::BootScreen;

        loop {
            match state {
                PageState::MainMenu => {
                    let loc = self.location.lock().await.clone();
                    match loc {
                        DriveLocation::VirtualDirectory { use_internal, .. }
                        | DriveLocation::DiskImage { use_internal, .. } => {
                            state = if use_internal {
                                PageState::InternalMenu
                            } else {
                                PageState::SdCardMenu
                            };
                            continue;
                        }
                        DriveLocation::Root => {}
                    }
                }
                PageState::SdCardMenu | PageState::InternalMenu => {
                    let loc = self.location.lock().await.clone();
                    if loc.is_root() {
                        state = PageState::MainMenu;
                        continue;
                    }
                }
                _ => {}
            }

            state = match state {
                PageState::BootScreen => {
                    let _ = boot::run_boot_screen(
                        &mut self.display,
                        &mut self.leds,
                        self.config,
                        &self.rom_name,
                    )
                    .await;
                    let next = self.restore_initial_location().await;
                    if next == PageState::MainMenu {
                        let _ = self.context.cmd_tx.try_send(InternalCommand::Unmount);
                    }
                    next
                }
                PageState::MainMenu => {
                    home::run_main_menu(
                        &mut self.display,
                        &mut self.storage,
                        &mut self.internal,
                        &mut self.sd_path,
                        self.location,
                        &self.context,
                    )
                    .await
                }
                PageState::Monitor => {
                    let _ = monitor::run_monitor_page(
                        &mut self.display,
                        &mut self.internal,
                        self.config,
                        self.sys_clock_freq,
                        &self.context,
                    )
                    .await;
                    PageState::MainMenu
                }
                PageState::SdCardMenu => {
                    let mut ctx = MenuContext {
                        display: &mut self.display,
                        leds: &mut self.leds,
                        _indicator: &mut self._indicator,
                        storage: &mut self.storage,
                        internal: &mut self.internal,
                        location: self.location,
                        config: self.config,
                        sd_path: &mut self.sd_path,
                        internal_path: &mut self.internal_path,
                        usb_path: &mut self.usb_path,
                        mounted_file_path: &mut self.mounted_file_path,
                        rom_name: &mut self.rom_name,
                        sys_clock_freq: self.sys_clock_freq,
                        context: self.context,
                    };
                    browser::run_sd_card_menu(&mut ctx).await
                }
                PageState::InternalMenu => {
                    let mut ctx = MenuContext {
                        display: &mut self.display,
                        leds: &mut self.leds,
                        _indicator: &mut self._indicator,
                        storage: &mut self.storage,
                        internal: &mut self.internal,
                        location: self.location,
                        config: self.config,
                        sd_path: &mut self.sd_path,
                        internal_path: &mut self.internal_path,
                        usb_path: &mut self.usb_path,
                        mounted_file_path: &mut self.mounted_file_path,
                        rom_name: &mut self.rom_name,
                        sys_clock_freq: self.sys_clock_freq,
                        context: self.context,
                    };
                    browser::run_internal_menu(&mut ctx).await
                }
                PageState::Settings => {
                    settings::run_settings_menu(
                        &mut self.display,
                        &mut self.internal,
                        self.config,
                        &self.context,
                        &mut self.dload_fix_enabled,
                    )
                    .await
                }
                PageState::SoundSettings => {
                    settings::run_sound_settings_menu(
                        &mut self.display,
                        &mut self.internal,
                        &self.context,
                        &mut self.sound_settings,
                    )
                    .await
                }
                PageState::DeviceIdSelect => {
                    settings::run_device_id_menu(&mut self.display, &mut self.internal, self.config, &self.context)
                        .await
                }
                PageState::BootRomSelect => {
                    settings::run_select_boot_rom_menu(
                        &mut self.display,
                        &mut self.internal,
                        self.config,
                        &mut self.rom_name,
                        &self.context,
                    )
                    .await
                }
            }
        }
    }
}
