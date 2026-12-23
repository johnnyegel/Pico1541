mod common;
use common::*;
use pico1541_common::iec_com::{IecCommander, IecError};
use pico1541_common::interface::DriveEvent;
use pico1541_manager::formats::{AnyDiskImage, VirtualDiskImage};
use pico1541_manager::storage::{
    DirectoryEntry, DummySource, MemoryStorage, PagedDirectorySource,
};

#[test]
#[ignore = "FIXME: Will fix later"]
fn test_virtual_disk_skeleton_orientation() {
    let (mut drive, mut bridge) = setup_drive(true, 8);

    // Mount VirtualDiskImage
    let mut disk =
        VirtualDiskImage::<pico1541_manager::storage::MemoryStorage<'static>, DummySource>::new(
            DummySource,
            b"TEST",
        );
    disk.set_id([0x56, 0x44]);
    let mut runner = DiskRunner {
        image: AnyDiskImage::VirtualDisk(disk),
        last_half_track: 255,
    };

    bridge.sync_hook = Some(Box::new(move |track| {
        runner.sync(track);
    }));

    // Start on Track 17 (HT 34)
    assert_eq!(bridge.buffer.split().0.get_head_half_track(), 34);

    // Patch ID in RAM to match the VirtualDiskImage default ID [0x56, 0x44] ("VD")
    // $12-$13 and $16-$17 are used for ID verification in 1541 ROM.
    drive.bus_mut().memory[0x0012] = 0x56;
    drive.bus_mut().memory[0x0013] = 0x44;
    drive.bus_mut().memory[0x0016] = 0x56;
    drive.bus_mut().memory[0x0017] = 0x44;

    // We want to verify that the drive can orient itself on a non-directory track.
    // We'll use a "Job" to read a sector on Track 10.
    // 1541 Job Queue starts at $01. Job 1 is at $01.
    // $00: Job Track
    // $01: Job Sector / Job Command

    let track_10 = 10;
    let sector_0 = 0;

    drive.bus_mut().memory[0x0008] = track_10; // Track for job 1
    drive.bus_mut().memory[0x0009] = sector_0; // Sector for job 1

    log::info!(
        "Current DOS track ($22): {}",
        drive.bus_mut().memory[0x0022]
    );
    drive.bus_mut().memory[0x0022] = 18; // FORCE it to 18 so it knows to step!

    drive.bus_mut().memory[0x0001] = 0x80; // Execute READ job (0x80 = Read)

    // Run for a while. The drive should:
    // 1. See the job
    // 2. Step the head to Track 10
    // 3. Find the skeleton headers
    // 4. Successfully complete the job (Job status will be 1 for success)

    let mut success = false;
    for i in 0..2_000_000 {
        drive.tick(&mut bridge);

        let status = drive.bus_mut().memory[0x0001];
        if status == 0x01 {
            success = true;
            log::info!("Job completed successfully at tick {}", i);
            break;
        }
        if status > 0x01 && status < 0x80 {
            panic!("Job failed with status ${:02X} at tick {}", status, i);
        }
    }

    assert!(
        success,
        "Drive failed to orient and read sector 0 on Track 10 (skeleton track)"
    );
}

