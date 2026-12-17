#[cfg(feature = "rp235xa")]
use cortex_m::peripheral::DWT;
#[cfg(not(feature = "rp235xa"))]
use cortex_m::peripheral::SYST;

pub struct TimeKeeper {
    pub base_time: u32,
    pub idle_counter: u32,
    sys_clock_freq: u32,
}

impl TimeKeeper {
    #[cfg(feature = "rp235xa")]
    #[link_section = ".core1_text"]
    #[inline(always)]
    fn now() -> u32 {
        // 32-bit Cortex-M33 DWT cycle counter (~8.5s half-window at 250 MHz vs 33.5ms for 24-bit SysTick).
        DWT::cycle_count()
    }

    #[cfg(not(feature = "rp235xa"))]
    #[link_section = ".core1_text"]
    #[inline(always)]
    fn now() -> u32 {
        // SYST_CVR (Current Value Register) is a 24-bit down counter.
        // We invert it to a 24-bit up counter.
        0x00FFFFFF - SYST::get_current()
    }

    pub fn new(sys_clock_freq: u32) -> Self {
        Self {
            base_time: 0,
            idle_counter: 0,
            sys_clock_freq,
        }
    }

    pub fn init_on_core(&mut self) {
        #[cfg(feature = "rp235xa")]
        {
            // Enable per-core Cortex-M33 DWT cycle counter on Core 1.
            let mut cp = unsafe { cortex_m::Peripherals::steal() };
            cp.DCB.enable_trace();
            cp.DWT.enable_cycle_counter();
            self.base_time = Self::now();
        }
        #[cfg(not(feature = "rp235xa"))]
        {
            // Use the cortex_m HAL to safely configure SysTick ON THIS CORE.
            let mut syst = unsafe { cortex_m::Peripherals::steal().SYST };
            syst.set_clock_source(cortex_m::peripheral::syst::SystClkSource::Core);
            syst.set_reload(0x00FFFFFF);
            syst.clear_current();
            syst.enable_counter();
            self.base_time = Self::now();
        }
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn update_base(&mut self, current_cycles: u32) {
        // 1 cycle = 1 us. At Core frequency, 1us = (sys_clock_freq / 1_000_000) ticks.
        let current_ticks = current_cycles.wrapping_mul(self.sys_clock_freq / 1_000_000);
        #[cfg(feature = "rp235xa")]
        {
            self.base_time = Self::now().wrapping_sub(current_ticks);
        }
        #[cfg(not(feature = "rp235xa"))]
        {
            self.base_time = Self::now().wrapping_sub(current_ticks) & 0x00FFFFFF;
        }
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    fn spin_until_ticks(&mut self, target_ticks: u32) -> bool {
        #[cfg(feature = "rp235xa")]
        {
            let target_time = self.base_time.wrapping_add(target_ticks);
            let mut did_wait = false;
            if (target_time.wrapping_sub(Self::now()) as i32) > 0 {
                did_wait = true;
                while (target_time.wrapping_sub(Self::now()) as i32) > 0 {
                    self.idle_counter = self.idle_counter.wrapping_add(1);
                }
            }
            did_wait
        }
        #[cfg(not(feature = "rp235xa"))]
        {
            let target_time = self.base_time.wrapping_add(target_ticks) & 0x00FFFFFF;

            let mut did_wait = false;
            if target_time.wrapping_sub(Self::now()) & 0x00FFFFFF < 0x800000 {
                did_wait = true;

                while target_time.wrapping_sub(Self::now()) & 0x00FFFFFF < 0x800000 {
                    self.idle_counter = self.idle_counter.wrapping_add(1);
                }
            }
            did_wait
        }
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn spin_until(&mut self, target_cycle: u32) -> bool {
        let ticks_per_cycle = self.sys_clock_freq / 1_000_000;
        let target_ticks = target_cycle.wrapping_mul(ticks_per_cycle);
        self.spin_until_ticks(target_ticks)
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn spin_until_half_cycle(&mut self, target_cycle: u32) -> bool {
        let ticks_per_cycle = self.sys_clock_freq / 1_000_000;
        let target_ticks = target_cycle
            .wrapping_mul(ticks_per_cycle)
            .wrapping_add(ticks_per_cycle / 2);
        self.spin_until_ticks(target_ticks)
    }
}
