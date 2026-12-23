use core::str::FromStr;
use embassy_time::{Duration, Timer};
use heapless::{String, Vec};
use portable_atomic::Ordering;

use super::PageState;
use crate::driver::{DisplayDriver, FileStorageDriver};
use crate::tasks::menu::{Menu, MenuEvent};
use pico1541_common::snooper::SnooperConfig;

pub async fn run_settings_menu<D, Internal>(
    display: &mut D,
    _internal: &mut Internal,
    config: &SnooperConfig,
    context: &crate::tasks::ui::UiContext,
    dload_fix_enabled: &mut bool,
) -> PageState
where
    D: DisplayDriver,
    Internal: FileStorageDriver,
{
    let mut cursor = 0;
    loop {
        let mut items = Vec::<String<32>, 5>::new();

        let mut id_str = String::<32>::new();
        let _ = core::fmt::write(
            &mut id_str,
            format_args!("Drive ID: {}", config.device_id.load(Ordering::Relaxed)),
        );
        let _ = items.push(id_str);

        let _ = items.push(String::from_str("Select ROM").unwrap());

        let _ = items.push(String::from_str("Sound Settings").unwrap());

        let mut fix_str = String::<32>::new();
        let _ = core::fmt::write(
            &mut fix_str,
            format_args!(
                "DLOAD Fix: {}",
                if *dload_fix_enabled { "On" } else { "Off" }
            ),
        );
        let _ = items.push(fix_str);

        let _ = items.push(String::from_str("Monitor").unwrap());

        let mut menu = Menu::new("--- Settings ---", items);
        menu.set_cursor(cursor);

        match menu.run(display, &context.action_rx).await {
            MenuEvent::Selected(idx) => {
                cursor = idx;
                match idx {
                    0 => {
                        return PageState::DeviceIdSelect;
                    }
                    1 => {
                        return PageState::BootRomSelect;
                    }
                    2 => {
                        return PageState::SoundSettings;
                    }
                    3 => {
                        *dload_fix_enabled = !*dload_fix_enabled;
                        let _ = context
                            .settings_tx
                            .try_send(crate::SettingsCommand::SaveDloadFix(*dload_fix_enabled));
                    }
                    4 => {
                        return PageState::Monitor;
                    }
                    _ => {}
                }
            }
            MenuEvent::Back => return PageState::MainMenu,
            MenuEvent::Home => return PageState::MainMenu,
            MenuEvent::Monitor => {
                return PageState::Monitor;
            }
            MenuEvent::LoadBlock(_) => {}
            MenuEvent::Timeout => {
                cursor = menu.selected_index();
            }
            _ => {}
        }
    }
}

pub async fn run_sound_settings_menu<D, Internal>(
    display: &mut D,
    _internal: &mut Internal,
    context: &crate::tasks::ui::UiContext,
    sound_settings: &mut pico1541_common::sound::SoundSettings,
) -> PageState
where
    D: DisplayDriver,
    Internal: FileStorageDriver,
{
    let mut cursor = 0;
    loop {
        let mut items = Vec::<String<32>, 4>::new();

        let mut vol_str = String::<32>::new();
        let vol_name = match sound_settings.volume {
            pico1541_common::sound::SoundVolume::Off => "Off",
            pico1541_common::sound::SoundVolume::Low => "Low",
            pico1541_common::sound::SoundVolume::Medium => "Medium",
            pico1541_common::sound::SoundVolume::High => "High",
        };
        let _ = core::fmt::write(&mut vol_str, format_args!("Volume: {}", vol_name));
        let _ = items.push(vol_str);

        let mut mot_str = String::<32>::new();
        let _ = core::fmt::write(
            &mut mot_str,
            format_args!("Motor: {}", if sound_settings.motor_enabled { "On" } else { "Off" }),
        );
        let _ = items.push(mot_str);

        let mut step_str = String::<32>::new();
        let _ = core::fmt::write(
            &mut step_str,
            format_args!("Stepper: {}", if sound_settings.stepper_enabled { "On" } else { "Off" }),
        );
        let _ = items.push(step_str);

        let _ = items.push(String::from_str("Back").unwrap());

        let mut menu = Menu::new("--- Sound Settings ---", items);
        menu.set_cursor(cursor);

        match menu.run(display, &context.action_rx).await {
            MenuEvent::Selected(idx) => {
                cursor = idx;
                match idx {
                    0 => {
                        sound_settings.volume = sound_settings.volume.cycle();
                        let _ = context.settings_tx.try_send(crate::SettingsCommand::SaveSoundSettings(*sound_settings));
                    }
                    1 => {
                        sound_settings.motor_enabled = !sound_settings.motor_enabled;
                        let _ = context.settings_tx.try_send(crate::SettingsCommand::SaveSoundSettings(*sound_settings));
                    }
                    2 => {
                        sound_settings.stepper_enabled = !sound_settings.stepper_enabled;
                        let _ = context.settings_tx.try_send(crate::SettingsCommand::SaveSoundSettings(*sound_settings));
                    }
                    3 => return PageState::Settings,
                    _ => {}
                }
            }
            MenuEvent::Back => return PageState::Settings,
            MenuEvent::Home => return PageState::MainMenu,
            MenuEvent::Monitor => return PageState::Monitor,
            MenuEvent::Timeout => {
                cursor = menu.selected_index();
            }
            _ => {}
        }
    }
}

