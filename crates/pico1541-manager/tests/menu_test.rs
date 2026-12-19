use core::sync::atomic::AtomicBool;
use embassy_futures::block_on;
use embassy_futures::select::{select, Either};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use heapless::{String as HString, Vec};
use pico1541_manager::driver::DisplayDriver;
use pico1541_manager::tasks::menu::{Menu, MenuEvent};
use pico1541_manager::tasks::mount_manager::{
    clear_active_children, set_active_children, set_active_children_page, CachedChildEntry,
    MountControllerTask, ACTIVE_CHILDREN, ACTIVE_CHILDREN_OWNER, CURRENT_PAGE,
    SHARED_CACHE_CAPACITY,
};
use pico1541_manager::{InternalCommand, MountPayload, UiAction, LOCATION_CHANGED};

#[no_mangle]
fn _embassy_time_now() -> u64 {
    0
}

#[no_mangle]
fn _embassy_time_schedule_wake(_at: u64, _waker: &core::task::Waker) {}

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

#[test]
fn test_menu_wakes_on_location_changed() {
    let mut items = Vec::<&'static str, 4>::new();
    let _ = items.push("Item 1");
    let _ = items.push("Item 2");
    let mut menu = Menu::new("Test Menu", items);

    let channel = Box::leak(Box::new(Channel::<CriticalSectionRawMutex, UiAction, 16>::new()));
    let mut display = MockDisplay;

    // Signal location changed before run
    LOCATION_CHANGED.signal(());

    let event = block_on(menu.run(&mut display, &channel.receiver()));
    match event {
        MenuEvent::LocationChanged => {}
        _ => panic!("Expected MenuEvent::LocationChanged, got other event"),
    }
}

#[test]
fn test_menu_receives_ui_action() {
    let mut items = Vec::<&'static str, 4>::new();
    let _ = items.push("Item 1");
    let _ = items.push("Item 2");
    let mut menu = Menu::new("Test Menu", items);

    let channel = Box::leak(Box::new(Channel::<CriticalSectionRawMutex, UiAction, 16>::new()));
    let mut display = MockDisplay;

    // Send select action
    let _ = channel.sender().try_send(UiAction::Select);

    let event = block_on(menu.run(&mut display, &channel.receiver()));
    match event {
        MenuEvent::Selected(idx) => assert_eq!(idx, 0),
        _ => panic!("Expected MenuEvent::Selected(0)"),
    }
}

#[test]
fn test_is_mounted_case_insensitive() {
    use pico1541_manager::tasks::ui::browser::is_mounted;
    use heapless::String;

    let mut mounted = String::<128>::new();
    let _ = mounted.push_str("/demos/DISK1.D64");

    // Exact match
    assert!(is_mounted("/demos/DISK1.D64", Some(&mounted)));
    // Lowercase match
    assert!(is_mounted("/demos/disk1.d64", Some(&mounted)));
    // Mixed case match
    assert!(is_mounted("/Demos/Disk1.D64", Some(&mounted)));
    // Different path
    assert!(!is_mounted("/demos/disk2.d64", Some(&mounted)));
    // None mounted
    assert!(!is_mounted("/demos/disk1.d64", None));
}

#[test]
fn test_format_menu_block_directories_and_mounted() {
    use pico1541_manager::driver::FileInfo;
    use pico1541_manager::tasks::ui::browser::format_menu_block;
    use heapless::String;

    let mut dir_info = FileInfo {
        name: [0u8; 64],
        size: 0,
        is_dir: true,
    };
    dir_info.name[..5].copy_from_slice(b"demos");

    let mut file1_info = FileInfo {
        name: [0u8; 64],
        size: 1000,
        is_dir: false,
    };
    file1_info.name[..9].copy_from_slice(b"game1.d64");

    let mut file2_info = FileInfo {
        name: [0u8; 64],
        size: 2000,
        is_dir: false,
    };
    file2_info.name[..9].copy_from_slice(b"game2.d64");

    let infos = [dir_info, file1_info, file2_info];

    let mut mounted_path = String::<128>::new();
    let _ = mounted_path.push_str("/files/game1.d64");

    let formatted = format_menu_block(&infos, "/files", Some(&mounted_path));
    assert_eq!(formatted.len(), 3);
    assert_eq!(formatted[0].as_str(), "demos/");
    assert_eq!(formatted[1].as_str(), "*game1.d64");
    assert_eq!(formatted[2].as_str(), "game2.d64");
}

