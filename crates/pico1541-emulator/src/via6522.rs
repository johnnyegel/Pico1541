//! A functional implementation of the MOS 6522 VIA.
//!
//! This module provides a detailed simulation of the 6522 VIA,
//! including timers, interrupts, and I/O ports.
//! However, the functionality is simplified to cover what is actually
//! used by the 1541 hardware, and some features (like the shift register)
//! is simplified to only fire interrupts without actually shifting data.

#[cfg(feature = "debug")]
use crate::MemoryMonitor;
#[allow(unused_imports)]
use pico1541_common::context::ViaHardware;

#[derive(Clone, Copy, Default)]
pub struct Via6522 {
    orb: u8,
    ora: u8,
    ddrb: u8,
    ddra: u8,
    t1c: u16,
    t1l: u16,
    t1_pb7: bool,
    t1_irq_armed: bool,
    t1_reload_pending: bool,
    t2c: u16,
    t2l: u8,
    t2_irq_armed: bool,
    sr: u8,
    acr: u8,
    pcr: u8,
    ifr: u8,
    ier: u8,
    in_a: u8,
    in_b: u8,
    irq: bool,
    latch_a: u8,
    latch_b: u8,
    last_ca1: bool,
    last_cb1: bool,
    last_ca2: bool,
    last_cb2: bool,
    sr_cycles: u32,
    active_mask: u8,
}

