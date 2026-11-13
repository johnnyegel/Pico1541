use crate::driver::{FileInfo, FileStorageDriver, StorageDriver};
use crate::formats::Error as ManagerError;
use crate::storage::Error as CommonError;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;

use embedded_hal::digital::InputPin;
use fatfs::{FileSystem, FsOptions, Read, Seek, SeekFrom as FatFsSeekFrom};

fn normalize_path(path: &str) -> &str {
    let mut p = path;
    if p.starts_with('/') {
        p = &p[1..];
    }
    if p.ends_with('/') && !p.is_empty() {
        p = &p[..p.len() - 1];
    }
    p
}

pub struct PartitionedBlockDevice<B> {
    inner: B,
    partition_start_bytes: u64,
}

fn format_fat_name(name: &str) -> heapless::String<64> {
    let mut clean_name = heapless::String::<64>::new();
    if let Some((base, ext)) = name.split_once('.') {
        let base_trim = base.trim_end();
        let ext_trim = ext.trim_end();

        for c in base_trim.chars() {
            if clean_name.push(c).is_err() {
                break;
            }
        }

        if !ext_trim.is_empty() && clean_name.push('.').is_ok() {
            for c in ext_trim.chars() {
                if clean_name.push(c).is_err() {
                    break;
                }
            }
        }
    } else {
        for c in name.trim_end().chars() {
            if clean_name.push(c).is_err() {
                break;
            }
        }
    }
    clean_name
}

impl<B> PartitionedBlockDevice<B> {
    pub fn new(inner: B, partition_start_sectors: u64) -> Self {
        Self {
            inner,
            partition_start_bytes: partition_start_sectors * 512,
        }
    }
}

impl<B: fatfs::IoBase> fatfs::IoBase for PartitionedBlockDevice<B> {
    type Error = B::Error;
}

impl<B: fatfs::Read> fatfs::Read for PartitionedBlockDevice<B> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        self.inner.read(buf)
    }
}

impl<B: fatfs::Write> fatfs::Write for PartitionedBlockDevice<B> {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.inner.write(buf)
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.inner.flush()
    }
}

impl<B: fatfs::Seek> fatfs::Seek for PartitionedBlockDevice<B> {
    fn seek(&mut self, pos: FatFsSeekFrom) -> Result<u64, Self::Error> {
        let physical_pos = match pos {
            FatFsSeekFrom::Start(n) => FatFsSeekFrom::Start(n + self.partition_start_bytes),
            FatFsSeekFrom::Current(n) => FatFsSeekFrom::Current(n),
            FatFsSeekFrom::End(n) => FatFsSeekFrom::End(n),
        };
        let res = self.inner.seek(physical_pos)?;
        if res < self.partition_start_bytes {
            return Ok(0);
        }
        Ok(res - self.partition_start_bytes)
    }
}

pub struct FatStorage<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
    pub block_dev: B,
    pub card_init: bool,
    pub fat_fs: Option<FileSystem<PartitionedBlockDevice<B>>>,
    pub det_pin: Det,
    pub volume_label: Option<heapless::String<11>>,
    pub partition_start: u64,
}