static VDIR_TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct MockStorage {
    entries: std::vec::Vec<pico1541_manager::driver::FileInfo>,
    list_dir_called: std::rc::Rc<core::cell::Cell<bool>>,
}

impl MockStorage {
    fn new(
        entries: std::vec::Vec<pico1541_manager::driver::FileInfo>,
        list_dir_called: std::rc::Rc<core::cell::Cell<bool>>,
    ) -> Self {
        Self {
            entries,
            list_dir_called,
        }
    }
}

impl pico1541_manager::driver::FileStorageDriver for MockStorage {
    type File = pico1541_manager::storage::MemoryStorage<'static>;

    async fn is_available(&self) -> bool {
        true
    }

    async fn list_dir(
        &mut self,
        _path: &str,
        mut callback: impl FnMut(pico1541_manager::driver::FileInfo),
    ) -> Result<(), pico1541_manager::formats::Error> {
        self.list_dir_called.set(true);
        for entry in &self.entries {
            callback(*entry);
        }
        Ok(())
    }

    async fn open_file(&mut self, _path: &str) -> Result<(), pico1541_manager::formats::Error> {
        Ok(())
    }

    fn open_file_handle(&self, _path: &str) -> Self::File {
        pico1541_manager::storage::MemoryStorage::new(&[])
    }
}

#[test]
fn test_virtual_directory_manager_active_children_priority() {
    use pico1541_manager::tasks::mount_manager::{CachedChildEntry, ACTIVE_CHILDREN};
    use pico1541_manager::tasks::ui::virtual_directory::VirtualDirectoryManager;
    use heapless::String;

    let _lock = VDIR_TEST_MUTEX.lock().unwrap();

    let called = std::rc::Rc::new(core::cell::Cell::new(false));
    let mut storage = MockStorage::new(std::vec![], called.clone());
    let mut internal = MockStorage::new(std::vec![], std::rc::Rc::new(core::cell::Cell::new(false)));
    let mut current_path = String::<128>::new();
    let _ = current_path.push_str("/files");

    block_on(async {
        {
            let mut guard = ACTIVE_CHILDREN.lock().await;
            guard.clear();
            let mut s1 = String::new();
            let _ = s1.push_str("demo.prg");
            guard.push(CachedChildEntry {
                petscii_name: [0x41; 16],
                real_name: s1,
                is_dir: false,
            }).unwrap();

            let mut s2 = String::new();
            let _ = s2.push_str("subfolder");
            guard.push(CachedChildEntry {
                petscii_name: [0x42; 16],
                real_name: s2,
                is_dir: true,
            }).unwrap();
        }

        let mut vdir_mgr = VirtualDirectoryManager {
            use_internal: false,
            storage: &mut storage,
            internal: &mut internal,
            current_path: &mut current_path,
        };

        let block = vdir_mgr.ensure_block_loaded(0).await.unwrap();
        assert_eq!(block.len(), 2);
        assert!(!block[0].is_dir);
        assert!(block[1].is_dir);

        let entry0 = vdir_mgr.fetch_entry_at(0).await.unwrap();
        assert_eq!(core::str::from_utf8(&entry0.name).unwrap().trim_matches('\0'), "demo.prg");
        assert!(!entry0.is_dir);

        let entry1 = vdir_mgr.fetch_entry_at(1).await.unwrap();
        assert_eq!(core::str::from_utf8(&entry1.name).unwrap().trim_matches('\0'), "subfolder");
        assert!(entry1.is_dir);

        // Out of bounds entry with active children should return None without calling fallback storage
        let entry_oob = vdir_mgr.fetch_entry_at(2).await;
        assert!(entry_oob.is_none());
        assert!(!called.get());

        {
            let mut guard = ACTIVE_CHILDREN.lock().await;
            guard.clear();
        }
    });
}