pub async fn run_device_id_menu<D, Internal>(
    display: &mut D,
    _internal: &mut Internal,
    config: &SnooperConfig,
    context: &crate::tasks::ui::UiContext,
) -> PageState
where
    D: DisplayDriver,
    Internal: FileStorageDriver,
{
    let mut cursor = (config.device_id.load(Ordering::Relaxed) - 8) as usize;
    loop {
        let current_id = config.device_id.load(Ordering::Relaxed);
        let mut items = Vec::<String<16>, 4>::new();

        for id in 8..=11 {
            let mut s = String::<16>::new();
            if id == current_id {
                let _ = s.push_str("*");
            }
            let _ = core::fmt::write(&mut s, format_args!("{}", id));
            let _ = items.push(s);
        }

        let mut menu = Menu::new("--- Drive ID ---", items);
        menu.set_cursor(cursor);

        match menu.run(display, &context.action_rx).await {
            MenuEvent::Selected(idx) => {
                let new_id = (idx + 8) as u8;
                config.update_device_id(new_id);
                let _ =
                    context.settings_tx.try_send(crate::SettingsCommand::SaveDriveId(new_id));
                display.clear().await;
                display.print(2, "   Drive ID Saved!").await;
                display.request_redraw();
                Timer::after(Duration::from_millis(1500)).await;
                return PageState::Settings;
            }
            MenuEvent::Back => return PageState::Settings,
            MenuEvent::Home => return PageState::MainMenu,
            MenuEvent::Monitor => {
                return PageState::Monitor;
            }
            MenuEvent::LoadBlock(_) => {}
            MenuEvent::Timeout => {
                cursor = menu.selected_index();
            }
            MenuEvent::ContextAction(_) => {}
            _ => {}
        }
    }
}

pub async fn run_select_boot_rom_menu<D, Internal>(
    display: &mut D,
    internal: &mut Internal,
    _config: &SnooperConfig,
    rom_name: &mut String<32>,
    context: &crate::tasks::ui::UiContext,
) -> PageState
where
    D: DisplayDriver,
    Internal: FileStorageDriver,
{
    let mut cursor = 0;
    loop {
        let mut items = Vec::<String<32>, 48>::new();
        let mut infos = Vec::<crate::driver::FileInfo, 48>::new();

        let _ = internal
            .list_dir_range("/roms", 0, 48, |info| {
                let _ = infos.push(info);
            })
            .await;

        let mut roms_added = 0;
        for info in &infos {
            if !info.is_dir {
                let name = core::str::from_utf8(&info.name)
                    .unwrap_or("???")
                    .trim_matches('\0');
                if name.ends_with(".bin")
                    || name.ends_with(".rom")
                    || name.ends_with(".BIN")
                    || name.ends_with(".ROM")
                {
                    let mut s = String::<32>::new();
                    if name == rom_name.as_str() {
                        let _ = s.push('*');
                    }
                    let _ = s.push_str(name);
                    let _ = items.push(s);
                    roms_added += 1;
                }
            }
        }

        if roms_added == 0 {
            let _ = items.push(String::from_str("No roms installed").unwrap());
        }

        let mut menu = Menu::new("--- Boot ROM ---", items);
        menu.set_cursor(cursor);

        match menu.run(display, &context.action_rx).await {
            MenuEvent::Selected(idx) => {
                if roms_added == 0 {
                    return PageState::Settings;
                }
                let name_with_star = menu.get_item(idx).unwrap();
                let name = if let Some(stripped) = name_with_star.strip_prefix('*') {
                    stripped
                } else {
                    name_with_star.as_str()
                };
                *rom_name = String::from_str(name).unwrap();
                let _ = context.settings_tx
                    .try_send(crate::SettingsCommand::SaveBootRom(rom_name.clone()));
                let _ = context.settings_tx
                    .try_send(crate::SettingsCommand::LoadRomToMemory(rom_name.clone()));
                cursor = idx;
            }
            MenuEvent::Back => return PageState::Settings,
            MenuEvent::Home => return PageState::MainMenu,
            MenuEvent::Monitor => {
                return PageState::Monitor;
            }
            MenuEvent::LoadBlock(_) => {}
            MenuEvent::Timeout => {
                cursor = menu.selected_index();
            }
            _ => {}
        }
    }
}