pub fn detect_partition_start(sector0: &[u8; 512]) -> Result<u64, ManagerError> {
    // Both MBR and FAT boot sectors must have the boot signature 0x55, 0xAA at 510..511
    if sector0[510] != 0x55 || sector0[511] != 0xAA {
        #[cfg(feature = "defmt")]
        defmt::info!("SD: No 0x55AA signature detected. Defaulting to sector 0.");
        return Ok(0);
    }

    // 1. Check if sector 0 is a direct FAT Volume Boot Record (superfloppy format).
    // A FAT boot sector begins with an x86 jump instruction (0xEB followed by 0x90, or 0xE9)
    // and specifies bytes_per_sector == 512 at offset 11..12.
    let is_jump = sector0[0] == 0xEB || sector0[0] == 0xE9;
    let bytes_per_sec = u16::from_le_bytes([sector0[11], sector0[12]]);
    let sec_per_clus = sector0[13];
    let is_fat_vbr = is_jump
        && bytes_per_sec == 512
        && (sec_per_clus == 1
            || sec_per_clus == 2
            || sec_per_clus == 4
            || sec_per_clus == 8
            || sec_per_clus == 16
            || sec_per_clus == 32
            || sec_per_clus == 64
            || sec_per_clus == 128);

    if is_fat_vbr {
        #[cfg(feature = "defmt")]
        defmt::info!("SD: Sector 0 is a FAT VBR (superfloppy). Using sector 0.");
        return Ok(0);
    }

    // 2. Scan all 4 partition table entries in MBR
    // Partitions start at offset 446 (0x1BE), 16 bytes each.
    let mut gpt_protective = false;
    let mut candidate_lba = None;

    for i in 0..4 {
        let entry_offset = 446 + i * 16;
        let part_type = sector0[entry_offset + 4];
        let lba = u32::from_le_bytes([
            sector0[entry_offset + 8],
            sector0[entry_offset + 9],
            sector0[entry_offset + 10],
            sector0[entry_offset + 11],
        ]);
        let sectors_count = u32::from_le_bytes([
            sector0[entry_offset + 12],
            sector0[entry_offset + 13],
            sector0[entry_offset + 14],
            sector0[entry_offset + 15],
        ]);

        if part_type == 0xEE {
            gpt_protective = true;
        }

        // Standard FAT partition types:
        // 0x01: FAT12
        // 0x04: FAT16 <32MB
        // 0x06: FAT16B >=32MB
        // 0x0B: FAT32 CHS
        // 0x0C: FAT32 LBA
        // 0x0E: FAT16X LBA
        let is_fat_type = matches!(part_type, 0x01 | 0x04 | 0x06 | 0x0B | 0x0C | 0x0E);

        if is_fat_type && lba > 0 && sectors_count > 0 {
            #[cfg(feature = "defmt")]
            defmt::info!(
                "SD: Partition {} detected (type 0x{:02x}) at LBA {}",
                i + 1,
                part_type,
                lba
            );
            return Ok(lba as u64);
        }

        if candidate_lba.is_none()
            && part_type != 0x00
            && part_type != 0xEE
            && part_type != 0x05
            && part_type != 0x0F
            && lba > 0
            && sectors_count > 0
        {
            candidate_lba = Some((i + 1, part_type, lba));
        }
    }

    if gpt_protective {
        #[cfg(feature = "defmt")]
        defmt::warn!("SD: GPT protective MBR detected. Pico1541 requires MBR partitioning (e.g. MS-DOS FAT with MBR scheme).");
        return Err(ManagerError::Io);
    }

    if let Some((_part_num, _part_type, lba)) = candidate_lba {
        #[cfg(feature = "defmt")]
        defmt::info!(
            "SD: Partition {} candidate (type 0x{:02x}) at LBA {}",
            _part_num,
            _part_type,
            lba
        );
        return Ok(lba as u64);
    }

    #[cfg(feature = "defmt")]
    defmt::info!("SD: No valid partition entries found. Defaulting to sector 0.");
    Ok(0)
}

