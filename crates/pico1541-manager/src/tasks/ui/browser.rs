use super::monitor;
use super::{join_path, parent_dir, PageState, MenuContext};
use crate::driver::{
    DisplayDriver, FileInfo, FileStorageDriver, IndicatorDriver, RgbLedDriver,
};
use crate::tasks::menu::{Menu, MenuEvent};
use crate::tasks::mount_manager::clear_active_children;
use crate::tasks::ui::virtual_directory::VirtualDirectoryManager;
use crate::{InternalCommand, MountPayload};
use core::fmt::Write as _;
use core::str::{from_utf8, FromStr};
use embassy_futures::yield_now;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::{Receiver, Sender};
use embassy_time::{Duration, Timer};
use embedded_io_async::{Read, Seek, SeekFrom};
use heapless::{String, Vec};
use pico1541_common::DriveLocation;

pub async fn run_sd_card_menu<D, L, Ind, S, Internal>(
    ctx: &mut MenuContext<'_, D, L, Ind, S, Internal>,
) -> PageState
where
    D: DisplayDriver + Clone,
    L: RgbLedDriver,
    Ind: IndicatorDriver,
    S: FileStorageDriver + Clone,
    Internal: FileStorageDriver,
{
    run_file_browser_menu(ctx, "SD Card", false).await
}

pub async fn run_internal_menu<D, L, Ind, S, Internal>(
    ctx: &mut MenuContext<'_, D, L, Ind, S, Internal>,
) -> PageState
where
    D: DisplayDriver + Clone,
    L: RgbLedDriver,
    Ind: IndicatorDriver,
    S: FileStorageDriver + Clone,
    Internal: FileStorageDriver,
{
    run_file_browser_menu(ctx, "Internal", true).await
}

pub fn is_mounted(item_path: &str, mounted_path: Option<&String<128>>) -> bool {
    mounted_path.map_or(false, |m| m.as_str().eq_ignore_ascii_case(item_path))
}