#[test]
fn test_virtual_directory_manager_fallback_to_storage() {
    use pico1541_manager::driver::FileInfo;
    use pico1541_manager::tasks::mount_manager::ACTIVE_CHILDREN;
    use pico1541_manager::tasks::ui::virtual_directory::VirtualDirectoryManager;
    use heapless::String;

    let _lock = VDIR_TEST_MUTEX.lock().unwrap();

    let mut file_info = FileInfo {
        name: [0u8; 64],
        size: 512,
        is_dir: false,
    };
    file_info.name[..8].copy_from_slice(b"disk.d64");

    let called = std::rc::Rc::new(core::cell::Cell::new(false));
    let mut storage = MockStorage::new(std::vec![file_info], called.clone());
    let mut internal = MockStorage::new(std::vec![], std::rc::Rc::new(core::cell::Cell::new(false)));
    let mut current_path = String::<128>::new();
    let _ = current_path.push_str("/");

    block_on(async {
        {
            let mut guard = ACTIVE_CHILDREN.lock().await;
            guard.clear();
        }

        let mut vdir_mgr = VirtualDirectoryManager {
            use_internal: false,
            storage: &mut storage,
            internal: &mut internal,
            current_path: &mut current_path,
        };

        let block = vdir_mgr.ensure_block_loaded(0).await.unwrap();
        assert_eq!(block.len(), 1);
        assert_eq!(core::str::from_utf8(&block[0].name).unwrap().trim_matches('\0'), "disk.d64");
        assert!(called.get());

        let entry = vdir_mgr.fetch_entry_at(0).await.unwrap();
        assert_eq!(core::str::from_utf8(&entry.name).unwrap().trim_matches('\0'), "disk.d64");
    });
}

#[test]
fn test_reconcile_location_change_prevents_double_load_and_cursor_jump() {
    use heapless::String;
    use pico1541_common::DriveLocation;
    use pico1541_manager::tasks::ui::browser::{reconcile_location_change, LocationSyncAction};

    // Echo of our own folder navigation -> Ignore (no reload, no cursor jump!)
    let same_dir = DriveLocation::VirtualDirectory {
        path: String::try_from("/GAMES").unwrap(),
        use_internal: false,
    };
    assert_eq!(
        reconcile_location_change(&same_dir, false, "/GAMES", None),
        LocationSyncAction::Ignore
    );
    // Case-insensitive match also ignored
    assert_eq!(
        reconcile_location_change(&same_dir, false, "/games", None),
        LocationSyncAction::Ignore
    );

    // Same directory with a PRG mounted -> Ignore (keep * marker and cursor)
    let mounted_prg = String::try_from("/GAMES/DEMO.PRG").unwrap();
    assert_eq!(
        reconcile_location_change(&same_dir, false, "/GAMES", Some(&mounted_prg)),
        LocationSyncAction::Ignore
    );

    // Same directory after external C64 unmount of a D64 -> RefreshMount (clear *, keep cursor)
    let mounted_d64 = String::try_from("/GAMES/ELITE.D64").unwrap();
    assert_eq!(
        reconcile_location_change(&same_dir, false, "/GAMES", Some(&mounted_d64)),
        LocationSyncAction::RefreshMount {
            mounted_file_path: None
        }
    );

    // External C64 CD into a different directory -> ChangeDirectory
    let other_dir = DriveLocation::VirtualDirectory {
        path: String::try_from("/DEMOS").unwrap(),
        use_internal: false,
    };
    assert_eq!(
        reconcile_location_change(&other_dir, false, "/GAMES", None),
        LocationSyncAction::ChangeDirectory {
            new_path: String::try_from("/DEMOS").unwrap(),
            mounted_file_path: None,
        }
    );

    // Echo of our own D64 mount in current directory -> Ignore
    let same_disk = DriveLocation::DiskImage {
        path: mounted_d64.clone(),
        use_internal: false,
    };
    assert_eq!(
        reconcile_location_change(&same_disk, false, "/GAMES", Some(&mounted_d64)),
        LocationSyncAction::Ignore
    );

    // External C64 mount of a D64 in the current directory -> RefreshMount
    assert_eq!(
        reconcile_location_change(&same_disk, false, "/GAMES", None),
        LocationSyncAction::RefreshMount {
            mounted_file_path: Some(mounted_d64.clone())
        }
    );

    // External C64 mount of a D64 in a different directory -> ChangeDirectory
    assert_eq!(
        reconcile_location_change(&same_disk, false, "/DEMOS", None),
        LocationSyncAction::ChangeDirectory {
            new_path: String::try_from("/GAMES").unwrap(),
            mounted_file_path: Some(mounted_d64),
        }
    );

    // Root or switched storage -> ReturnToMainMenu
    assert_eq!(
        reconcile_location_change(&DriveLocation::Root, false, "/GAMES", None),
        LocationSyncAction::ReturnToMainMenu
    );
    assert_eq!(
        reconcile_location_change(&same_dir, true, "/files", None),
        LocationSyncAction::ReturnToMainMenu
    );
}

