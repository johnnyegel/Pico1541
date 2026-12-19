mod common;

use core::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use pico1541_common::magnetic_surface::SoftwareMagneticSurface;
use pico1541_common::track_buffer::{
    default_speed_zone, speed_zone_capacity, track_to_half_track, TrackIdentifier, TrackLayout,
};
use pico1541_emulator::Emulator;
use pico1541_manager::formats::sectors_per_track;
use pico1541_manager::formats::{AnyDiskImage, D64Image};
use pico1541_manager::storage::{DummySource, MemoryStorage};
use pollster::block_on;

type TestEmulator = Emulator<common::TestBridge, SoftwareMagneticSurface>;

const D64_BYTES: usize = 174848;
const D64_SECTORS: usize = 683;

fn d64_offset(track: u8, sector: u8) -> usize {
    let mut offset = 0usize;
    for t in 1..track {
        offset += sectors_per_track(t) as usize * 256;
    }
    offset + sector as usize * 256
}

fn make_d64(id: [u8; 2], seed: u32) -> &'static [u8] {
    let mut data = vec![0u8; D64_BYTES];
    let mut x = seed;
    for b in data.iter_mut() {
        x = x.wrapping_mul(1103515245).wrapping_add(12345);
        *b = (x >> 16) as u8;
    }
    for track in 1..=35u8 {
        for sector in 0..sectors_per_track(track) {
            let off = d64_offset(track, sector);
            data[off] = track;
            data[off + 1] = sector;
        }
    }
    let dir = d64_offset(18, 0);
    data[dir + 162] = id[0];
    data[dir + 163] = id[1];
    Box::leak(data.into_boxed_slice())
}

fn setup_with_d64(bytes: &'static [u8]) -> (TestEmulator, common::TestBridge) {
    let (mut drive, mut bridge) = common::setup_drive(true, 8);
    let img = block_on(D64Image::new(MemoryStorage::new(bytes)));
    let mut runner = common::DiskRunner {
        image: AnyDiskImage::<MemoryStorage<'static>, DummySource>::D64(img),
        last_half_track: 255,
    };
    bridge.sync_hook = Some(Box::new(move |buffer| {
        runner.sync(buffer);
    }));
    // Let the DOS finish power-on initialization before posting jobs directly.
    tick_cycles(&mut drive, &mut bridge, 2_500_000);
    (drive, bridge)
}

fn tick_cycles(drive: &mut TestEmulator, bridge: &mut common::TestBridge, cycles: u32) {
    let start = drive.cycles;
    while drive.cycles.wrapping_sub(start) < cycles {
        drive.tick(bridge);
        bridge.update_snooper();
    }
}

fn job(
    drive: &mut TestEmulator,
    bridge: &mut common::TestBridge,
    code: u8,
    track: u8,
    sector: u8,
    limit_cycles: u32,
) -> u8 {
    {
        let mem = &mut drive.bus_mut().memory;
        mem[0x06] = track;
        mem[0x07] = sector;
        mem[0x00] = code;
    }
    let start = drive.cycles;
    while drive.bus().memory[0x00] & 0x80 != 0 {
        if drive.cycles.wrapping_sub(start) > limit_cycles {
            panic!(
                "Job ${:02X} track {} sector {} timed out after {} cycles (status ${:02X})",
                code,
                track,
                sector,
                drive.cycles.wrapping_sub(start),
                drive.bus().memory[0x00]
            );
        }
        drive.tick(bridge);
        bridge.update_snooper();
    }
    drive.bus().memory[0x00]
}

fn job_ok(
    drive: &mut TestEmulator,
    bridge: &mut common::TestBridge,
    code: u8,
    track: u8,
    sector: u8,
) -> u8 {
    let result = job(drive, bridge, code, track, sector, 2_000_000);
    assert_eq!(
        result, 0x01,
        "Job ${:02X} track {} sector {} failed with ${:02X}",
        code, track, sector, result
    );
    result
}

fn assert_sector_matches(drive: &TestEmulator, bytes: &[u8], track: u8, sector: u8) {
    let offset = d64_offset(track, sector);
    let want = &bytes[offset..offset + 256];
    let got = &drive.bus().memory[0x0300..0x0400];
    assert_eq!(
        got, want,
        "Sector track {} sector {} differs from D64 image",
        track, sector
    );
}

