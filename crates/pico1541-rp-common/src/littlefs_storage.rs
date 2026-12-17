use crate::flash_storage::{
    littlefs_config, ReadOnlyFlash, FLASH_SECTOR_SIZE, FS_BLOCK_COUNT,
};
use defmt::error;
use embedded_io_async::{ErrorType, Read, Seek, SeekFrom};
use heapless::String;
use littlefs_rust::{FileType, Filesystem, OpenFlags, SeekFrom as LfsSeekFrom};
use pico1541_manager::driver::{FileInfo, FileStorageDriver};
use pico1541_manager::formats::Error;
use pico1541_manager::storage::Error as CommonError;

#[derive(Clone, Copy)]
pub struct LittleFsStorage;

impl FileStorageDriver for LittleFsStorage {
    type File = LittleFsFileHandle;

    async fn is_available(&self) -> bool {
        true
    }

    async fn list_dir(
        &mut self,
        path: &str,
        mut callback: impl FnMut(FileInfo),
    ) -> Result<(), Error> {
        let flash = ReadOnlyFlash::new();
        match Filesystem::mount(flash, littlefs_config()) {
            Ok(fs) => {
                if let Ok(dir) = fs.read_dir(path) {
                    for entry in dir {
                        if let Ok(entry) = entry {
                            let name_str = entry.name.as_str();
                            if name_str.starts_with('.') {
                                continue;
                            }
                            let mut info = FileInfo {
                                name: [0; 64],
                                size: entry.size,
                                is_dir: entry.file_type == FileType::Dir,
                            };
                            let bytes = name_str.as_bytes();
                            let len = bytes.len().min(63);
                            info.name[..len].copy_from_slice(&bytes[..len]);
                            callback(info);
                        }
                    }
                }
                fs.unmount().unwrap();
            }
            Err(_) => {
                error!("LittleFsStorage: failed to mount LittleFS in list_dir({})", path);
            }
        }
        Ok(())
    }

    async fn open_file(&mut self, _path: &str) -> Result<(), Error> {
        Ok(())
    }

    fn open_file_handle(&self, path: &str) -> Self::File {
        LittleFsFileHandle {
            path: core::str::FromStr::from_str(path).unwrap(),
            pos: 0,
        }
    }

    async fn free_space(&self) -> Option<u32> {
        let flash = ReadOnlyFlash::new();
        match Filesystem::mount(flash, littlefs_config()) {
            Ok(fs) => {
                let allocated = fs.fs_size().unwrap_or(FS_BLOCK_COUNT);
                fs.unmount().unwrap();
                let free = FS_BLOCK_COUNT.saturating_sub(allocated);
                Some(free * (FLASH_SECTOR_SIZE as u32))
            }
            Err(_) => {
                error!("LittleFsStorage: failed to mount LittleFS in free_space");
                None
            }
        }
    }
}

pub struct LittleFsFileHandle {
    path: String<128>,
    pos: u32,
}

impl ErrorType for LittleFsFileHandle {
    type Error = CommonError;
}

impl Read for LittleFsFileHandle {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        let flash = ReadOnlyFlash::new();
        match Filesystem::mount(flash, littlefs_config()) {
            Ok(fs) => {
                if let Ok(file) = fs.open(self.path.as_str(), OpenFlags::READ) {
                    if file.seek(LfsSeekFrom::Start(self.pos)).is_ok() {
                        if let Ok(n) = file.read(buf) {
                            self.pos += n;
                            return Ok(n as usize);
                        }
                    }
                }
                fs.unmount().unwrap();
            }
            Err(_) => {
                error!("LittleFsFileHandle: failed to mount LittleFS in read({})", self.path.as_str());
            }
        }
        Err(CommonError::Io)
    }
}

impl Seek for LittleFsFileHandle {
    async fn seek(&mut self, pos: SeekFrom) -> Result<u64, Self::Error> {
        // Just calculate new pos based on SeekFrom
        let new_pos = match pos {
            SeekFrom::Start(p) => p as u32,
            SeekFrom::Current(p) => (self.pos as i64 + p) as u32,
            SeekFrom::End(p) => {
                // To seek from end, we must read the size first
                let flash = ReadOnlyFlash::new();
                let mut size = 0;
                match Filesystem::mount(flash, littlefs_config()) {
                    Ok(fs) => {
                        if let Ok(file) = fs.open(self.path.as_str(), OpenFlags::READ) {
                            size = file.size();
                        }
                    }
                    Err(_) => {
                        error!("LittleFsFileHandle: failed to mount LittleFS in seek({})", self.path.as_str());
                    }
                }
                (size as i64 + p) as u32
            }
        };
        self.pos = new_pos;
        Ok(self.pos as u64)
    }
}