#[test]
fn test_virtual_directory_manager_ignores_stale_active_children_for_other_dir() {
    use heapless::{String, Vec};
    use pico1541_manager::driver::FileInfo;
    use pico1541_manager::tasks::mount_manager::{
        clear_active_children, set_active_children, CachedChildEntry, SHARED_CACHE_CAPACITY,
    };
    use pico1541_manager::tasks::ui::virtual_directory::VirtualDirectoryManager;

    let _lock = VDIR_TEST_MUTEX.lock().unwrap();

    let mut game_info = FileInfo {
        name: [0u8; 64],
        size: 174848,
        is_dir: false,
    };
    game_info.name[..9].copy_from_slice(b"elite.d64");

    let called = std::rc::Rc::new(core::cell::Cell::new(false));
    let mut storage = MockStorage::new(std::vec![game_info], called.clone());
    let mut internal = MockStorage::new(std::vec![], std::rc::Rc::new(core::cell::Cell::new(false)));
    let mut current_path = String::<128>::try_from("/GAMES").unwrap();

    block_on(async {
        let mut stale_entries = Vec::<CachedChildEntry, SHARED_CACHE_CAPACITY>::new();
        stale_entries
            .push(CachedChildEntry {
                petscii_name: [0x41; 16],
                real_name: String::try_from("GAMES").unwrap(),
                is_dir: true,
            })
            .unwrap();
        // Populate ACTIVE_CHILDREN for "/" (the old parent directory)
        set_active_children(String::try_from("/").unwrap(), false, stale_entries).await;

        let mut vdir_mgr = VirtualDirectoryManager {
            use_internal: false,
            storage: &mut storage,
            internal: &mut internal,
            current_path: &mut current_path,
        };

        // Requesting "/GAMES" must ignore the stale "/" cache and read from storage!
        let block = vdir_mgr.ensure_block_loaded(0).await.unwrap();
        assert_eq!(block.len(), 1);
        assert_eq!(
            core::str::from_utf8(&block[0].name)
                .unwrap()
                .trim_matches('\0'),
            "elite.d64"
        );
        assert!(called.get());

        clear_active_children().await;
    });
}