#[test]
fn test_real_dos_reads_all_683_sectors_across_35_tracks() {
    let bytes = make_d64(*b"FF", 0x5eed_1234);
    let (mut drive, mut bridge) = setup_with_d64(bytes);

    // Initialize the DOS job/disk state with a seek to the home track.
    job_ok(&mut drive, &mut bridge, 0xB0, 18, 0);

    let mut ok = 0usize;
    for track in 1..=35u8 {
        job_ok(&mut drive, &mut bridge, 0xB0, track, 0);
        for sector in 0..sectors_per_track(track) {
            job_ok(&mut drive, &mut bridge, 0x80, track, sector);
            assert_sector_matches(&drive, bytes, track, sector);
            ok += 1;
        }
    }
    assert_eq!(ok, D64_SECTORS, "Expected all 683 sectors to be verified");
}

struct SwapSync {
    active_flag: Arc<AtomicU8>,
    image_a: common::DiskRunner<MemoryStorage<'static>, DummySource>,
    image_b: common::DiskRunner<MemoryStorage<'static>, DummySource>,
    active: u8,
}

impl SwapSync {
    fn sync(
        &mut self,
        buffer: &'static pico1541_common::track_buffer::DualCoreTrackBuffer,
    ) {
        let now_active = self.active_flag.load(Ordering::SeqCst);
        if now_active != self.active {
            self.image_a.last_half_track = 255;
            self.image_b.last_half_track = 255;
            self.active = now_active;
            if now_active == 2 {
                let manager = buffer.split().0;
                let ht = manager.get_head_half_track();
                let zone = default_speed_zone(ht);
                manager.commit_loaded_track(
                    TrackIdentifier::new(ht, zone),
                    TrackLayout::Void,
                    0,
                );
            }
        }
        match now_active {
            0 => self.image_a.sync(buffer),
            1 => self.image_b.sync(buffer),
            _ => {}
        }
    }
}

fn setup_swap_drive(
    bytes_a: &'static [u8],
    bytes_b: &'static [u8],
) -> (
    TestEmulator,
    common::TestBridge,
    Arc<AtomicU8>,
    pico1541_common::track_buffer::ManagerHandle,
) {
    let (mut drive, mut bridge) = common::setup_drive(true, 8);
    let img_a = block_on(D64Image::new(MemoryStorage::new(bytes_a)));
    let img_b = block_on(D64Image::new(MemoryStorage::new(bytes_b)));
    let active_flag = Arc::new(AtomicU8::new(0));
    let flag = active_flag.clone();
    let state = SwapSync {
        active_flag: flag,
        image_a: common::DiskRunner {
            image: AnyDiskImage::<MemoryStorage<'static>, DummySource>::D64(img_a),
            last_half_track: 255,
        },
        image_b: common::DiskRunner {
            image: AnyDiskImage::<MemoryStorage<'static>, DummySource>::D64(img_b),
            last_half_track: 255,
        },
        active: 0,
    };
    let mut state = state;
    bridge.sync_hook = Some(Box::new(move |buffer| {
        state.sync(buffer);
    }));
    tick_cycles(&mut drive, &mut bridge, 2_500_000);
    let manager = bridge.buffer.split().0;
    (drive, bridge, active_flag, manager)
}

fn physical_swap_sequence(
    drive: &mut TestEmulator,
    bridge: &mut common::TestBridge,
    active: &AtomicU8,
    manager: &pico1541_common::track_buffer::ManagerHandle,
) {
    // Old disk slides out past the write-protect sensor (blocked -> PB4 low).
    manager.set_write_protected(true);
    tick_cycles(drive, bridge, 200_000);
    // No disk present; light passes through (PB4 high).
    active.store(2, Ordering::SeqCst);
    manager.set_write_protected(false);
    tick_cycles(drive, bridge, 1_000_000);
    // New disk slides in past the sensor (blocked -> PB4 low).
    manager.set_write_protected(true);
    tick_cycles(drive, bridge, 200_000);
    // New disk rests with its notch open (unprotected -> PB4 high).
    active.store(1, Ordering::SeqCst);
    manager.set_write_protected(false);
    tick_cycles(drive, bridge, 200_000);
}