#[test]
#[ignore = "FIXME: Will fix later"]
fn test_virtual_disk_stridden_warp() {
    let (mut drive, mut bridge) = setup_drive(true, 8);

    let disk =
        VirtualDiskImage::<pico1541_manager::storage::MemoryStorage<'static>, DummySource>::new(
            DummySource,
            b"TEST",
        );
    let mut runner = DiskRunner {
        image: AnyDiskImage::VirtualDisk(disk),
        last_half_track: 255,
    };

    bridge.sync_hook = Some(Box::new(move |track| {
        runner.sync(track);
    }));

    // Step to Track 1 (HT 0)
    // We'll force the state manually
    drive.bus_mut().memory[0x0022] = 1;
    drive.bus_mut().mechanics.halftrack_head_pos = 2;
    {
        let manager = bridge.buffer.split().0;
        let inactive = manager.get_dormant_buffer_mut();
        inactive.identifier = pico1541_common::track_buffer::TrackIdentifier::new(
            2,
            pico1541_common::track_buffer::default_speed_zone(2),
        );
        manager.commit_dormant_buffer();
    }

    // Call sync_hook manually to load the track data since we forced the head position
    bridge.sync_hook.as_mut().unwrap()(bridge.buffer);

    // Turn motor ON (VIA2 PB2)
    let via2_orb = drive.bus().via2.ora();
    drive.bus_mut().via2.write(0x00, via2_orb | 0x04);
    // Set CA2 HIGH (Enable SO / Reading)
    let via2_pcr = drive.bus().via2.pcr();
    drive.bus_mut().via2.write(0x0C, via2_pcr | 0x0E);

    // Initial tick to load track
    drive.tick(&mut bridge);

    // Set requested sector to 5
    drive.bus_mut().memory[0x000C] = 5;

    // Tick enough to let the warp happen (it happens on the next byte ready)
    // Since we just started, it will take some cycles to reach the first byte ready.
    for _ in 0..1000 {
        drive.tick(&mut bridge);
    }

    let pos = drive.bus_mut().mechanics.track_byte_pos_ix();
    log::info!("Position after sector 5 warp: {}", pos);
    // Sector 5 * Stride 372 = 1860. It may have advanced a few bytes.
    assert!(
        pos >= 1860 && pos < 2000,
        "Warp to sector 5 failed, pos={}",
        pos
    );

    // Change to sector 10
    drive.bus_mut().memory[0x000C] = 10;
    for _ in 0..1000 {
        drive.tick(&mut bridge);
    }
    let pos = drive.bus_mut().mechanics.track_byte_pos_ix();
    log::info!("Position after sector 10 warp: {}", pos);
    assert!(
        pos >= 3720 && pos < 3900,
        "Warp to sector 10 failed, pos={}",
        pos
    );
}

#[test]
#[ignore = "FIXME: Will fix later"]
fn test_virtual_disk_load_interception() {
    let (mut drive, mut bridge) = setup_drive(false, 8);

    // Perform manual reset
    reset_drive(&mut drive, &mut bridge);

    /*
    // Mount VirtualDiskImage AFTER reset (since reset clears sync_hook)
    let mut disk = VirtualDiskImage::new(DummySource);
    // ...
    */

    // Simulate C64 sending OPEN 8,15
    pollster::block_on(async {
        let mut bus = IecTestBridge {
            drive: &mut drive,
            bridge: &mut bridge,
        };

        pico1541_common::iec_com::IecCommander::new(&mut bus)
            .open(8, 15)
            .send(b"GAME")
            .execute()
            .await
            .unwrap();
    });

    // Check if the bridge captured the IecCommand event
    let command_event = bridge
        .events
        .iter()
        .find(|e| matches!(e, DriveEvent::IecCommand { .. }));

    assert!(command_event.is_some(), "No IecCommand event was emitted");
    if let Some(DriveEvent::IecCommand { data, len }) = command_event {
        let cmd = std::str::from_utf8(&data[..*len as usize]).unwrap();
        assert_eq!(cmd, "GAME");
        log::info!("Intercepted command: {}", cmd);
    }
}

#[test]
fn test_virtual_disk_shortcut_generation() {
    use pico1541_manager::storage::DirectoryEntry;
    use pico1541_manager::DiskImage;

    let source = DummySource;
    let mut vdir =
        VirtualDiskImage::<pico1541_manager::storage::MemoryStorage<'static>, DummySource>::new(
            source, b"TEST",
        );

    // Set a shortcut entry
    let entry = DirectoryEntry::new(b"MYGAME", 1, 0, 100);
    vdir.set_shortcut_entry(Some(entry));
    assert_eq!(vdir.shortcut_entry.unwrap().filename[0..6], *b"MYGAME");

    let mut dest = vec![0u8; 10000];
    let result = pollster::block_on(vdir.read_track(36, &mut dest)); // HT 36 = Track 18
    assert!(result.is_ok());
}