impl<B, Det> FatStorage<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
    pub fn new(block_dev: B, det_pin: Det) -> Self {
        Self {
            block_dev,
            card_init: false,
            fat_fs: None,
            det_pin,
            volume_label: None,
            partition_start: 0,
        }
    }

    pub async fn ensure_mounted(
        &mut self,
    ) -> Result<&FileSystem<PartitionedBlockDevice<B>>, ManagerError> {
        if self.det_pin.is_high().map_err(|_| ManagerError::Io)? {
            self.fat_fs = None;
            self.card_init = false;
            return Err(ManagerError::Io);
        }

        if self.fat_fs.is_none() || !self.card_init {
            self.fat_fs = None;
            self.card_init = false;

            #[cfg(feature = "defmt")]
            defmt::info!("SD: checking partition table...");

            let mut raw_dev = self.block_dev.clone();
            raw_dev
                .seek(FatFsSeekFrom::Start(0))
                .map_err(|_| ManagerError::Io)?;

            let mut sector0 = [0u8; 512];
            raw_dev.read(&mut sector0).map_err(|_| {
                #[cfg(feature = "defmt")]
                defmt::error!("SD: Failed to read sector 0");
                ManagerError::Io
            })?;

            let partition_start = detect_partition_start(&sector0)?;
            self.partition_start = partition_start;

            let mut partitioned_dev =
                PartitionedBlockDevice::new(self.block_dev.clone(), partition_start);
            partitioned_dev
                .seek(FatFsSeekFrom::Start(0))
                .map_err(|_| ManagerError::Io)?;

            #[cfg(feature = "defmt")]
            defmt::info!("SD: opening FatFs...");

            let fs = match FileSystem::new(partitioned_dev, FsOptions::new()) {
                Ok(f) => f,
                Err(_e) => {
                    #[cfg(feature = "defmt")]
                    defmt::error!("SD: FileSystem::new failed");
                    self.card_init = false;
                    return Err(ManagerError::Io);
                }
            };
            self.card_init = true;
            self.fat_fs = Some(fs);

            #[cfg(feature = "defmt")]
            defmt::info!("SD: mounted successfully!");
        }

        Ok(self.fat_fs.as_ref().unwrap())
    }
}

pub struct StorageWrapper<B, Det>(pub &'static Mutex<CriticalSectionRawMutex, FatStorage<B, Det>>)
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static;

impl<B, Det> Clone for StorageWrapper<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
    fn clone(&self) -> Self {
        *self
    }
}

impl<B, Det> Copy for StorageWrapper<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
}

pub struct FatFsFileWrapper<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
    storage: StorageWrapper<B, Det>,
    path: heapless::String<128>,
    owned_file: Option<OwnedFatFile<B>>,
}

#[ouroboros::self_referencing]
pub struct OwnedFatFile<B>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
{
    fs: fatfs::FileSystem<PartitionedBlockDevice<B>>,
    #[borrows(fs)]
    #[covariant]
    file: fatfs::File<
        'this,
        PartitionedBlockDevice<B>,
        fatfs::DefaultTimeProvider,
        fatfs::LossyOemCpConverter,
    >,
}

impl<B, Det> embedded_io_async::ErrorType for FatFsFileWrapper<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
    type Error = CommonError;
}

impl<B, Det> FatFsFileWrapper<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
    async fn ensure_open(&mut self) -> Result<(), CommonError> {
        if self.owned_file.is_none() {
            let mut storage = self.storage.0.lock().await;
            if storage.fat_fs.is_none() {
                let _ = storage
                    .ensure_mounted()
                    .await
                    .map_err(|_| CommonError::Io)?;
            }

            // Create a completely new FileSystem instance for our private use
            let mut block_dev =
                PartitionedBlockDevice::new(storage.block_dev.clone(), storage.partition_start);
            let _ = block_dev
                .seek(FatFsSeekFrom::Start(0))
                .map_err(|_| CommonError::Io)?;
            let fs = fatfs::FileSystem::new(block_dev, fatfs::FsOptions::new())
                .map_err(|_| CommonError::Io)?;

            let path_str = self.path.clone();

            let owned = OwnedFatFileTryBuilder {
                fs,
                file_builder: |fs_ref| {
                    let path = normalize_path(path_str.as_str());
                    let mut current_dir = fs_ref.root_dir();

                    let mut parts = path.split('/');
                    let mut last_part = parts.next().unwrap_or("");

                    for part in parts {
                        current_dir = current_dir
                            .open_dir(last_part)
                            .map_err(|_| CommonError::Io)?;
                        last_part = part;
                    }

                    current_dir
                        .open_file(last_part)
                        .map_err(|_| CommonError::Io)
                },
            }
            .try_build()?;

            self.owned_file = Some(owned);
        }
        Ok(())
    }
}

