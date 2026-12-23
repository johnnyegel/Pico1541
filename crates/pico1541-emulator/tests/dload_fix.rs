use core::sync::atomic::Ordering;

use pico1541_common::iec_com::{IecCommander, IecError};
use pico1541_common::DLOAD_WILDCARD_FIX_ENABLED;
use pico1541_manager::formats::{AnyDiskImage, VirtualDiskImage};
use pico1541_manager::storage::{DirectoryEntry, MemoryStorage, PagedDirectorySource};
use pollster::block_on;

mod common;

fn wildcard_load_status_with_dir_first() -> String {
    let entries = [
        DirectoryEntry::new_dir(b"SUBDIR", 1, 0),
        DirectoryEntry::from_file_info(b"HELLO", false, 16),
    ];

    let (mut drive, mut bridge) = common::setup_drive(true, 8);
    let mut src = PagedDirectorySource::<144>::new(b"TEST");
    src.set_page_entries(0, &entries, false);
    let mut vdir = VirtualDiskImage::new(src, b"TEST");
    let file_data: &'static [u8] = Box::leak(Box::new(*b"HELLO VIRTUAL DATA"));
    vdir.file_storage = Some(MemoryStorage::new(file_data));
    vdir.set_prg_start(17, 1);

    let mut runner = common::DiskRunner {
        image: AnyDiskImage::VirtualDisk(vdir),
        last_half_track: 255,
    };
    bridge.sync_hook = Some(Box::new(move |buffer| {
        runner.sync(buffer);
    }));
    bridge.ticks(&mut drive, 100);

    let mut status = Vec::new();
    block_on(async {
        {
            let mut bus = common::IecTestBridge {
                drive: &mut drive,
                bridge: &mut bridge,
            };
            IecCommander::new(&mut bus)
                .open(8, 0xF0)
                .send(b":*")
                .execute()
                .await?;
        }
        bridge.ticks(&mut drive, 25_000_000);
        {
            let mut bus = common::IecTestBridge {
                drive: &mut drive,
                bridge: &mut bridge,
            };
            IecCommander::new(&mut bus)
                .open(8, 15)
                .receive(|b| status.push(b))
                .await?;
        }
        Ok::<(), IecError>(())
    })
    .unwrap();
    String::from_utf8_lossy(&status).to_string()
}

#[test]
fn test_dload_fix_setting_can_disable_wildcard_prg_filter() {
    DLOAD_WILDCARD_FIX_ENABLED.store(false, Ordering::Relaxed);
    let disabled_status = wildcard_load_status_with_dir_first();

    DLOAD_WILDCARD_FIX_ENABLED.store(true, Ordering::Relaxed);
    let enabled_status = wildcard_load_status_with_dir_first();

    assert!(
        enabled_status.starts_with("00, OK"),
        "expected patched wildcard load to work, got {:?}",
        enabled_status
    );
    assert!(
        !disabled_status.starts_with("00, OK"),
        "expected disabled fix to restore stock DIR-on-:* failure, got {:?}",
        disabled_status
    );
}