impl Via6522 {
    pub const T1_ACTIVE: u8 = 0x01;
    pub const T2_ACTIVE: u8 = 0x02;
    pub const SR_ACTIVE: u8 = 0x04;
    pub fn new() -> Self {
        Self {
            ier: 0x00,
            in_a: 0xFF, // Default to floating high
            in_b: 0xFF, // Default to floating high
            ..Default::default()
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    #[inline(always)]
    pub fn has_irq(&self) -> bool {
        self.irq
    }

    #[inline(always)]
    pub fn set_pa_in(&mut self, val: u8) {
        self.in_a = val;
    }

    #[inline(always)]
    pub fn set_pb_in(&mut self, val: u8) {
        self.in_b = val;
    }

    #[inline(always)]
    pub fn pb_in(&self) -> u8 {
        self.in_b
    }

    #[inline(always)]
    pub fn pa_in(&self) -> u8 {
        self.in_a
    }

    #[inline(always)]
    pub fn pcr(&self) -> u8 {
        self.pcr
    }

    #[inline(always)]
    pub fn ora(&self) -> u8 {
        self.ora
    }

    #[inline(always)]
    pub fn active_mask(&self) -> u8 {
        self.active_mask
    }

    #[inline(always)]
    pub fn t1c(&self) -> u16 {
        self.t1c
    }

    #[inline(always)]
    pub fn t2c(&self) -> u16 {
        self.t2c
    }

    #[inline(always)]
    pub fn sr_cycles(&self) -> u32 {
        self.sr_cycles
    }

    #[inline(always)]
    #[link_section = ".core1_text"]
    fn trigger_sr(&mut self) {
        let sr_mode = (self.acr >> 2) & 0x07;
        if sr_mode == 0 || sr_mode == 4 {
            // Disabled or Mode 4 (free running out, no IRQ)
            self.active_mask &= !Self::SR_ACTIVE;
            return;
        }

        self.active_mask |= Self::SR_ACTIVE;
        if sr_mode == 1 || sr_mode == 5 {
            // Timer 2 controlled
            let t2l = self.t2l as u32;
            self.sr_cycles = 16 * (t2l + 2);
        } else if sr_mode == 2 || sr_mode == 6 {
            // System clock (phi2) controlled
            self.sr_cycles = 16;
        } else {
            // External clock (CB1). Not implemented internally here.
            self.active_mask &= !Self::SR_ACTIVE;
        }
    }

    /// Read a byte from a VIA register.

    #[inline(always)]
    #[link_section = ".core1_text"]
    pub fn read(&mut self, addr: u16) -> u8 {
        let register = (addr & 0x0F) as usize;
        match register {
            0x00 => {
                // IRB
                self.ifr &= !0x18; // Clear CB1 and CB2 interrupt flags
                self.update_irq();
                if (self.acr & 0x02) != 0 {
                    self.latch_b
                } else {
                    let pb = self.in_b;
                    (self.orb & self.ddrb) | (pb & !self.ddrb)
                }
            }
            0x01 => {
                // IRA
                self.ifr &= !0x03; // Clear CA1 and CA2 interrupt flags
                self.update_irq();
                if (self.acr & 0x01) != 0 {
                    self.latch_a
                } else {
                    let pa = self.in_a;
                    (self.ora & self.ddra) | (pa & !self.ddra)
                }
            }
            0x02 => self.ddrb,
            0x03 => self.ddra,
            0x04 => {
                // T1C-L
                self.ifr &= !0x40; // Clear T1 interrupt flag
                self.update_irq();
                (self.t1c & 0xFF) as u8
            }
            0x05 => (self.t1c >> 8) as u8,   // T1C-H
            0x06 => (self.t1l & 0xFF) as u8, // T1L-L
            0x07 => (self.t1l >> 8) as u8,   // T1L-H
            0x08 => {
                // T2C-L
                self.ifr &= !0x20; // Clear T2 interrupt flag
                self.update_irq();
                (self.t2c & 0xFF) as u8
            }
            0x09 => (self.t2c >> 8) as u8, // T2C-H
            0x0A => {
                // SR
                self.ifr &= !0x04; // Clear SR interrupt flag
                self.update_irq();
                self.trigger_sr();
                self.sr
            }
            0x0B => self.acr,
            0x0C => self.pcr,
            0x0D => self.ifr,
            0x0E => self.ier | 0x80, // Bit 7 is always 1 on read
            0x0F => {
                // IRA (no handshake)
                if (self.acr & 0x01) != 0 {
                    self.latch_a
                } else {
                    let pa = self.in_a;
                    (self.ora & self.ddra) | (pa & !self.ddra)
                }
            }
            _ => 0,
        }
    }

    /// Write a byte to a VIA register.
    #[inline(always)]
    #[link_section = ".core1_text"]
    pub fn write(&mut self, addr: u16, value: u8) {
        let register = (addr & 0x0F) as usize;
        match register {
            0x00 => {
                // ORB
                self.orb = value;
                self.ifr &= !0x18; // Clear CB1 and CB2 interrupt flags
                self.update_irq();
            }
            0x01 => {
                // ORA
                self.ora = value;
                self.ifr &= !0x03; // Clear CA1 and CA2 interrupt flags
                self.update_irq();
            }
            0x02 => {
                self.ddrb = value;
            }
            0x03 => {
                self.ddra = value;
            }
            0x04 => self.t1l = (self.t1l & 0xFF00) | (value as u16), // T1L-L
            0x05 => {
                // T1C-H (starts T1)
                self.t1l = (self.t1l & 0x00FF) | ((value as u16) << 8);
                self.t1c = self.t1l;
                self.t1_irq_armed = true;
                self.t1_reload_pending = false;
                self.active_mask |= Self::T1_ACTIVE;
                self.ifr &= !0x40; // Clear T1 interrupt flag
                self.update_irq();
            }
            0x06 => self.t1l = (self.t1l & 0xFF00) | (value as u16), // T1L-L (latch only)
            0x07 => {
                // T1L-H (latch only)
                self.t1l = (self.t1l & 0x00FF) | ((value as u16) << 8);
                self.ifr &= !0x40; // Clear T1 interrupt flag
                self.update_irq();
            }
            0x08 => self.t2l = value, // T2C-L
            0x09 => {
                // T2C-H (starts T2)
                self.t2c = ((value as u16) << 8) | (self.t2l as u16);
                self.t2_irq_armed = true;
                self.active_mask |= Self::T2_ACTIVE;
                self.ifr &= !0x20; // Clear T2 interrupt flag
                self.update_irq();
            }
            0x0A => {
                // SR
                self.sr = value;
                self.ifr &= !0x04; // Clear SR interrupt flag
                self.update_irq();
                self.trigger_sr();
            }
            0x0B => self.acr = value,
            0x0C => self.pcr = value,
            0x0D => {
                // IFR
                self.ifr &= !value;
                self.update_irq();
            }
            0x0E => {
                // IER
                if (value & 0x80) != 0 {
                    self.ier |= value & 0x7F;
                } else {
                    self.ier &= !value;
                }
                self.update_irq();
            }
            0x0F => {
                self.ora = value; // ORA (no handshake)
            }
            _ => {}
        }
    }

    /// Update the IRQ status based on IFR and IER.

    #[inline(always)]
    #[link_section = ".core1_text"]
    fn update_irq(&mut self) {
        let pending = self.ifr & self.ier & 0x7F;
        self.irq = pending != 0;
        let irq_bit = (self.irq as u8) << 7;
        self.ifr = (self.ifr & 0x7F) | irq_bit;
    }

    /// This method is called on each CPU cycle.

    #[inline(always)]
    #[link_section = ".core1_text"]
    pub fn any_active(&self) -> bool {
        self.active_mask != 0
    }

    /// This method is called on each CPU cycle.

    #[inline(always)]
    #[link_section = ".core1_text"]
    fn tick_t1(&mut self, mut delta: u32) {
        if self.t1_reload_pending {
            self.t1c = self.t1l;
            self.t1_reload_pending = false;
            delta -= 1;
            if delta == 0 {
                return;
            }
        }

        if (self.t1c as u32) < delta {
            if (self.acr & 0x40) != 0 {
                // Free-running mode: period is (t1l + 2) cycles (0 -> 0xFFFF [IFR] -> t1l)
                self.ifr |= 0x40;
                self.t1_pb7 = !self.t1_pb7;
                let rem = delta - (self.t1c as u32);
                let period = (self.t1l as u32) + 2;
                let rem_mod = (rem - 1) % period;
                if rem_mod == 0 {
                    self.t1c = 0xFFFF;
                    self.t1_reload_pending = true;
                } else {
                    self.t1c = self.t1l.wrapping_sub((rem_mod - 1) as u16);
                }
                self.update_irq();
            } else {
                // One-shot mode: fires IFR once, then continues decrementing freely forever
                if self.t1_irq_armed {
                    self.ifr |= 0x40;
                    self.t1_pb7 = !self.t1_pb7;
                    self.t1_irq_armed = false;
                    self.update_irq();
                }
                self.t1c = self.t1c.wrapping_sub(delta as u16);
            }
        } else {
            self.t1c -= delta as u16;
        }
    }

    #[inline(always)]
    #[link_section = ".core1_text"]
    pub fn tick_cycles(&mut self, delta: u32) {
        if delta == 0 || self.active_mask == 0 {
            return;
        }

        match self.active_mask {
            1 => {
                self.tick_t1(delta);
            }
            _ => {
                // --- Timer 1 ---
                if (self.active_mask & Self::T1_ACTIVE) != 0 {
                    self.tick_t1(delta);
                }

                // --- Timer 2 ---
                if (self.active_mask & Self::T2_ACTIVE) != 0 && (self.acr & 0x20) == 0 {
                    if (self.t2c as u32) < delta {
                        if self.t2_irq_armed {
                            self.ifr |= 0x20;
                            self.t2_irq_armed = false;
                            self.update_irq();
                        }
                        self.t2c = self.t2c.wrapping_sub(delta as u16);
                    } else {
                        self.t2c -= delta as u16;
                    }
                }

                // --- Shift Register (Simplified) ---
                if (self.active_mask & Self::SR_ACTIVE) != 0 {
                    if self.sr_cycles > delta {
                        self.sr_cycles -= delta;
                    } else {
                        self.sr_cycles = 0;
                        self.ifr |= 0x04;
                        self.active_mask &= !Self::SR_ACTIVE;
                        self.update_irq();
                    }
                }
            }
        }
    }

    /// Convenience function to get the value of PB, masked by the direction register.
    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn get_pb_out(&self) -> u8 {
        self.orb & self.ddrb
    }

    /// Convenience function to get the value of PA, masked by the direction register.
    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn get_pa_out(&self) -> u8 {
        self.ora & self.ddra
    }

    /// Convenience function to get the value of CB1, if it an output
    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn get_ca2_out(&self) -> Option<bool> {
        match self.pcr & 0b0000_1110 {
            0b0000_1100 => Option::Some(false),
            0b0000_1110 => Option::Some(true),
            0b0000_1010 => Option::Some(true), // Pulse output (goes low on read, high on CA1)
            _ => Option::None,
        }
    }

    /// Convenience function to get the value of CB2, if it an output
    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn get_cb2_out(&self) -> Option<bool> {
        match self.pcr & 0b1110_0000 {
            0b1100_0000 => Option::Some(false),
            0b1110_0000 => Option::Some(true),
            _ => Option::None,
        }
    }

    /// Trigger the CA1 IRQ and Latch PA, regardless of the Edge configuration
    /// (Fast convenience method, but this is NOT exact behavior)
    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn ca1_irq(&mut self) {
        self.ifr |= 0x02;
        self.update_irq();
        if (self.acr & 0x01) != 0 {
            self.latch_a = (self.ora & self.ddra) | (self.in_a & !self.ddra);
        }
    }

    /// Trigger the CA2 IRQ, regardless of the Edge configuration
    /// (Fast convenience method, but this is NOT exact behavior)
    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn ca2_irq(&mut self) {
        self.ifr |= 0x01;
        self.update_irq();
    }

    /// Trigger the CA1 edge IRQ, when we already know that the edge has changed
    /// (Fast convenience method, but this is NOT exact behavior)
    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn ca1_edge(&mut self, edge: bool) {
        self.last_ca1 = edge;
        let positive_edge = (self.pcr & 0x01) != 0;

        if edge == positive_edge {
            self.ca1_irq();
        }
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn set_ca1(&mut self, val: bool) {
        let positive_edge = (self.pcr & 0x01) != 0;
        if (val && !self.last_ca1 && positive_edge) || (!val && self.last_ca1 && !positive_edge) {
            self.ca1_irq();
        }
        self.last_ca1 = val;
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn set_ca2(&mut self, val: bool) {
        if (self.pcr & 0x08) == 0 {
            let positive_edge = (self.pcr & 0x04) != 0;
            if (val && !self.last_ca2 && positive_edge) || (!val && self.last_ca2 && !positive_edge)
            {
                self.ca2_irq();
            }
        }
        self.last_ca2 = val;
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn set_cb1(&mut self, val: bool) {
        let positive_edge = (self.pcr & 0x10) != 0;
        if (val && !self.last_cb1 && positive_edge) || (!val && self.last_cb1 && !positive_edge) {
            self.ifr |= 0x10;
            self.update_irq();
            if (self.acr & 0x02) != 0 {
                self.latch_b = (self.orb & self.ddrb) | (self.in_b & !self.ddrb);
            }
        }
        self.last_cb1 = val;
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn set_cb2(&mut self, val: bool) {
        if (self.pcr & 0x80) == 0 {
            let positive_edge = (self.pcr & 0x40) != 0;
            if (val && !self.last_cb2 && positive_edge) || (!val && self.last_cb2 && !positive_edge)
            {
                self.ifr |= 0x08;
                self.update_irq();
            }
        }
        self.last_cb2 = val;
    }
}

#[cfg(feature = "debug")]
impl MemoryMonitor for Via6522 {
    /// Peek at a VIA register without side effects.ge
    fn peek<H: ViaHardware>(&mut self, addr: u16, _hw: &mut H) -> u8 {
        let register = (addr & 0x0F) as usize;
        match register {
            0x00 => {
                // IRB
                if (self.acr & 0x02) != 0 {
                    self.latch_b
                } else {
                    (self.orb & self.ddrb) | (self.in_b & !self.ddrb)
                }
            }
            0x01 => {
                // IRA
                if (self.acr & 0x01) != 0 {
                    self.latch_a
                } else {
                    (self.ora & self.ddra) | (self.in_a & !self.ddra)
                }
            }
            0x02 => self.ddrb,
            0x03 => self.ddra,
            0x04 => (self.t1c & 0xFF) as u8,
            0x05 => (self.t1c >> 8) as u8,
            0x06 => (self.t1l & 0xFF) as u8,
            0x07 => (self.t1l >> 8) as u8,
            0x08 => (self.t2c & 0xFF) as u8,
            0x09 => (self.t2c >> 8) as u8,
            0x0A => self.sr,
            0x0B => self.acr,
            0x0C => self.pcr,
            0x0D => self.ifr,
            0x0E => self.ier | 0x80,
            0x0F => {
                // IRA (no handshake)
                if (self.acr & 0x01) != 0 {
                    self.latch_a
                } else {
                    (self.ora & self.ddra) | (self.in_a & !self.ddra)
                }
            }
            _ => 0,
        }
    }

    fn poke<H: ViaHardware>(&mut self, _addr: u16, _value: u8, _hw: &mut H) {
        // NOT implemented yet!
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_timer1_oneshot() {
        let mut via = Via6522::new();
        via.write(0x0E, 0xC0);
        via.write(0x04, 0x0A);
        via.write(0x05, 0x00);
        assert!(via.active_mask & Via6522::T1_ACTIVE != 0);
        for _ in 0..11 {
            via.tick_cycles(1);
        }
        assert!(via.ifr & 0x40 != 0);
        assert!(via.irq);
        assert!(!via.t1_irq_armed);
        assert_eq!(via.t1c(), 0xFFFF);
        // Real 6522 keeps counting down in one-shot mode without re-arming IRQ
        let _ = via.read(0x04); // Clear IFR
        via.tick_cycles(1);
        assert_eq!(via.t1c(), 0xFFFE);
        assert_eq!(via.ifr & 0x40, 0);
    }

    #[test]
    fn test_timer1_freerun_period_n_plus_2() {
        let mut via = Via6522::new();
        via.write(0x0B, 0x40); // Free-running T1
        via.write(0x0E, 0xC0); // Enable T1 IRQ
        via.write(0x04, 0x0A); // N = 10 -> period = 12
        via.write(0x05, 0x00);

        // First underflow at cycle 11 (N + 1)
        for _ in 0..10 {
            via.tick_cycles(1);
            assert_eq!(via.ifr & 0x40, 0);
        }
        via.tick_cycles(1);
        assert_ne!(via.ifr & 0x40, 0);
        assert_eq!(via.t1c(), 0xFFFF);
        let _ = via.read(0x04); // Clear IFR

        // Cycle 12 reloads N=10, then 11 more cycles to next underflow (total 12 = N + 2)
        for _ in 0..11 {
            via.tick_cycles(1);
            assert_eq!(via.ifr & 0x40, 0);
        }
        via.tick_cycles(1);
        assert_ne!(via.ifr & 0x40, 0);
        assert_eq!(via.t1c(), 0xFFFF);
    }

    #[test]
    fn test_timer1_freerun_multi_cycle_uses_n_plus_2_period() {
        let mut via = Via6522::new();
        via.write(0x0B, 0x40); // Free-running T1
        via.write(0x0E, 0xC0); // Enable T1 IRQ
        via.write(0x04, 0x0A); // N = 10 -> period = 12
        via.write(0x05, 0x00);

        // Delta spans more than one period: t1c = N - ((rem - 1) % (N + 2) - 1) = 9.
        via.tick_cycles(25);
        assert_ne!(via.ifr & 0x40, 0);
        assert_eq!(via.t1c(), 9);
    }

    #[test]
    fn test_timer2_counts_down_read_and_underflow() {
        let mut via = Via6522::new();
        via.write(0x0E, 0xA0); // Enable T2 IRQ
        via.write(0x08, 0x0A); // T2L = 10
        via.write(0x09, 0x00); // Start T2 at 10

        via.tick_cycles(3);
        assert_eq!(via.t2c(), 7);
        assert_eq!(via.read(0x08), 7, "T2C-L read must reflect current counter");
        assert_eq!(via.ifr & 0x20, 0);

        via.tick_cycles(7);
        assert_eq!(via.t2c(), 0);
        via.tick_cycles(1);
        assert_ne!(via.ifr & 0x20, 0, "T2 underflow must latch IFR flag");
        assert!(via.irq);
    }

    #[test]
    fn test_latching() {
        let mut via = Via6522::new();
        via.write(0x0B, 0x01);
        via.in_a = 0xAA;
        via.ca1_irq();
        via.in_a = 0xFF;
        assert_eq!(via.read(0x01), 0xAA);
    }
}