#[test]
fn test_disk_swap_detected_with_wp_sensor_and_silent_swap_is_not_noticed() {
    let bytes_a = make_d64(*b"FF", 0x1111_2222);
    let bytes_b = make_d64(*b"GG", 0x3333_4444);

    // Physical swap: sensor sequence makes the DOS notice the new disk.
    {
        let (mut drive, mut bridge, active, manager) = setup_swap_drive(bytes_a, bytes_b);
        job_ok(&mut drive, &mut bridge, 0xB0, 18, 0);
        job_ok(&mut drive, &mut bridge, 0x80, 18, 0);
        assert_sector_matches(&drive, bytes_a, 18, 0);

        drive.bus_mut().memory[0x001C] = 0; // clear WPSW flag
        physical_swap_sequence(&mut drive, &mut bridge, &active, &manager);
        assert_ne!(
            drive.bus().memory[0x001C],
            0,
            "DOS must notice a physical disk swap via the write-protect sensor"
        );

        job_ok(&mut drive, &mut bridge, 0xB0, 18, 0);
        job_ok(&mut drive, &mut bridge, 0x80, 18, 0);
        assert_sector_matches(&drive, bytes_b, 18, 0);

        for track in 1..=35u8 {
            job_ok(&mut drive, &mut bridge, 0xB0, track, 0);
            let sectors = sectors_per_track(track);
            for sector in [0, sectors - 1] {
                job_ok(&mut drive, &mut bridge, 0x80, track, sector);
                assert_sector_matches(&drive, bytes_b, track, sector);
            }
        }

        // Cached DOS disk ID should now be the new disk's ID.
        assert_eq!(drive.bus().memory[0x0012], b'G');
        assert_eq!(drive.bus().memory[0x0013], b'G');
    }

    // Silent swap negative control: without the sensor sequence the DOS must not notice.
    {
        let (mut drive, mut bridge, active, _manager) = setup_swap_drive(bytes_a, bytes_b);
        job_ok(&mut drive, &mut bridge, 0xB0, 18, 0);
        job_ok(&mut drive, &mut bridge, 0x80, 18, 0);
        assert_sector_matches(&drive, bytes_a, 18, 0);
        let cached_id_before = [drive.bus().memory[0x0012], drive.bus().memory[0x0013]];
        assert_eq!(cached_id_before, [b'F', b'F']);

        drive.bus_mut().memory[0x001C] = 0;
        active.store(1, Ordering::SeqCst); // swap silently
        tick_cycles(&mut drive, &mut bridge, 2_500_000);

        assert_eq!(
            drive.bus().memory[0x001C],
            0,
            "DOS must not set WPSW without the write-protect sensor sequence"
        );
        assert_eq!(
            [drive.bus().memory[0x0012], drive.bus().memory[0x0013]],
            cached_id_before,
            "DOS must keep its cached disk ID after a silent swap"
        );
        // A read job after a silent swap fails (the DOS did not re-read the new disk).
        let result = job(&mut drive, &mut bridge, 0x80, 18, 0, 4_000_000);
        assert_ne!(
            result, 0x01,
            "Silent swap must not read new disk as if the DOS had noticed"
        );
    }
}

#[test]
fn test_no_sync_track_times_out_cleanly_and_emulator_stays_alive() {
    let bytes = make_d64(*b"FF", 0x5555_6666);
    let (mut drive, mut bridge) = common::setup_drive(true, 8);
    let img = block_on(D64Image::new(MemoryStorage::new(bytes)));
    let mut runner = common::DiskRunner {
        image: AnyDiskImage::<MemoryStorage<'static>, DummySource>::D64(img),
        last_half_track: 255,
    };
    let no_sync_track = 20u8;
    let no_sync_ht = track_to_half_track(no_sync_track);
    bridge.sync_hook = Some(Box::new(move |buffer| {
        let manager = buffer.split().0;
        let ht = manager.get_head_half_track();
        if ht == no_sync_ht {
            if runner.last_half_track != no_sync_ht {
                manager.duplicate_active_to_inactive();
                let inactive = manager.get_dormant_buffer_mut();
                let zone = default_speed_zone(ht);
                let len = speed_zone_capacity(zone);
                let data = unsafe { &mut *inactive.data };
                data[..len].fill(0x55);
                manager.commit_loaded_track(
                    TrackIdentifier::new(ht, zone),
                    TrackLayout::Accurate,
                    len,
                );
                runner.last_half_track = no_sync_ht;
            }
        } else {
            if runner.last_half_track == no_sync_ht {
                runner.last_half_track = 255;
            }
            runner.sync(buffer);
        }
    }));
    tick_cycles(&mut drive, &mut bridge, 2_500_000);

    job_ok(&mut drive, &mut bridge, 0xB0, no_sync_track, 0);
    let start = drive.cycles;
    let result = job(&mut drive, &mut bridge, 0x80, no_sync_track, 0, 10_000_000);
    let elapsed = drive.cycles.wrapping_sub(start);
    assert_ne!(
        result, 0x01,
        "Reading a track with no SYNC must time out, not succeed"
    );
    assert!(
        elapsed < 10_000_000,
        "No-SYNC read must complete with an error within the bounded timeout"
    );

    // Emulator remains responsive: a normal track still reads correctly afterwards.
    job_ok(&mut drive, &mut bridge, 0xB0, 18, 0);
    job_ok(&mut drive, &mut bridge, 0x80, 18, 0);
    assert_sector_matches(&drive, bytes, 18, 0);
}
