use core::sync::atomic::Ordering;

use pico1541_common::DLOAD_WILDCARD_FIX_ENABLED;

const MEMORY_SIZE: usize = 32768;

/// Computes the 1541-II ROM checksum for an 8KB block matching the 6502 self-test loop at $EAC9.
fn compute_rom_8k_checksum(rom_8k: &[u8]) -> u8 {
    let mut reg_76: u8 = 0xE0;
    let mut acc: u8 = 0;
    let mut carry: u8 = 0;
    for _ in 0..0x20 {
        reg_76 = reg_76.wrapping_sub(1);
        let page_offset = (reg_76.wrapping_sub(0xC0) as usize) * 256;
        for y in 0..256 {
            let b = rom_8k[page_offset + y];
            let s = (acc as u16) + (b as u16) + (carry as u16);
            acc = (s & 0xFF) as u8;
            carry = (s > 0xFF) as u8;
        }
    }
    let s = (acc as u16) + (carry as u16);
    (s & 0xFF) as u8
}

pub struct Memory {
    data: &'static mut [u8; MEMORY_SIZE],
}

impl Memory {
    #[inline(always)]
    pub fn new(data: &'static mut [u8; MEMORY_SIZE]) -> Self {
        data.fill(0);
        Self { data }
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn read(&self, addr: u16) -> u8 {
        if addr < 0x8000 {
            self.data[(addr & 0x07FF) as usize]
        } else {
            self.data[(addr & 0x7FFF) as usize]
        }
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn get_ptr(&self, addr: u16) -> *const u8 {
        if addr < 0x8000 {
            &self.data[(addr & 0x07FF) as usize] as *const u8
        } else {
            &self.data[(addr & 0x7FFF) as usize] as *const u8
        }
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn write(&mut self, addr: u16, val: u8) -> bool {
        if addr < 0x8000 {
            let index = (addr & 0x07FF) as usize;
            self.data[index] = val;

            // Return true if IEC listen/talk addresses were updated
            return index.wrapping_sub(0x0077) <= 1;
        }
        false
    }

    #[inline(always)]
    pub fn load_rom(&mut self, rom: &'static [u8; 16384]) {
        self.data[0x4000..0x8000].copy_from_slice(rom);

        // Extended 7-type directory tables at 6502 address $BF00 ($3F00 in self.data)
        // Indices: 0=DEL, 1=SEQ, 2=PRG, 3=USR, 4=REL, 5=CBM, 6=DIR
        self.data[0x3F00..0x3F08].copy_from_slice(b"DSPURCD\x00"); // ext_typlst ($BF00)
        self.data[0x3F08..0x3F10].copy_from_slice(b"EERSEBI\x00"); // ext_tp1lst ($BF08)
        self.data[0x3F10..0x3F18].copy_from_slice(b"LQGRLMR\x00"); // ext_tp2lst ($BF10)

        // Dynamically detect directory type formatting pattern in ROM (trnsfr.s):
        // LDA tp2,Y (B9 xx xx)
        // STA nambuf,X (9D xx xx)
        // DEX (CA)
        // LDA tp1,Y (B9 xx xx)
        // STA nambuf,X (9D xx xx)
        // DEX (CA)
        // LDA typ,Y (B9 xx xx)
        // STA nambuf,X (9D xx xx)
        let rom_slice = &mut self.data[0x4000..0x8000];
        let mut patched = false;
        let orig_chk = compute_rom_8k_checksum(&rom_slice[0..0x2000]);

        // Bound with saturating_sub(20) to ensure i + 20 never exceeds rom_slice.len()
        for i in 0..(rom_slice.len().saturating_sub(20)) {
            if rom_slice[i] == 0xB9
                && rom_slice[i + 3] == 0x9D
                && rom_slice[i + 6] == 0xCA
                && rom_slice[i + 7] == 0xB9
                && rom_slice[i + 10] == 0x9D
                && rom_slice[i + 13] == 0xCA
                && rom_slice[i + 14] == 0xB9
                && rom_slice[i + 17] == 0x9D
            {
                if rom_slice[i + 4..i + 6] == rom_slice[i + 11..i + 13]
                    && rom_slice[i + 4..i + 6] == rom_slice[i + 18..i + 20]
                {
                    // Repoint table lookups to our clean extension table at $BF00
                    rom_slice[i + 1] = 0x10;
                    rom_slice[i + 2] = 0xBF; // $BF10: ext_tp2lst
                    rom_slice[i + 8] = 0x08;
                    rom_slice[i + 9] = 0xBF; // $BF08: ext_tp1lst
                    rom_slice[i + 15] = 0x00;
                    rom_slice[i + 16] = 0xBF; // $BF00: ext_typlst
                    patched = true;
                    break;
                }
            }
        }

        // Patched fndfil type check at $C4C9:
        //   LDA typflg ($0296)
        //   BEQ $C4D7        ; accept any type when no type filter requested
        //   LDA pattyp,X ($E7)
        //   AND #$07
        //   CMP typflg
        //   BNE $C4B5
        //   RTS
        //
        // A wildcard load without an explicit type filter (e.g. ":*" used by
        // KCS / FC3 DLOAD without a filename) currently accepts the first valid
        // directory entry, even if it is not a PRG (a DIR in a virtual directory
        // or a DEL separator entry on a D64). The later open type check then
        // rejects it. For normal load/open commands with a wildcard pattern and
        // typflg == 0, require PRG entries. Directory listings (cmdnum == $0C)
        // and other commands retain the stock accept-any-type behaviour.
        const FNDFIL_FILTER_PATTERN: [u8; 15] = [
            0xAD, 0x96, 0x02, // LDA $0296 (typflg)
            0xF0, 0x09,       // BEQ $C4D7
            0xB5, 0xE7,       // LDA pattyp,X
            0x29, 0x07,       // AND #$07
            0xCD, 0x96, 0x02, // CMP $0296
            0xD0, 0xDE,       // BNE $C4B5 (fndfil)
            0x60,             // RTS
        ];
        const DIR_FILTER_CAVE_ADDR: u16 = 0xBF20;
        let mut dir_filter_cave: Option<[u8; 41]> = None;

        if DLOAD_WILDCARD_FIX_ENABLED.load(Ordering::Relaxed) {
            if let Some(pos) = rom_slice
                .windows(FNDFIL_FILTER_PATTERN.len())
                .position(|window| window == FNDFIL_FILTER_PATTERN)
            {
                // The original BNE target is 0x14 bytes before the pattern start.
                let reject_addr = 0xC000u16.wrapping_add((pos as u16).wrapping_sub(0x14));
                let typflg_lo = rom_slice[pos + 1];
                let typflg_hi = rom_slice[pos + 2];
                let pattyp_zp = rom_slice[pos + 6];

                // Replace `LDA typflg` with `JMP $BF20`.
                rom_slice[pos..pos + 3].copy_from_slice(&[
                    0x4C,
                    DIR_FILTER_CAVE_ADDR as u8,
                    (DIR_FILTER_CAVE_ADDR >> 8) as u8,
                ]);

                let mut cave = [0xEAu8; 41];
                // 0: LDA $022A (cmdnum); load/open uses cmdnum 0, dir listing uses $0C.
                cave[0..3].copy_from_slice(&[0xAD, 0x2A, 0x02]);
                // 3: BNE original_typflg (offset 23)
                cave[3..5].copy_from_slice(&[0xD0, 0x12]);
                // 5: LDA typflg
                cave[5..8].copy_from_slice(&[0xAD, typflg_lo, typflg_hi]);
                // 8: BNE explicit_check (offset 28)
                cave[8..10].copy_from_slice(&[0xD0, 0x12]);
                // 10: LDA pattyp,X ; 12: BPL accept (bit7 clear = exact name, no pattern flag)
                cave[10..12].copy_from_slice(&[0xB5, pattyp_zp]);
                cave[12..14].copy_from_slice(&[0x10, 0x17]);
                // 14: LDA pattyp,X ; 16: AND #$07 ; 18: CMP #$02 (PRG) ; 20: BNE reject
                cave[14..16].copy_from_slice(&[0xB5, pattyp_zp]);
                cave[16..18].copy_from_slice(&[0x29, 0x07]);
                cave[18..20].copy_from_slice(&[0xC9, 0x02]);
                cave[20..22].copy_from_slice(&[0xD0, 0x10]);
                // 22: RTS accept
                cave[22] = 0x60;
                // 23: original_typflg: LDA typflg ; 26: BEQ accept (offset 37)
                cave[23..26].copy_from_slice(&[0xAD, typflg_lo, typflg_hi]);
                cave[26..28].copy_from_slice(&[0xF0, 0x09]);
                // 28: explicit_check: LDA pattyp,X ; 30: AND #$07 ; 32: CMP typflg
                cave[28..30].copy_from_slice(&[0xB5, pattyp_zp]);
                cave[30..32].copy_from_slice(&[0x29, 0x07]);
                cave[32..35].copy_from_slice(&[0xCD, typflg_lo, typflg_hi]);
                // 35: BNE reject (offset 38)
                cave[35..37].copy_from_slice(&[0xD0, 0x01]);
                // 37: RTS accept ; 38: JMP reject
                cave[37] = 0x60;
                cave[38..41].copy_from_slice(&[0x4C, reject_addr as u8, (reject_addr >> 8) as u8]);

                dir_filter_cave = Some(cave);
                patched = true;
            }
        }

        // If the ROM was patched and is in the $C000..$DFFF block, adjust cchksm at rom_slice[0]
        // ($C000) so the 1541-II boot self-test checksum remains 100% valid.
        if patched {
            for cand in 0..=255 {
                rom_slice[0] = cand;
                if compute_rom_8k_checksum(&rom_slice[0..0x2000]) == orig_chk {
                    break;
                }
            }
            debug_assert_eq!(
                compute_rom_8k_checksum(&rom_slice[0..0x2000]),
                orig_chk,
                "Failed to repair 1541-II ROM checksum"
            );
        }

        let cave_offset = (DIR_FILTER_CAVE_ADDR & 0x7FFF) as usize;
        if let Some(cave) = dir_filter_cave {
            self.data[cave_offset..cave_offset + cave.len()].copy_from_slice(&cave);
        } else {
            self.data[cave_offset..cave_offset + 41].fill(0);
        }
    }

    #[inline(always)]
    pub fn reset(&mut self) {
        self.data[0..0x0800].fill(0);
    }

    #[link_section = ".core1_text"]
    #[inline(always)]
    pub fn get_iec_addresses(&self) -> (u8, u8) {
        (self.data[0x0077], self.data[0x0078])
    }
}

impl core::ops::Index<usize> for Memory {
    type Output = u8;
    #[inline(always)]
    fn index(&self, index: usize) -> &Self::Output {
        &self.data[index]
    }
}

impl core::ops::IndexMut<usize> for Memory {
    #[inline(always)]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.data[index]
    }
}

impl core::ops::Index<core::ops::Range<usize>> for Memory {
    type Output = [u8];
    #[inline(always)]
    fn index(&self, index: core::ops::Range<usize>) -> &Self::Output {
        &self.data[index]
    }
}

impl core::ops::IndexMut<core::ops::Range<usize>> for Memory {
    #[inline(always)]
    fn index_mut(&mut self, index: core::ops::Range<usize>) -> &mut Self::Output {
        &mut self.data[index]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extended_directory_tables_and_rom_patch() {
        let mut sys_mem = [0u8; MEMORY_SIZE];
        let mut memory = Memory::new(unsafe {
            &mut *core::ptr::addr_of_mut!(sys_mem)
        });

        // Construct a synthetic 16KB ROM containing the 1541 DOS trnsfr routine pattern
        static mut TEST_ROM: [u8; 16384] = [0xEA; 16384];
        let rom = unsafe { &mut *core::ptr::addr_of_mut!(TEST_ROM) };
        let offset = 0x074E; // standard trnsfr offset in 1541-II
        // Opcode pattern:
        // LDA $FEC5,Y; STA $02B1,X; DEX
        rom[offset] = 0xB9; rom[offset + 1] = 0xC5; rom[offset + 2] = 0xFE;
        rom[offset + 3] = 0x9D; rom[offset + 4] = 0xB1; rom[offset + 5] = 0x02;
        rom[offset + 6] = 0xCA;
        // LDA $FEC0,Y; STA $02B1,X; DEX
        rom[offset + 7] = 0xB9; rom[offset + 8] = 0xC0; rom[offset + 9] = 0xFE;
        rom[offset + 10] = 0x9D; rom[offset + 11] = 0xB1; rom[offset + 12] = 0x02;
        rom[offset + 13] = 0xCA;
        // LDA $FEBB,Y; STA $02B1,X
        rom[offset + 14] = 0xB9; rom[offset + 15] = 0xBB; rom[offset + 16] = 0xFE;
        rom[offset + 17] = 0x9D; rom[offset + 18] = 0xB1; rom[offset + 19] = 0x02;

        let expected_chk = compute_rom_8k_checksum(&rom[0..0x2000]);
        memory.load_rom(rom);

        // Verify extended tables at $BF00
        assert_eq!(memory.read(0xBF00), b'D'); // DEL
        assert_eq!(memory.read(0xBF08), b'E');
        assert_eq!(memory.read(0xBF10), b'L');

        assert_eq!(memory.read(0xBF00 + 2), b'P'); // PRG
        assert_eq!(memory.read(0xBF08 + 2), b'R');
        assert_eq!(memory.read(0xBF10 + 2), b'G');

        // Type 6 is DIR
        assert_eq!(memory.read(0xBF00 + 6), b'D');
        assert_eq!(memory.read(0xBF08 + 6), b'I');
        assert_eq!(memory.read(0xBF10 + 6), b'R');

        // Verify ROM pattern was repointed to $BF10, $BF08, $BF00
        assert_eq!(memory.read(0xC000 + offset as u16 + 1), 0x10);
        assert_eq!(memory.read(0xC000 + offset as u16 + 2), 0xBF);
        assert_eq!(memory.read(0xC000 + offset as u16 + 8), 0x08);
        assert_eq!(memory.read(0xC000 + offset as u16 + 9), 0xBF);
        assert_eq!(memory.read(0xC000 + offset as u16 + 15), 0x00);
        assert_eq!(memory.read(0xC000 + offset as u16 + 16), 0xBF);

        // Verify checksum repair matches the pre-patch checksum
        assert_eq!(
            compute_rom_8k_checksum(&memory.data[0x4000..0x6000]),
            expected_chk
        );
    }


    #[test]
    fn test_fndfil_dir_filter_rom_patch() {
        let mut sys_mem = [0u8; MEMORY_SIZE];
        let mut memory = Memory::new(unsafe {
            &mut *core::ptr::addr_of_mut!(sys_mem)
        });

        static mut DIR_TEST_ROM: [u8; 16384] = [0xEA; 16384];
        let rom = unsafe { &mut *core::ptr::addr_of_mut!(DIR_TEST_ROM) };
        // fndfil type filter pattern at CPU $C4C9 -> ROM offset 0x4C9.
        let pattern: [u8; 15] = [
            0xAD, 0x96, 0x02, 0xF0, 0x09, 0xB5, 0xE7, 0x29, 0x07, 0xCD, 0x96, 0x02, 0xD0, 0xDE,
            0x60,
        ];
        rom[0x4C9..0x4C9 + pattern.len()].copy_from_slice(&pattern);

        memory.load_rom(rom);

        // Original entry now jumps to the $BF20 cave.
        assert_eq!(memory.read(0xC4C9), 0x4C);
        assert_eq!(memory.read(0xC4CA), 0x20);
        assert_eq!(memory.read(0xC4CB), 0xBF);

        // Cave checks cmdnum/typflg/pattyp; wildcard loads require PRG type.
        let cave = &memory.data[0x3F20..0x3F20 + 41];
        assert_eq!(&cave[0..3], &[0xAD, 0x2A, 0x02]); // LDA $022A (cmdnum)
        assert_eq!(&cave[3..5], &[0xD0, 0x12]);
        assert_eq!(&cave[5..8], &[0xAD, 0x96, 0x02]); // LDA typflg
        assert_eq!(&cave[8..10], &[0xD0, 0x12]);
        assert_eq!(&cave[10..12], &[0xB5, 0xE7]); // LDA pattyp,X
        assert_eq!(&cave[12..14], &[0x10, 0x17]);
        assert_eq!(&cave[18..20], &[0xC9, 0x02]); // CMP #2 (PRG)
        assert_eq!(cave[22], 0x60);
        // Reject branch jumps back to fndfil at $C4B5.
        assert_eq!(&cave[38..41], &[0x4C, 0xB5, 0xC4]);
    }

    #[test]
    fn test_rom_scanner_edge_bounds_safety() {
        let mut sys_mem = [0u8; MEMORY_SIZE];
        let mut memory = Memory::new(unsafe {
            &mut *core::ptr::addr_of_mut!(sys_mem)
        });

        // Place partial pattern bytes right at the very end of ROM
        static mut EDGE_ROM: [u8; 16384] = [0; 16384];
        let rom = unsafe { &mut *core::ptr::addr_of_mut!(EDGE_ROM) };
        rom[16375] = 0xB9;
        rom[16380] = 0xB9;
        rom[16383] = 0xB9;

        // Must not panic on out-of-bounds slicing
        memory.load_rom(rom);
    }
}