impl<B, Det> embedded_io_async::Read for FatFsFileWrapper<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        self.ensure_open().await?;

        let chunk_size = buf.len().min(512);
        let owned = self.owned_file.as_mut().unwrap();
        let read_len = owned
            .with_file_mut(|f| f.read(&mut buf[..chunk_size]))
            .map_err(|_| CommonError::Io)?;

        // Yield to the executor so other tasks (like DriveActivityTask)
        // can process events and we can cancel the read if the head steps.
        embassy_futures::yield_now().await;

        Ok(read_len)
    }
}

impl<B, Det> embedded_io_async::Seek for FatFsFileWrapper<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
    async fn seek(&mut self, pos: embedded_io_async::SeekFrom) -> Result<u64, Self::Error> {
        self.ensure_open().await?;

        let fat_pos = match pos {
            embedded_io_async::SeekFrom::Start(n) => FatFsSeekFrom::Start(n),
            embedded_io_async::SeekFrom::Current(n) => FatFsSeekFrom::Current(n),
            embedded_io_async::SeekFrom::End(n) => FatFsSeekFrom::End(n),
        };

        let owned = self.owned_file.as_mut().unwrap();
        let new_pos = owned
            .with_file_mut(|f| f.seek(fat_pos))
            .map_err(|_| CommonError::Io)?;

        embassy_futures::yield_now().await;
        Ok(new_pos)
    }
}