#[test]
fn test_job_queue_snoop_select_virtual_file() {
    use racc6502v4::bus::Bus;

    let (mut drive, mut bridge) = setup_drive(false, 8);
    // Simulate 1541 DOS initialized (IEC listen/talk addresses configured):
    drive.bus_mut().memory.write(0x0077, 0x28);
    drive.bus_mut().memory.write(0x0078, 0x48);

    // Set buffer 0 target track = 17, sector = 2
    drive.bus_mut().memory.write(0x0006, 17);
    drive.bus_mut().memory.write(0x0007, 2);

    // Dispatch Read job ($80) to Buffer 0 ($0000)
    drive.bus_mut().write(&mut bridge, 0x0000, 0x80, 0);

    // Slot = (17 - 17) * 21 + 2 = 2
    assert_eq!(bridge.selected_virtual_files, vec![2]);

    // Test another buffer (Buffer 1 at $0001, track at $0008, sector at $0009)
    // Target Track = 16, Sector = 5 -> Slot = (17 - 16) * 21 + 5 = 26
    drive.bus_mut().memory.write(0x0008, 16);
    drive.bus_mut().memory.write(0x0009, 5);
    drive.bus_mut().write(&mut bridge, 0x0001, 0x80, 0);
    assert_eq!(bridge.selected_virtual_files, vec![2, 26]);

    // Test ignore when DOS not initialized (0x0077 == 0 || 0x0078 == 0)
    drive.bus_mut().memory.write(0x0077, 0);
    drive.bus_mut().write(&mut bridge, 0x0000, 0x80, 0);
    assert_eq!(bridge.selected_virtual_files, vec![2, 26]);
    drive.bus_mut().memory.write(0x0077, 0x28);

    // Test ignore when track outside 11..=17 (e.g. track 18 or 10)
    drive.bus_mut().memory.write(0x0006, 18);
    drive.bus_mut().write(&mut bridge, 0x0000, 0x80, 0);
    assert_eq!(bridge.selected_virtual_files, vec![2, 26]);

    // Test ignore when sector >= 21
    drive.bus_mut().memory.write(0x0006, 17);
    drive.bus_mut().memory.write(0x0007, 21);
    drive.bus_mut().write(&mut bridge, 0x0000, 0x80, 0);
    assert_eq!(bridge.selected_virtual_files, vec![2, 26]);

    // Test ignore when job command is not Read ($80)
    drive.bus_mut().memory.write(0x0007, 2);
    drive.bus_mut().write(&mut bridge, 0x0000, 0x01, 0);
    assert_eq!(bridge.selected_virtual_files, vec![2, 26]);

    // Test that jobs like 0x90 (Write), 0xA0 (Verify), 0xB0 (Seek), 0xC0 (Bump), etc. do NOT trigger select_virtual_file
    for non_read_job in [0x90, 0xA0, 0xB0, 0xC0, 0xD0, 0xE0, 0xF0] {
        drive.bus_mut().write(&mut bridge, 0x0000, non_read_job, 0);
        assert_eq!(
            bridge.selected_virtual_files,
            vec![2, 26],
            "Job 0x{:02X} should NOT trigger select_virtual_file",
            non_read_job
        );
    }

    // Test that when VIRTUAL_FS_ACTIVE is false (e.g. physical .d64 / .g64 mounted),
    // normal sector reads on tracks 11..17 do NOT trigger select_virtual_file!
    pico1541_common::VIRTUAL_FS_ACTIVE.store(false, core::sync::atomic::Ordering::Release);
    drive.bus_mut().write(&mut bridge, 0x0000, 0x80, 0);
    assert_eq!(
        bridge.selected_virtual_files,
        vec![2, 26],
        "VIRTUAL_FS_ACTIVE=false must suppress select_virtual_file"
    );
    pico1541_common::VIRTUAL_FS_ACTIVE.store(true, core::sync::atomic::Ordering::Release);
}