#[test]
fn test_active_children_owner_isolates_sd_vs_internal() {
    use pico1541_manager::driver::FileInfo;
    use pico1541_manager::tasks::ui::virtual_directory::VirtualDirectoryManager;

    let _lock = VDIR_TEST_MUTEX.lock().unwrap();

    let mut internal_info = FileInfo {
        name: [0u8; 64],
        size: 246,
        is_dir: false,
    };
    internal_info.name[..12].copy_from_slice(b"internal.prg");

    let sd_called = std::rc::Rc::new(core::cell::Cell::new(false));
    let mut storage = MockStorage::new(std::vec![], sd_called.clone());
    let internal_called = std::rc::Rc::new(core::cell::Cell::new(false));
    let mut internal =
        MockStorage::new(std::vec![internal_info], internal_called.clone());
    let mut current_path = HString::<128>::try_from("/").unwrap();

    block_on(async {
        let mut entries = Vec::<CachedChildEntry, SHARED_CACHE_CAPACITY>::new();
        entries
            .push(CachedChildEntry {
                petscii_name: [0x41; 16],
                real_name: HString::try_from("sd_only.prg").unwrap(),
                is_dir: false,
            })
            .unwrap();
        set_active_children(HString::try_from("/").unwrap(), false, entries).await;

        let mut vdir_mgr = VirtualDirectoryManager {
            use_internal: true,
            storage: &mut storage,
            internal: &mut internal,
            current_path: &mut current_path,
        };

        let block = vdir_mgr.ensure_block_loaded(0).await.unwrap();
        assert_eq!(block.len(), 1);
        assert_eq!(
            core::str::from_utf8(&block[0].name)
                .unwrap()
                .trim_matches('\0'),
            "internal.prg",
            "SD-owned cache must not be used for Internal storage"
        );
        assert!(internal_called.get(), "Internal storage must be queried");
        assert!(!sd_called.get(), "SD storage must not be queried");

        clear_active_children().await;
    });
}

#[test]
fn test_active_children_owner_case_insensitive_match() {
    use pico1541_manager::tasks::ui::virtual_directory::VirtualDirectoryManager;

    let _lock = VDIR_TEST_MUTEX.lock().unwrap();

    let sd_called = std::rc::Rc::new(core::cell::Cell::new(false));
    let mut storage = MockStorage::new(std::vec![], sd_called.clone());
    let mut internal = MockStorage::new(std::vec![], std::rc::Rc::new(core::cell::Cell::new(false)));
    let mut current_path = HString::<128>::try_from("/games").unwrap();

    block_on(async {
        let mut entries = Vec::<CachedChildEntry, SHARED_CACHE_CAPACITY>::new();
        entries
            .push(CachedChildEntry {
                petscii_name: [0x41; 16],
                real_name: HString::try_from("cached.prg").unwrap(),
                is_dir: false,
            })
            .unwrap();
        set_active_children(HString::try_from("/GAMES").unwrap(), false, entries).await;

        let mut vdir_mgr = VirtualDirectoryManager {
            use_internal: false,
            storage: &mut storage,
            internal: &mut internal,
            current_path: &mut current_path,
        };

        let block = vdir_mgr.ensure_block_loaded(0).await.unwrap();
        assert_eq!(block.len(), 1);
        assert_eq!(
            core::str::from_utf8(&block[0].name)
                .unwrap()
                .trim_matches('\0'),
            "cached.prg",
            "Owner path must match case-insensitively"
        );
        assert!(!sd_called.get(), "Case-insensitive owner match uses cache");

        clear_active_children().await;
    });
}

#[test]
fn test_mount_controller_clears_active_children_owner_on_mount_and_unmount() {
    let _lock = VDIR_TEST_MUTEX.lock().unwrap();

    let location = Box::leak(Box::new(
        embassy_sync::mutex::Mutex::<CriticalSectionRawMutex, pico1541_common::DriveLocation>::new(
            pico1541_common::DriveLocation::Root,
        ),
    ));
    let motor = Box::leak(Box::new(AtomicBool::new(false)));
    let command_channel = Box::leak(Box::new(Channel::<
        CriticalSectionRawMutex,
        InternalCommand,
        32,
    >::new()));

    let mut controller = MountControllerTask::new(location, motor, command_channel.receiver());

    block_on(async {
        LOCATION_CHANGED.reset();
        clear_active_children().await;

        let populate = || async {
            let mut entries = Vec::<CachedChildEntry, SHARED_CACHE_CAPACITY>::new();
            entries
                .push(CachedChildEntry {
                    petscii_name: [0x41; 16],
                    real_name: HString::try_from("child.prg").unwrap(),
                    is_dir: false,
                })
                .unwrap();
            set_active_children(HString::try_from("/GAMES").unwrap(), false, entries).await;
            assert!(!ACTIVE_CHILDREN.lock().await.is_empty());
            assert!(ACTIVE_CHILDREN_OWNER.lock().await.is_some());
        };

        populate().await;

        let runner = controller.run();
        let logic = async {
            command_channel
                .send(InternalCommand::Mount(MountPayload::VirtualDirectory(
                    HString::try_from("/GAMES").unwrap(),
                    false,
                )))
                .await;
            LOCATION_CHANGED.wait().await;
            assert!(ACTIVE_CHILDREN.lock().await.is_empty());
            assert!(ACTIVE_CHILDREN_OWNER.lock().await.is_none());

            populate().await;
            LOCATION_CHANGED.reset();
            command_channel.send(InternalCommand::Unmount).await;
            LOCATION_CHANGED.wait().await;
            assert!(ACTIVE_CHILDREN.lock().await.is_empty());
            assert!(ACTIVE_CHILDREN_OWNER.lock().await.is_none());
        };

        match select(runner, logic).await {
            Either::First(_) => panic!("MountControllerTask exited unexpectedly"),
            Either::Second(()) => {}
        }

        clear_active_children().await;
    });
}


