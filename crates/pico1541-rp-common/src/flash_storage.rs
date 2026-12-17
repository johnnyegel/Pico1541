use embassy_rp::flash::{Blocking, Flash};
use embassy_rp::peripherals::FLASH;
use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
use littlefs_rust::{Config, Error, Storage};

// RP2350 Pico 2 has 4MB of flash. We reserve 2MB for the internal LittleFS store starting at 1536KB.
pub const FS_OFFSET: usize = 1536 * 1024;
pub const FLASH_SECTOR_SIZE: usize = 4096;
pub const FS_BLOCK_COUNT: u32 = 512; // 512 blocks * 4KB = 2048 KB (2 MB)
pub const FS_READ_SIZE: u32 = 256;
pub const FS_PROG_SIZE: u32 = 256;
pub const FS_CACHE_SIZE: u32 = 256;
pub const FS_LOOKAHEAD_SIZE: u32 = 32;

pub fn littlefs_config() -> Config {
    let mut config = Config::new(FLASH_SECTOR_SIZE as u32, FS_BLOCK_COUNT);
    config.read_size = FS_READ_SIZE;
    config.prog_size = FS_PROG_SIZE;
    config.cache_size = FS_CACHE_SIZE;
    config.lookahead_size = FS_LOOKAHEAD_SIZE;
    config
}

pub struct FlashStorage<'d, const FLASH_SIZE: usize = { 4 * 1024 * 1024 }> {
    flash: Flash<'d, FLASH, Blocking, FLASH_SIZE>,
}

impl<'d, const FLASH_SIZE: usize> FlashStorage<'d, FLASH_SIZE> {
    pub fn new(flash: Flash<'d, FLASH, Blocking, FLASH_SIZE>) -> Self {
        Self { flash }
    }
}

impl<'d, const FLASH_SIZE: usize> Storage for FlashStorage<'d, FLASH_SIZE> {
    fn read(&mut self, block: u32, offset: u32, buf: &mut [u8]) -> Result<(), Error> {
        let abs_addr = (FS_OFFSET as u32) + (block * (FLASH_SECTOR_SIZE as u32)) + offset;
        self.flash.read(abs_addr, buf).map_err(|_| Error::Io)
    }

    fn write(&mut self, block: u32, offset: u32, data: &[u8]) -> Result<(), Error> {
        let abs_addr = (FS_OFFSET as u32) + (block * (FLASH_SECTOR_SIZE as u32)) + offset;
        self.flash.write(abs_addr, data).map_err(|_| Error::Io)
    }

    fn erase(&mut self, block: u32) -> Result<(), Error> {
        let abs_addr = (FS_OFFSET as u32) + (block * (FLASH_SECTOR_SIZE as u32));
        self.flash
            .erase(abs_addr, abs_addr + (FLASH_SECTOR_SIZE as u32))
            .map_err(|_| Error::Io)
    }

    fn sync(&mut self) -> Result<(), Error> {
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct ReadOnlyFlash;

impl ReadOnlyFlash {
    pub fn new() -> Self {
        Self
    }
}

impl Storage for ReadOnlyFlash {
    fn read(&mut self, block: u32, offset: u32, buf: &mut [u8]) -> Result<(), Error> {
        let abs_addr =
            0x10000000 + (FS_OFFSET as u32) + (block * (FLASH_SECTOR_SIZE as u32)) + offset;
        let slice = unsafe { core::slice::from_raw_parts(abs_addr as *const u8, buf.len()) };
        buf.copy_from_slice(slice);
        Ok(())
    }

    fn write(&mut self, _block: u32, _offset: u32, _data: &[u8]) -> Result<(), Error> {
        Err(Error::Io)
    }

    fn erase(&mut self, _block: u32) -> Result<(), Error> {
        Err(Error::Io)
    }

    fn sync(&mut self) -> Result<(), Error> {
        Ok(())
    }
}
