use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use embassy_rp::pac::BUSCTRL;

static CONTENTION_PENDING: AtomicBool = AtomicBool::new(false);
static CONTENTION_SRAM0: AtomicU32 = AtomicU32::new(0);
static CONTENTION_SRAM1: AtomicU32 = AtomicU32::new(0);
static CONTENTION_SRAM2: AtomicU32 = AtomicU32::new(0);
static CONTENTION_SRAM3: AtomicU32 = AtomicU32::new(0);

/// Configures the 4 RP2040/RP2350 performance counters to track AHB collisions on SRAM 0-3.
#[inline(always)]
pub fn configure_sram_contention_counters() {
    // Assign the specific events to the 4 available counters
    BUSCTRL.perfsel(0).write(|w| w.set_perfsel(14.into())); // SRAM0 contested
    BUSCTRL.perfsel(1).write(|w| w.set_perfsel(12.into())); // SRAM1 contested
    BUSCTRL.perfsel(2).write(|w| w.set_perfsel(10.into())); // SRAM2 contested
    BUSCTRL.perfsel(3).write(|w| w.set_perfsel(8.into())); // SRAM3 contested
}

/// Clears all 4 counters to 0, effectively starting the profiling.
#[link_section = ".core1_text"]
#[inline(always)]
pub fn start_profiling() {
    BUSCTRL
        .perfctr(0)
        .write_value(embassy_rp::pac::busctrl::regs::Perfctr(0));
    BUSCTRL
        .perfctr(1)
        .write_value(embassy_rp::pac::busctrl::regs::Perfctr(0));
    BUSCTRL
        .perfctr(2)
        .write_value(embassy_rp::pac::busctrl::regs::Perfctr(0));
    BUSCTRL
        .perfctr(3)
        .write_value(embassy_rp::pac::busctrl::regs::Perfctr(0));
}

/// Reads the counters lock-free on Core 1 and defers RTT logging to Core 0.
#[link_section = ".core1_text"]
#[inline(always)]
pub fn snapshot_profiling() {
    let collisions_0 = BUSCTRL.perfctr(0).read().0;
    let collisions_1 = BUSCTRL.perfctr(1).read().0;
    let collisions_2 = BUSCTRL.perfctr(2).read().0;
    let collisions_3 = BUSCTRL.perfctr(3).read().0;

    let total_collisions = collisions_0 + collisions_1 + collisions_2 + collisions_3;

    if total_collisions > 0 {
        CONTENTION_SRAM0.store(collisions_0, Ordering::Relaxed);
        CONTENTION_SRAM1.store(collisions_1, Ordering::Relaxed);
        CONTENTION_SRAM2.store(collisions_2, Ordering::Relaxed);
        CONTENTION_SRAM3.store(collisions_3, Ordering::Relaxed);
        CONTENTION_PENDING.store(true, Ordering::Release);
    }
}

/// Called on Core 0 to emit any deferred AHB contention warning without stalling Core 1.
pub fn flush_deferred_profiling_log() {
    if CONTENTION_PENDING.swap(false, Ordering::AcqRel) {
        let c0 = CONTENTION_SRAM0.load(Ordering::Relaxed);
        let c1 = CONTENTION_SRAM1.load(Ordering::Relaxed);
        let c2 = CONTENTION_SRAM2.load(Ordering::Relaxed);
        let c3 = CONTENTION_SRAM3.load(Ordering::Relaxed);
        let total_collisions = c0 + c1 + c2 + c3;
        defmt::warn!(
            "AHB Contention! Total: {} (SRAM0: {}, SRAM1: {}, SRAM2: {}, SRAM3: {})",
            total_collisions,
            c0,
            c1,
            c2,
            c3
        );
    }
}
