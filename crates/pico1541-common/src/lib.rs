#![cfg_attr(not(test), no_std)]

pub mod context;
pub mod disk_info;
pub mod iec_com;
pub mod interface;
pub mod location;
pub mod magnetic_surface;
pub mod motor_sample;
pub mod snooper;
pub mod sound;
pub mod stepper_sample;
pub mod track_buffer;
pub mod util;

pub use iec_com::{IecComHostBus, IecCommander, IecError, IecTransaction};
pub use interface::{DriveEvent, HostInterface};
pub use location::DriveLocation;
pub use track_buffer::{
    slot_to_track_sector, track_sector_to_slot, Lfsr16, WeakBitRange, MAX_WEAK_RANGES,
};

pub static HALT_EMULATOR: portable_atomic::AtomicBool = portable_atomic::AtomicBool::new(false);
pub static VIRTUAL_FS_ACTIVE: portable_atomic::AtomicBool = portable_atomic::AtomicBool::new(true);
/// When enabled, the emulated 1541 DOS directory search skips non-PRG entries
/// for wildcard loads without an explicit file type (e.g. ":*" used by KCS/FC3
/// DLOAD without a filename). Can be disabled in the Settings menu for strict
/// stock 1541 wildcard behaviour.
pub static DLOAD_WILDCARD_FIX_ENABLED: portable_atomic::AtomicBool =
    portable_atomic::AtomicBool::new(true);