#[test]
fn test_job_queue_snoop_root_slots() {
    use racc6502v4::bus::Bus;

    let (mut drive, mut bridge) = setup_drive(false, 8);
    // Simulate 1541 DOS initialized (IEC listen/talk addresses configured):
    drive.bus_mut().memory.write(0x0077, 0x28);
    drive.bus_mut().memory.write(0x0078, 0x48);

    // Slot 0: Track 17 Sector 0
    drive.bus_mut().memory.write(0x0006, 17);
    drive.bus_mut().memory.write(0x0007, 0);
    drive.bus_mut().write(&mut bridge, 0x0000, 0x80, 0);
    assert_eq!(bridge.selected_virtual_files, vec![0]);

    // Slot 1: Track 17 Sector 1
    drive.bus_mut().memory.write(0x0006, 17);
    drive.bus_mut().memory.write(0x0007, 1);
    drive.bus_mut().write(&mut bridge, 0x0000, 0x80, 0);
    assert_eq!(bridge.selected_virtual_files, vec![0, 1]);
}

#[test]
fn test_write_protect_sensor_reflects_on_via2_pb4() {
    let (mut drive, mut bridge) = setup_drive(false, 8);
    let (handle, _) = bridge.buffer.split();

    // Protected: PB4 = 0 (low)
    handle.set_write_protected(true);
    for _ in 0..10 { drive.tick(&mut bridge); }
    assert_eq!(drive.bus_mut().via2.pb_in() & 0x10, 0x00, "Protected disk must set VIA2 PB4 = 0");

    // Unprotected: PB4 = 0x10 (high)
    handle.set_write_protected(false);
    for _ in 0..10 { drive.tick(&mut bridge); }
    assert_eq!(drive.bus_mut().via2.pb_in() & 0x10, 0x10, "Unprotected disk must set VIA2 PB4 = 0x10");
}

#[test]
fn test_wildcard_colon_load_skips_non_prg_entries() {
    // KCS Power Cartridge and Final Cartridge III implement DLOAD without a
    // filename as LOAD":*",8,1. The first directory entry can be a DIR in a
    // virtual directory or a DEL separator entry on a D64. The stock 1541 DOS
    // wildcard path accepts that entry and then fails with a type mismatch, so
    // make sure wildcard loads skip non-PRG entries and select the first PRG.
    let mut del_separator = DirectoryEntry::new(b"----------------", 18, 0, 0);
    del_separator.file_type = 0x80; // DEL
    let entries = [
        DirectoryEntry::new_dir(b"SUBDIR", 1, 0),
        del_separator,
        DirectoryEntry::from_file_info(b"HELLO", false, 16),
    ];

    let (mut drive, mut bridge) = setup_drive(true, 8);
    let mut src = PagedDirectorySource::<144>::new(b"TEST");
    src.set_page_entries(0, &entries, false);
    let mut vdir = VirtualDiskImage::new(src, b"TEST");
    let file_data: &'static [u8] = Box::leak(Box::new(*b"HELLO VIRTUAL DATA"));
    vdir.file_storage = Some(MemoryStorage::new(file_data));
    // HELLO is slot 2 after SUBDIR and the DEL separator.
    vdir.set_prg_start(17, 2);

    let mut runner = DiskRunner {
        image: AnyDiskImage::VirtualDisk(vdir),
        last_half_track: 255,
    };
    bridge.sync_hook = Some(Box::new(move |buffer| {
        runner.sync(buffer);
    }));
    bridge.ticks(&mut drive, 100);

    let mut status = Vec::new();
    let mut received = Vec::new();
    pollster::block_on(async {
        {
            let mut bus = IecTestBridge {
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
            let mut bus = IecTestBridge {
                drive: &mut drive,
                bridge: &mut bridge,
            };
            IecCommander::new(&mut bus)
                .open(8, 15)
                .receive(|b| status.push(b))
                .await?;
        }
        {
            let mut bus = IecTestBridge {
                drive: &mut drive,
                bridge: &mut bridge,
            };
            IecCommander::new(&mut bus)
                .open(8, 0)
                .receive(|b| received.push(b))
                .await?;
        }
        Ok::<(), IecError>(())
    })
    .unwrap();

    let status = String::from_utf8_lossy(&status);
    assert!(status.starts_with("00, OK"), "unexpected status: {:?}", status);
    assert_eq!(&received, b"HELLO VIRTUAL DATA");
}