fn is_disk_image_path(path: &str) -> bool {
    let len = path.len();
    len >= 4
        && (path[len - 4..].eq_ignore_ascii_case(".d64")
            || path[len - 4..].eq_ignore_ascii_case(".g64"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocationSyncAction {
    /// Location already matches UI state; stay in the current menu without reloading or moving cursor.
    Ignore,
    /// Leave the file browser and return to MainMenu (e.g. Root or switched storage).
    ReturnToMainMenu,
    /// Same directory, only the mounted file indicator changed; reload labels while keeping cursor/scroll.
    RefreshMount {
        mounted_file_path: Option<String<128>>,
    },
    /// Directory changed externally (e.g. C64 `CD:`); reload new directory at cursor 0.
    ChangeDirectory {
        new_path: String<128>,
        mounted_file_path: Option<String<128>>,
    },
}

pub fn reconcile_location_change(
    loc: &DriveLocation,
    use_internal: bool,
    current_path: &str,
    mounted_file_path: Option<&String<128>>,
) -> LocationSyncAction {
    match loc {
        DriveLocation::Root => LocationSyncAction::ReturnToMainMenu,
        DriveLocation::VirtualDirectory {
            path,
            use_internal: loc_internal,
        } => {
            if *loc_internal != use_internal {
                return LocationSyncAction::ReturnToMainMenu;
            }
            if !path.as_str().eq_ignore_ascii_case(current_path) {
                return LocationSyncAction::ChangeDirectory {
                    new_path: path.clone(),
                    mounted_file_path: None,
                };
            }
            if mounted_file_path.is_some_and(|m| is_disk_image_path(m.as_str())) {
                LocationSyncAction::RefreshMount {
                    mounted_file_path: None,
                }
            } else {
                LocationSyncAction::Ignore
            }
        }
        DriveLocation::DiskImage {
            path,
            use_internal: loc_internal,
        } => {
            if *loc_internal != use_internal {
                return LocationSyncAction::ReturnToMainMenu;
            }
            let parent = parent_dir(path.as_str());
            if !parent.eq_ignore_ascii_case(current_path) {
                return LocationSyncAction::ChangeDirectory {
                    new_path: String::from_str(parent).unwrap_or_default(),
                    mounted_file_path: Some(path.clone()),
                };
            }
            if is_mounted(path.as_str(), mounted_file_path) {
                LocationSyncAction::Ignore
            } else {
                LocationSyncAction::RefreshMount {
                    mounted_file_path: Some(path.clone()),
                }
            }
        }
    }
}

pub fn format_menu_block(
    infos: &[FileInfo],
    current_path: &str,
    mounted_path: Option<&String<128>>,
) -> Vec<String<64>, 16> {
    let mut block_strings = Vec::<String<64>, 16>::new();
    for info in infos.iter() {
        let mut s = String::<64>::new();
        let name_str = from_utf8(&info.name).unwrap_or("???");
        let name_trimmed = name_str.trim_matches('\0');
        let file_path = join_path(current_path, name_trimmed);
        if is_mounted(file_path.as_str(), mounted_path) {
            let _ = s.push('*');
        }
        let _ = s.push_str(name_trimmed);
        if info.is_dir {
            let _ = s.push_str("/");
        }
        let _ = block_strings.push(s);
    }
    block_strings
}

async fn run_file_browser_menu<D, L, Ind, S, Internal>(
    ctx: &mut MenuContext<'_, D, L, Ind, S, Internal>,
    title: &str,
    use_internal: bool,
) -> PageState
where
    D: DisplayDriver + Clone,
    L: RgbLedDriver,
    Ind: IndicatorDriver,
    S: FileStorageDriver + Clone,
    Internal: FileStorageDriver,
{
    let mut cursor: usize = 0;
    let mut scroll_offset: usize = 0;
    let mut cursor_stack = Vec::<(usize, usize), 32>::new();

    // Sync initial directory/mount state once on entry from the shared DriveLocation.
    {
        let current_path_ptr = if use_internal {
            &mut *ctx.internal_path
        } else if title == "SD Card" {
            &mut *ctx.sd_path
        } else {
            &mut *ctx.usb_path
        };

        let loc = ctx.location.lock().await.clone();
        match loc {
            DriveLocation::Root => return PageState::MainMenu,
            DriveLocation::VirtualDirectory {
                path,
                use_internal: loc_internal,
            } => {
                if loc_internal != use_internal {
                    return PageState::MainMenu;
                }
                *current_path_ptr = path;
                *ctx.mounted_file_path = None;
            }
            DriveLocation::DiskImage {
                path,
                use_internal: loc_internal,
            } => {
                if loc_internal != use_internal {
                    return PageState::MainMenu;
                }
                let parent = parent_dir(path.as_str());
                *current_path_ptr = String::from_str(parent).unwrap_or_default();
                *ctx.mounted_file_path = Some(path);
            }
        }
    }

    loop {
        let current_path_ptr = if use_internal {
            &mut *ctx.internal_path
        } else if title == "SD Card" {
            &mut *ctx.sd_path
        } else {
            &mut *ctx.usb_path
        };

        let dir_name = {
            let path_str = current_path_ptr.as_str();
            let mut buf = String::<32>::new();
            if path_str == "/" {
                if use_internal {
                    let _ = buf.push_str("INTERNAL");
                } else if let Some(label) = ctx.storage.volume_label() {
                    let _ = buf.push_str(label.as_str());
                } else {
                    let _ = buf.push_str("SD CARD");
                }
            } else if let Some(idx) = path_str.rfind('/') {
                let _ = buf.push_str(&path_str[idx + 1..]);
            } else {
                let _ = buf.push_str(path_str);
            }
            buf
        };

        let mut menu_title = String::<64>::new();
        let path_is_root = current_path_ptr.as_str() == "/";
        if path_is_root && !use_internal {
            if let Some(label) = ctx.storage.volume_label() {
                let _ = write!(menu_title, "SD: {}", label.as_str());
            } else {
                let _ = menu_title.push_str("SD CARD");
            }
        } else {
            let _ = menu_title.push_str(dir_name.as_str());
        }

        let mut manager = VirtualDirectoryManager {
            use_internal,
            storage: ctx.storage,
            internal: ctx.internal,
            current_path: current_path_ptr,
        };

        let mut menu = Menu::<String<64>, 48, _>::new_paged(menu_title.clone());
        menu.set_scroll_offset(scroll_offset);

        // Preload the first few blocks based on cursor
        let current_block = cursor / 16;
        let initial_start_block = current_block.saturating_sub(1);

        let mut files_found = 0;
        for block_idx in initial_start_block..initial_start_block + 4 {
            if let Ok(infos) = manager.ensure_block_loaded(block_idx).await {
                if infos.is_empty() {
                    break;
                }
                files_found += infos.len();
                let block_strings = format_menu_block(
                    &infos,
                    manager.current_path.as_str(),
                    ctx.mounted_file_path.as_ref(),
                );
                menu.set_block(block_idx, &block_strings);
            }
        }

        if files_found == 0 && cursor == 0 {
            let mut empty_items = Vec::<&'static str, 1>::new();
            let _ = empty_items.push("No files found");
            let mut empty_menu = Menu::new(menu_title, empty_items);
            loop {
                match empty_menu.run(ctx.display, &ctx.context.action_rx).await {
                    MenuEvent::Timeout => {
                        if !use_internal && !manager.storage.is_available().await {
                            if ctx.context.cmd_tx
                                .try_send(InternalCommand::Unmount)
                                .is_err()
                            {
                                #[cfg(feature = "defmt")]
                                defmt::error!("cmd_tx is FULL for Unmount!");
                            }
                            return PageState::MainMenu;
                        }
                        continue;
                    }
                    MenuEvent::Back => {
                        if manager.current_path.as_str() == "/"
                            || (use_internal && manager.current_path.as_str() == "/files")
                        {
                            if ctx.context.cmd_tx
                                .try_send(InternalCommand::Unmount)
                                .is_err()
                            {
                                #[cfg(feature = "defmt")]
                                defmt::error!("cmd_tx is FULL for Unmount!");
                            }
                            return PageState::MainMenu;
                        } else {
                            let parent = parent_dir(manager.current_path.as_str());
                            let parent_path = String::from_str(parent).unwrap_or_default();
                            *manager.current_path = parent_path.clone();
                            let state = cursor_stack.pop().unwrap_or((0, 0));
                            cursor = state.0;
                            scroll_offset = state.1;
                            *ctx.mounted_file_path = None;
                            clear_active_children().await;
                            let _ = ctx.context.cmd_tx.send(InternalCommand::Mount(
                                MountPayload::VirtualDirectory(parent_path, use_internal),
                            )).await;
                            yield_now().await;
                            break;
                        }
                    }
                    MenuEvent::Home => {
                        if ctx.context.cmd_tx
                            .try_send(InternalCommand::Unmount)
                            .is_err()
                        {
                            #[cfg(feature = "defmt")]
                            defmt::error!("cmd_tx is FULL for Unmount!");
                        }
                        return PageState::MainMenu;
                    }
                    MenuEvent::LocationChanged => {
                        let loc = ctx.location.lock().await.clone();
                        match reconcile_location_change(
                            &loc,
                            use_internal,
                            manager.current_path.as_str(),
                            ctx.mounted_file_path.as_ref(),
                        ) {
                            LocationSyncAction::Ignore => continue,
                            LocationSyncAction::ReturnToMainMenu => return PageState::MainMenu,
                            LocationSyncAction::RefreshMount { mounted_file_path } => {
                                *ctx.mounted_file_path = mounted_file_path;
                                break;
                            }
                            LocationSyncAction::ChangeDirectory {
                                new_path,
                                mounted_file_path,
                            } => {
                                *manager.current_path = new_path;
                                *ctx.mounted_file_path = mounted_file_path;
                                cursor = 0;
                                scroll_offset = 0;
                                cursor_stack.clear();
                                break;
                            }
                        }
                    }
                    MenuEvent::Monitor => {
                        if monitor::run_monitor_page(
                            ctx.display,
                            manager.internal,
                            ctx.config,
                            ctx.sys_clock_freq,
                            &ctx.context,
                        )
                        .await
                        {
                            if ctx.context.cmd_tx
                                .try_send(InternalCommand::Unmount)
                                .is_err()
                            {
                                #[cfg(feature = "defmt")]
                                defmt::error!("cmd_tx is FULL for Unmount!");
                            }
                            return PageState::MainMenu;
                        }
                        ctx.display.request_redraw();
                        continue;
                    }
                    _ => {}
                }
            }
            continue;
        }

        // Ensure exact cursor block is loaded
        while let Some(tb) = menu.set_cursor(cursor) {
            if let Ok(infos) = manager.ensure_block_loaded(tb).await {
                if infos.is_empty() {
                    break;
                }
                let block_strings = format_menu_block(
                    &infos,
                    manager.current_path.as_str(),
                    ctx.mounted_file_path.as_ref(),
                );
                menu.set_block(tb, &block_strings);
            } else {
                break;
            }
        }

        let event = loop {
            match menu.run(ctx.display, &ctx.context.action_rx).await {
                MenuEvent::LoadBlock(tb) => {
                    if let Ok(infos) = manager.ensure_block_loaded(tb).await {
                        let block_strings = format_menu_block(
                            &infos,
                            manager.current_path.as_str(),
                            ctx.mounted_file_path.as_ref(),
                        );
                        menu.set_block(tb, &block_strings);
                    }
                }
                MenuEvent::Timeout => {
                    if !use_internal && !manager.storage.is_available().await {
                        break MenuEvent::Timeout;
                    }
                    if let Some(tb) = menu.prefetch_target() {
                        if let Ok(infos) = manager.ensure_block_loaded(tb).await {
                            let block_strings = format_menu_block(
                                &infos,
                                manager.current_path.as_str(),
                                ctx.mounted_file_path.as_ref(),
                            );
                            menu.set_block(tb, &block_strings);
                        }
                    }
                }
                MenuEvent::LocationChanged => {
                    let loc = ctx.location.lock().await.clone();
                    if matches!(
                        reconcile_location_change(
                            &loc,
                            use_internal,
                            manager.current_path.as_str(),
                            ctx.mounted_file_path.as_ref(),
                        ),
                        LocationSyncAction::Ignore
                    ) {
                        continue;
                    }
                    break MenuEvent::LocationChanged;
                }
                other => break other,
            }
        };

        cursor = menu.selected_index();
        scroll_offset = menu.scroll_offset();

        match event {
            MenuEvent::LoadBlock(_) => {}
            MenuEvent::Timeout => {
                if ctx.context.cmd_tx
                    .try_send(InternalCommand::Unmount)
                    .is_err()
                {
                    #[cfg(feature = "defmt")]
                    defmt::error!("cmd_tx is FULL for Unmount!");
                }

                if !use_internal && title == "SD Card" {
                    *manager.current_path = String::from_str("/").unwrap_or_default();
                }
                return PageState::MainMenu;
            }
            MenuEvent::Selected(idx) => {
                let selected = match manager.fetch_entry_at(idx).await {
                    Some(info) => info,
                    None => {
                        log::error!("Failed to fetch selected item at index {}", idx);
                        #[cfg(feature = "defmt")]
                        defmt::error!("Failed to fetch selected item at index {}", idx);
                        cursor = 0;
                        continue;
                    }
                };

                let selected_name = from_utf8(&selected.name)
                    .unwrap_or("???")
                    .trim_matches('\0');
                #[cfg(feature = "defmt")]
                defmt::info!("Selected file: \"{}\"", selected_name);
                if selected.is_dir {
                    *ctx.mounted_file_path = None;
                    let dirname = selected_name;
                    let new_path = join_path(manager.current_path.as_str(), dirname);
                    *manager.current_path = new_path.clone();
                    let _ = cursor_stack.push((cursor, menu.scroll_offset()));
                    cursor = 0;
                    scroll_offset = 0;
                    clear_active_children().await;
                    let _ = ctx.context.cmd_tx.send(InternalCommand::Mount(
                        MountPayload::VirtualDirectory(new_path, use_internal),
                    )).await;
                    yield_now().await;
                } else {
                    let filename = selected_name;
                    let full_path = join_path(manager.current_path.as_str(), filename);

                    if is_mounted(full_path.as_str(), ctx.mounted_file_path.as_ref()) {
                        let _ = ctx.context.cmd_tx
                            .send(InternalCommand::Mount(MountPayload::VirtualDirectory(
                                manager.current_path.clone(),
                                use_internal,
                            )))
                            .await;
                        yield_now().await;
                        *ctx.mounted_file_path = None;
                        continue;
                    }
                    let is_d64 = filename.ends_with(".d64") || filename.ends_with(".D64");
                    let is_g64 = filename.ends_with(".g64") || filename.ends_with(".G64");
                    let is_rom = filename.ends_with(".bin")
                        || filename.ends_with(".BIN")
                        || filename.ends_with(".rom")
                        || filename.ends_with(".ROM");

                    if !use_internal && is_rom {
                        prompt_and_install_rom(
                            ctx.display,
                            manager.storage,
                            &ctx.context.action_rx,
                            &ctx.context.settings_tx,
                            manager.current_path.as_str(),
                            filename,
                            selected.size,
                        )
                        .await;
                        continue;
                    }

                    #[cfg(feature = "defmt")]
                    defmt::info!(
                        "Mounting {} (was {})",
                        full_path.as_str(),
                        ctx.mounted_file_path
                            .as_ref()
                            .map(|s| s.as_str())
                            .unwrap_or("None")
                    );

                    log::info!("Selected file: {:?}", selected);
                    ctx.display.clear().await;
                    ctx.display.print(1, "   Mounting...  ").await;
                    ctx.display.request_redraw();

                    if is_d64 {
                        #[cfg(feature = "defmt")]
                        defmt::info!("Sending Mount for D64...");
                        let _ = ctx.context.cmd_tx
                            .send(InternalCommand::Mount(MountPayload::D64(
                                full_path.clone(),
                                manager.use_internal,
                            )))
                            .await;
                        yield_now().await;
                        *ctx.mounted_file_path = Some(full_path);
                    } else if is_g64 {
                        #[cfg(feature = "defmt")]
                        defmt::info!("Sending Mount for G64...");
                        let _ = ctx.context.cmd_tx
                            .send(InternalCommand::Mount(MountPayload::G64(
                                full_path.clone(),
                                manager.use_internal,
                            )))
                            .await;
                        yield_now().await;
                        *ctx.mounted_file_path = Some(full_path);
                    } else {
                        // Non-image file (PRG, SEQ, …) — mount as single-file virtual disk.
                        #[cfg(feature = "defmt")]
                        defmt::info!("Sending Mount for PRG/single-file...");
                        let _ = ctx
                            .context
                            .cmd_tx
                            .send(InternalCommand::Mount(MountPayload::Prg(
                                full_path.clone(),
                                manager.use_internal,
                            )))
                            .await;
                        yield_now().await;
                        *ctx.mounted_file_path = Some(full_path);
                    }
                }
            }
            MenuEvent::Back => {
                if manager.current_path.as_str() == "/"
                    || (use_internal && manager.current_path.as_str() == "/files")
                {
                    if ctx.context.cmd_tx
                        .try_send(InternalCommand::Unmount)
                        .is_err()
                    {
                        #[cfg(feature = "defmt")]
                        defmt::error!("cmd_tx is FULL for Unmount!");
                    }

                    return PageState::MainMenu;
                }

                let parent = parent_dir(manager.current_path.as_str());
                let parent_path = String::from_str(parent).unwrap_or_default();
                *manager.current_path = parent_path.clone();

                let state = cursor_stack.pop().unwrap_or((0, 0));
                cursor = state.0;
                scroll_offset = state.1;
                *ctx.mounted_file_path = None;
                clear_active_children().await;
                let _ = ctx.context.cmd_tx.send(InternalCommand::Mount(
                    MountPayload::VirtualDirectory(parent_path, use_internal),
                )).await;
                yield_now().await;
            }
            MenuEvent::Home => {
                if ctx.context.cmd_tx
                    .try_send(InternalCommand::Unmount)
                    .is_err()
                {
                    #[cfg(feature = "defmt")]
                    defmt::error!("cmd_tx is FULL for Unmount!");
                }

                return PageState::MainMenu;
            }
            MenuEvent::LocationChanged => {
                let loc = ctx.location.lock().await.clone();
                match reconcile_location_change(
                    &loc,
                    use_internal,
                    manager.current_path.as_str(),
                    ctx.mounted_file_path.as_ref(),
                ) {
                    LocationSyncAction::Ignore => {}
                    LocationSyncAction::ReturnToMainMenu => return PageState::MainMenu,
                    LocationSyncAction::RefreshMount { mounted_file_path } => {
                        *ctx.mounted_file_path = mounted_file_path;
                    }
                    LocationSyncAction::ChangeDirectory {
                        new_path,
                        mounted_file_path,
                    } => {
                        *manager.current_path = new_path;
                        *ctx.mounted_file_path = mounted_file_path;
                        cursor = 0;
                        scroll_offset = 0;
                        cursor_stack.clear();
                    }
                }
            }
            MenuEvent::Monitor => {
                if monitor::run_monitor_page(
                    ctx.display,
                    manager.internal,
                    ctx.config,
                    ctx.sys_clock_freq,
                    &ctx.context,
                )
                .await
                {
                    if ctx.context.cmd_tx
                        .try_send(InternalCommand::Unmount)
                        .is_err()
                    {
                        #[cfg(feature = "defmt")]
                        defmt::error!("cmd_tx is FULL for Unmount!");
                    }

                    return PageState::MainMenu;
                }
                ctx.display.request_redraw();
            }
            MenuEvent::ContextAction(idx) => {
                if !use_internal {
                    if let Some(selected) = manager.fetch_entry_at(idx).await {
                        if !selected.is_dir {
                            let filename = from_utf8(&selected.name)
                                .unwrap_or("???")
                                .trim_matches('\0');
                            let is_rom = filename.ends_with(".bin")
                                || filename.ends_with(".BIN")
                                || filename.ends_with(".rom")
                                || filename.ends_with(".ROM");
                            if is_rom {
                                prompt_and_install_rom(
                                    ctx.display,
                                    manager.storage,
                                    &ctx.context.action_rx,
                                    &ctx.context.settings_tx,
                                    manager.current_path.as_str(),
                                    filename,
                                    selected.size,
                                )
                                .await;
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn prompt_and_install_rom<D, S>(
    display: &mut D,
    storage: &mut S,
    action_rx: &Receiver<'static, CriticalSectionRawMutex, crate::UiAction, 16>,
    settings_tx: &Sender<'static, CriticalSectionRawMutex, crate::SettingsCommand, 8>,
    current_path: &str,
    filename: &str,
    file_size: u32,
) where
    D: DisplayDriver,
    S: FileStorageDriver,
{
    if file_size < 16384 || file_size % 16384 != 0 || file_size > 65536 {
        display.clear().await;
        display.print(1, " Invalid ROM size!").await;
        display.print(3, " Must be 16/32/64KB").await;
        display.request_redraw();
        Timer::after(Duration::from_millis(1500)).await;
        return;
    }

    let mut options = Vec::<String<32>, 5>::new();
    let _ = options.push(String::from_str("Abort").unwrap());
    let num_banks = file_size / 16384;
    if num_banks == 1 {
        let _ = options.push(String::from_str("Install ROM").unwrap());
    } else {
        for b in 1..=num_banks {
            let mut s = String::<32>::new();
            let _ = core::fmt::write(&mut s, format_args!("Install Bank {}", b));
            let _ = options.push(s);
        }
    }

    let mut ctx_menu = Menu::new("--- Install ROM? ---", options);
    let opt_selected = loop {
        match ctx_menu.run(display, action_rx).await {
            MenuEvent::Selected(opt_idx) => break Some(opt_idx),
            MenuEvent::Back | MenuEvent::Home => break None,
            MenuEvent::Timeout => continue,
            MenuEvent::ContextAction(_) => continue,
            MenuEvent::LoadBlock(_) => {}
            _ => break None,
        }
    };

    if let Some(opt_idx) = opt_selected {
        if opt_idx > 0 {
            let bank = opt_idx as u32; // 1-indexed bank
            install_rom_from_sd(
                display,
                storage,
                settings_tx,
                current_path,
                filename,
                bank,
                num_banks,
            )
            .await;
        }
    }
}

pub async fn install_rom_from_sd<D, S>(
    display: &mut D,
    storage: &mut S,
    settings_tx: &Sender<'static, CriticalSectionRawMutex, crate::SettingsCommand, 8>,
    current_path: &str,
    filename: &str,
    bank: u32,
    num_banks: u32,
) where
    D: DisplayDriver,
    S: FileStorageDriver,
{
    display.clear().await;
    display.print(1, " Installing ROM...").await;
    display.request_redraw();

    let full_path = join_path(current_path, filename);
    let mut file = storage.open_file_handle(full_path.as_str());

    let offset = (bank - 1) * 16384;
    if file.seek(SeekFrom::Start(offset as u64)).await.is_err() {
        display.print(2, " Seek Error!").await;
        display.request_redraw();
        Timer::after(Duration::from_millis(1500)).await;
        return;
    }

    let mut dest_filename = String::<32>::new();
    if num_banks == 1 {
        let _ = dest_filename.push_str(&filename[..filename.len().min(31)]);
    } else {
        let (base, ext) = if let Some(idx) = filename.rfind('.') {
            (&filename[..idx], &filename[idx..])
        } else {
            (filename, ".bin")
        };
        let max_base_len = 31usize.saturating_sub(ext.len() + 3);
        let base_truncated = &base[..base.len().min(max_base_len)];
        let _ = core::fmt::write(
            &mut dest_filename,
            format_args!("{}-B{}{}", base_truncated, bank, ext),
        );
    }

    let _ = settings_tx
        .send(crate::SettingsCommand::InstallRomStart {
            filename: dest_filename,
            size: 16384,
            offset: 0,
        })
        .await;

    let mut buf = [0u8; 256];
    let mut bytes_read = 0;

    while bytes_read < 16384 {
        let to_read = (16384 - bytes_read).min(256);
        match file.read(&mut buf[..to_read]).await {
            Ok(0) => break,
            Ok(n) => {
                let mut chunk = heapless::Vec::<u8, 256>::new();
                let _ = chunk.extend_from_slice(&buf[..n]);
                settings_tx
                    .send(crate::SettingsCommand::InstallRomChunk(chunk))
                    .await;
                bytes_read += n;

                if bytes_read % 2048 == 0 {
                    let mut prog = String::<32>::new();
                    let _ = core::fmt::write(&mut prog, format_args!(" {} / 16384", bytes_read));
                    display.print(3, &prog).await;
                    display.request_redraw();
                }
            }
            Err(_) => break,
        }
    }

    settings_tx
        .send(crate::SettingsCommand::InstallRomFinish)
        .await;

    if bytes_read == 16384 {
        display.print(4, " ROM Installed!").await;
    } else {
        display.print(4, " Write Incomplete!").await;
    }
    display.request_redraw();
    Timer::after(Duration::from_millis(1500)).await;
}