impl<B, Det> FileStorageDriver for StorageWrapper<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
    type File = FatFsFileWrapper<B, Det>;

    async fn is_available(&self) -> bool {
        if let Ok(storage) = self.0.try_lock() {
            storage.fat_fs.is_some()
        } else {
            false
        }
    }

    async fn list_dir(
        &mut self,
        path: &str,
        mut callback: impl FnMut(FileInfo),
    ) -> Result<(), ManagerError> {
        let mut storage = self.0.lock().await;

        if path == "/" {
            storage.volume_label = None;
        }

        let mut temp_volume_label = None;
        {
            let fs = storage.ensure_mounted().await?;
            #[cfg(feature = "defmt")]
            defmt::info!("SD: list_dir path: '{}'", path);

            let normalized = normalize_path(path);
            let dir = if normalized.is_empty() {
                fs.root_dir()
            } else {
                match fs.root_dir().open_dir(normalized) {
                    Ok(d) => d,
                    Err(_e) => {
                        #[cfg(feature = "defmt")]
                        defmt::error!("SD: list_dir open_dir_path('{}') failed", normalized);
                        return Err(ManagerError::Io);
                    }
                }
            };
            let iter = dir.iter();

            for entry_res in iter {
                let file_entry = match entry_res {
                    Ok(e) => e,
                    Err(_e) => {
                        #[cfg(feature = "defmt")]
                        defmt::error!("SD: list_dir next_entry failed");
                        return Err(ManagerError::Io);
                    }
                };

                if file_entry
                    .attributes()
                    .contains(fatfs::FileAttributes::VOLUME_ID)
                {
                    let name = file_entry.file_name();
                    let mut label = heapless::String::new();
                    let _ = label.push_str(name.trim());
                    temp_volume_label = Some(label);
                    continue;
                }

                let name = file_entry.file_name();
                if name.starts_with('.') {
                    continue;
                }

                let mut info = FileInfo {
                    name: [0; 64],
                    size: file_entry.len() as u32,
                    is_dir: file_entry.is_dir(),
                };
                let clean_name = format_fat_name(&name);
                let mut writer = WrapperWriter::new(&mut info.name);
                let _ = core::fmt::write(&mut writer, format_args!("{}", clean_name.as_str()));
                callback(info);
            }
        }

        if temp_volume_label.is_some() {
            storage.volume_label = temp_volume_label;
        }

        Ok(())
    }

    async fn list_dir_range(
        &mut self,
        path: &str,
        start_index: usize,
        count: usize,
        mut callback: impl FnMut(FileInfo),
    ) -> Result<(), ManagerError> {
        let mut storage = self.0.lock().await;

        if path == "/" {
            storage.volume_label = None;
        }

        let mut current_idx = 0;
        let mut temp_volume_label = None;
        {
            let fs = storage.ensure_mounted().await?;
            #[cfg(feature = "defmt")]
            defmt::debug!("SD: list_dir_range path: '{}'", path);

            let normalized = normalize_path(path);
            let dir = if normalized.is_empty() {
                fs.root_dir()
            } else {
                match fs.root_dir().open_dir(normalized) {
                    Ok(d) => d,
                    Err(_e) => {
                        #[cfg(feature = "defmt")]
                        defmt::error!("SD: list_dir_range open_dir_path('{}') failed", normalized);
                        return Err(ManagerError::Io);
                    }
                }
            };
            let iter = dir.iter();

            for entry_res in iter {
                if current_idx >= start_index + count {
                    break;
                }

                let file_entry = match entry_res {
                    Ok(e) => e,
                    Err(_e) => {
                        #[cfg(feature = "defmt")]
                        defmt::error!("SD: list_dir_range next_entry failed");
                        return Err(ManagerError::Io);
                    }
                };

                if file_entry
                    .attributes()
                    .contains(fatfs::FileAttributes::VOLUME_ID)
                {
                    let name = file_entry.file_name();
                    let mut label = heapless::String::new();
                    let _ = label.push_str(name.trim());
                    temp_volume_label = Some(label);
                    continue;
                }

                let name = file_entry.file_name();
                if name.starts_with('.') {
                    continue;
                }

                if current_idx >= start_index {
                    let mut info = FileInfo {
                        name: [0; 64],
                        size: file_entry.len() as u32,
                        is_dir: file_entry.is_dir(),
                    };
                    let clean_name = format_fat_name(&name);
                    let mut writer = WrapperWriter::new(&mut info.name);
                    let _ = core::fmt::write(&mut writer, format_args!("{}", clean_name.as_str()));
                    callback(info);
                }

                current_idx += 1;
            }
        }

        if temp_volume_label.is_some() {
            storage.volume_label = temp_volume_label;
        }

        Ok(())
    }

    async fn open_file(&mut self, _path: &str) -> Result<(), ManagerError> {
        Ok(())
    }

    fn open_file_handle(&self, path: &str) -> Self::File {
        use core::str::FromStr;
        FatFsFileWrapper {
            storage: *self,
            path: heapless::String::from_str(path).unwrap_or_default(),
            owned_file: None,
        }
    }

    fn volume_label(&self) -> Option<heapless::String<11>> {
        if let Ok(storage) = self.0.try_lock() {
            storage.volume_label.clone()
        } else {
            None
        }
    }
}

struct WrapperWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> WrapperWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }
}

impl<'a> core::fmt::Write for WrapperWriter<'a> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let rem = self.buf.len().saturating_sub(self.pos);
        let len = bytes.len().min(rem);
        self.buf[self.pos..self.pos + len].copy_from_slice(&bytes[..len]);
        self.pos += len;
        Ok(())
    }
}

impl<B, Det> StorageDriver for FatStorage<B, Det>
where
    B: fatfs::Read + fatfs::Write + fatfs::Seek + Send + Sync + Clone + 'static,
    Det: InputPin + 'static,
{
    async fn read_block(
        &mut self,
        _track: u8,
        _sector: u8,
        _buf: &mut [u8],
    ) -> Result<(), ManagerError> {
        Ok(())
    }
    async fn write_block(
        &mut self,
        _track: u8,
        _sector: u8,
        _buf: &[u8],
    ) -> Result<(), ManagerError> {
        Ok(())
    }
}