#[test]
fn test_virtual_directory_manager_truncated_cache_falls_back_beyond_page() {
    use pico1541_manager::driver::FileInfo;
    use pico1541_manager::storage::PAGE_CAPACITY;
    use pico1541_manager::tasks::ui::virtual_directory::VirtualDirectoryManager;

    let _lock = VDIR_TEST_MUTEX.lock().unwrap();

    let mut entries = std::vec::Vec::new();
    for i in 0..520u32 {
        let mut info = FileInfo {
            name: [0u8; 64],
            size: 4,
            is_dir: false,
        };
        let name = format!("ITEM{:04}.TXT", i);
        info.name[..name.len()].copy_from_slice(name.as_bytes());
        entries.push(info);
    }
    let called = std::rc::Rc::new(core::cell::Cell::new(false));
    let mut storage = MockStorage::new(entries, called.clone());
    let mut internal = MockStorage::new(std::vec![], std::rc::Rc::new(core::cell::Cell::new(false)));
    let mut current_path = HString::<128>::try_from("/LARGE").unwrap();

    block_on(async {
        CURRENT_PAGE.store(0, core::sync::atomic::Ordering::Release);
        let mut cached = Vec::<CachedChildEntry, SHARED_CACHE_CAPACITY>::new();
        for i in 0..PAGE_CAPACITY {
            let mut name = HString::<64>::new();
            let _ = core::fmt::write(&mut name, format_args!("ITEM{:04}.TXT", i));
            cached
                .push(CachedChildEntry {
                    petscii_name: [0x41; 16],
                    real_name: name,
                    is_dir: false,
                })
                .unwrap();
        }
        set_active_children_page(
            HString::try_from("/LARGE").unwrap(),
            false,
            cached,
            true,
        )
        .await;

        let mut vdir_mgr = VirtualDirectoryManager {
            use_internal: false,
            storage: &mut storage,
            internal: &mut internal,
            current_path: &mut current_path,
        };

        // Block 0 is fully covered by the cached first page.
        let block0 = vdir_mgr.ensure_block_loaded(0).await.unwrap();
        assert_eq!(block0.len(), 16);
        assert_eq!(
            core::str::from_utf8(&block0[0].name).unwrap().trim_matches('\0'),
            "ITEM0000.TXT"
        );
        assert!(!called.get(), "Covered cache block must not hit storage");

        // Block 8 starts at 128 and straddles PAGE_CAPACITY (142): fall back to storage.
        let block8 = vdir_mgr.ensure_block_loaded(8).await.unwrap();
        assert_eq!(block8.len(), 16);
        assert_eq!(
            core::str::from_utf8(&block8[0].name).unwrap().trim_matches('\0'),
            "ITEM0128.TXT"
        );
        assert!(called.get(), "Straddling block must fall back to storage");

        // Entries beyond the cached page also fall back for direct fetches.
        let entry = vdir_mgr.fetch_entry_at(220).await.unwrap();
        assert_eq!(
            core::str::from_utf8(&entry.name).unwrap().trim_matches('\0'),
            "ITEM0220.TXT"
        );

        clear_active_children().await;
    });
}
