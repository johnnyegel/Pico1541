use core::cell::RefCell;
use core::future::pending;
use core::str::FromStr;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read as _, Seek as _, SeekFrom as StdSeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::string::String as StdString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::vec::Vec as StdVec;

use embassy_futures::block_on;
use embassy_futures::join::join5;
use embassy_futures::select::{select, Either};
use embassy_futures::yield_now;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::mutex::Mutex;
use embedded_hal::digital::InputPin;
use fatfs::{FileSystem, FsOptions, SeekFrom as FatSeekFrom, Write as _};
use heapless::String as HString;
use pico1541_common::interface::TrackHandoff;
use pico1541_common::snooper::SnooperConfig;
use pico1541_common::sound::SoundSettings;
use pico1541_common::track_buffer::DualCoreTrackBuffer;
use pico1541_common::DriveLocation;
use pico1541_manager::driver::file_storage::{FatStorage, StorageWrapper};
use pico1541_manager::driver::{
    DisplayDriver, FileInfo, FileStorageDriver, IndicatorDriver, RgbLedDriver, SettingsDriver,
    StatusLedMode,
};
use pico1541_manager::formats::Error as FormatError;
use pico1541_manager::storage::{DirectoryEntry, MemoryStorage, RuntimeStorage};
use pico1541_manager::tasks::mount_manager::{
    clear_active_children, FileOpener, MountControllerTask, TrackCacheTask,
};
use pico1541_manager::tasks::settings_save::SettingsSaveTask;
use pico1541_manager::tasks::ui::{MainMenuTask, UiContext};
use pico1541_manager::{
    InternalCommand, SettingsCommand, UiAction, LOCATION_CHANGED,
};

static TIME_NOW: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[no_mangle]
fn _embassy_time_now() -> u64 {
    TIME_NOW.load(Ordering::Acquire)
}

#[no_mangle]
fn _embassy_time_schedule_wake(at: u64, waker: &core::task::Waker) {
    let step = embassy_time::Duration::from_millis(10).as_ticks();
    let now = TIME_NOW.fetch_add(step, Ordering::AcqRel) + step;
    if now >= at {
        waker.wake_by_ref();
    } else {
        waker.wake_by_ref();
    }
}

#[derive(Clone)]
struct HostBlockDev {
    file: Arc<StdMutex<File>>,
}

impl HostBlockDev {
    fn open(path: &Path) -> Result<Self, StdString> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("open {}: {}", path.display(), e))?;
        Ok(Self {
            file: Arc::new(StdMutex::new(file)),
        })
    }
}

impl fatfs::IoBase for HostBlockDev {
    type Error = fatfs::Error<()>;
}

impl fatfs::Read for HostBlockDev {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        let mut f = self.file.lock().unwrap();
        f.read(buf).map_err(|_| fatfs::Error::Io(()))
    }
}

impl fatfs::Write for HostBlockDev {
    fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        let mut f = self.file.lock().unwrap();
        f.write(buf).map_err(|_| fatfs::Error::Io(()))
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        let mut f = self.file.lock().unwrap();
        f.flush().map_err(|_| fatfs::Error::Io(()))
    }
}

impl fatfs::Seek for HostBlockDev {
    fn seek(&mut self, pos: FatSeekFrom) -> Result<u64, Self::Error> {
        let mut f = self.file.lock().unwrap();
        let pos = match pos {
            FatSeekFrom::Start(n) => StdSeekFrom::Start(n),
            FatSeekFrom::End(n) => StdSeekFrom::End(n),
            FatSeekFrom::Current(n) => StdSeekFrom::Current(n),
        };
        f.seek(pos).map_err(|_| fatfs::Error::Io(()))
    }
}

#[derive(Clone)]
struct HostDetPin {
    present: Arc<AtomicBool>,
}

impl HostDetPin {
    fn new(present: bool) -> Self {
        Self {
            present: Arc::new(AtomicBool::new(present)),
        }
    }

    fn set_present(&self, present: bool) {
        self.present.store(present, Ordering::SeqCst);
    }
}

impl embedded_hal::digital::ErrorType for HostDetPin {
    type Error = core::convert::Infallible;
}

impl InputPin for HostDetPin {
    fn is_high(&mut self) -> Result<bool, Self::Error> {
        Ok(!self.present.load(Ordering::SeqCst))
    }

    fn is_low(&mut self) -> Result<bool, Self::Error> {
        Ok(self.present.load(Ordering::SeqCst))
    }
}

type HostFatStorage = FatStorage<HostBlockDev, HostDetPin>;
type HostStorage = StorageWrapper<HostBlockDev, HostDetPin>;
type HostFatFile = <HostStorage as FileStorageDriver>::File;
type HostFile = RuntimeStorage<'static, HostFatFile>;

#[derive(Clone, Default)]
struct SharedLog {
    counts: Arc<StdMutex<HashMap<StdString, usize>>>,
    names: Arc<StdMutex<HashMap<StdString, StdVec<StdString>>>>,
    opened_paths: Arc<StdMutex<StdVec<StdString>>>,
}

impl SharedLog {
    fn record_count(&self, path: &str) {
        *self
            .counts
            .lock()
            .unwrap()
            .entry(StdString::from(path))
            .or_insert(0) += 1;
    }

    fn record_name(&self, path: &str, name: &str) {
        self.names
            .lock()
            .unwrap()
            .entry(StdString::from(path))
            .or_default()
            .push(StdString::from(name));
    }

    fn record_open(&self, path: &str) {
        self.opened_paths
            .lock()
            .unwrap()
            .push(StdString::from(path));
    }

    fn calls_for(&self, path: &str) -> usize {
        self.counts
            .lock()
            .unwrap()
            .get(path)
            .copied()
            .unwrap_or(0)
    }

    fn opened_paths(&self) -> StdVec<StdString> {
        self.opened_paths.lock().unwrap().clone()
    }
}

#[derive(Clone)]
struct CountingStorage {
    inner: HostStorage,
    log: SharedLog,
}

impl FileStorageDriver for CountingStorage {
    type File = HostFatFile;

    async fn is_available(&self) -> bool {
        self.inner.is_available().await
    }

    async fn list_dir(
        &mut self,
        path: &str,
        mut callback: impl FnMut(FileInfo),
    ) -> Result<(), FormatError> {
        self.log.record_count(path);
        let log = self.log.clone();
        let path_owned = StdString::from(path);
        self.inner
            .list_dir(path, |info| {
                let name_len = info.name.iter().position(|&c| c == 0).unwrap_or(64);
                if let Ok(name) = core::str::from_utf8(&info.name[..name_len]) {
                    log.record_name(&path_owned, name);
                }
                callback(info);
            })
            .await
    }

    async fn open_file(&mut self, path: &str) -> Result<(), FormatError> {
        self.inner.open_file(path).await
    }

    fn open_file_handle(&self, path: &str) -> Self::File {
        self.inner.open_file_handle(path)
    }

    fn volume_label(&self) -> Option<HString<11>> {
        self.inner.volume_label()
    }

    async fn free_space(&self) -> Option<u32> {
        self.inner.free_space().await
    }

    async fn list_dir_range(
        &mut self,
        path: &str,
        start_index: usize,
        count: usize,
        mut callback: impl FnMut(FileInfo),
    ) -> Result<(), FormatError> {
        self.log.record_count(path);
        let log = self.log.clone();
        let path_owned = StdString::from(path);
        self.inner
            .list_dir_range(path, start_index, count, |info| {
                let name_len = info.name.iter().position(|&c| c == 0).unwrap_or(64);
                if let Ok(name) = core::str::from_utf8(&info.name[..name_len]) {
                    log.record_name(&path_owned, name);
                }
                callback(info);
            })
            .await
    }
}

#[derive(Clone)]
struct HostOpener {
    storage: HostStorage,
    log: SharedLog,
}

impl FileOpener for HostOpener {
    type FileStorage = HostFile;

    async fn open_file(&self, _requested_petscii: &[u8]) -> Result<Self::FileStorage, FormatError> {
        Err(FormatError::FileNotFound)
    }

    fn open_sd_file(&self, path: &str) -> Self::FileStorage {
        self.log.record_open(path);
        RuntimeStorage::File(self.storage.open_file_handle(path))
    }

    fn open_internal_file(&self, _path: &str) -> Self::FileStorage {
        RuntimeStorage::Memory(MemoryStorage::new(&[]))
    }

    async fn list_dir_range(
        &self,
        path: &str,
        use_internal: bool,
        start_index: usize,
        count: usize,
        mut callback: impl FnMut(DirectoryEntry, &str),
    ) -> Result<(), FormatError> {
        if use_internal {
            return Ok(());
        }
        let mut storage = self.storage;
        let log = self.log.clone();
        let path_owned = StdString::from(path);
        storage
            .list_dir_range(path, start_index, count, |info| {
                let name_len = info.name.iter().position(|&c| c == 0).unwrap_or(64);
                let name_str = core::str::from_utf8(&info.name[..name_len]).unwrap_or("");
                log.record_name(&path_owned, name_str);
                let entry = DirectoryEntry::from_file_info(&info.name[..name_len], info.is_dir, info.size);
                callback(entry, name_str);
            })
            .await
    }
}

struct HostHandoff;

impl TrackHandoff for HostHandoff {
    fn notify_track_change(&mut self, _half_track: u8) {}
    fn current_track(&self) -> u8 {
        34
    }
    async fn wait_for_change(&mut self) -> u8 {
        pending::<u8>().await
    }
}

#[derive(Clone)]
struct MockLeds;

impl RgbLedDriver for MockLeds {
    fn set_color(&mut self, _r: bool, _g: bool, _b: bool) {}
    fn set_status(&mut self, _mode: StatusLedMode) {}
}

#[derive(Clone)]
struct MockIndicator;

impl IndicatorDriver for MockIndicator {
    fn beep(&mut self) {}
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScreenSnapshot {
    lines: [StdString; 6],
    selected_line: u8,
    redraws: usize,
}

struct ScreenState {
    current_lines: [StdString; 6],
    current_selected_line: u8,
    last_redraw: ScreenSnapshot,
}

#[derive(Clone)]
struct RecordingDisplay {
    state: Rc<RefCell<ScreenState>>,
}

impl RecordingDisplay {
    fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(ScreenState {
                current_lines: core::array::from_fn(|_| StdString::new()),
                current_selected_line: 0,
                last_redraw: ScreenSnapshot {
                    lines: core::array::from_fn(|_| StdString::new()),
                    selected_line: 0,
                    redraws: 0,
                },
            })),
        }
    }

    fn snapshot(&self) -> ScreenSnapshot {
        self.state.borrow().last_redraw.clone()
    }

    fn redraw_count(&self) -> usize {
        self.state.borrow().last_redraw.redraws
    }

    fn rows_joined(&self) -> StdString {
        let snap = self.snapshot();
        let mut out = StdString::new();
        for line in &snap.lines[1..] {
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}

impl DisplayDriver for RecordingDisplay {
    async fn clear(&mut self) {
        let mut state = self.state.borrow_mut();
        for line in state.current_lines.iter_mut() {
            line.clear();
        }
    }

    async fn print(&mut self, line: u8, text: &str) {
        let mut state = self.state.borrow_mut();
        let idx = line as usize;
        if idx < state.current_lines.len() {
            state.current_lines[idx] = StdString::from(text);
        }
    }

    async fn print_large(&mut self, line: u8, text: &str) {
        self.print(line, text).await;
    }

    async fn update(&mut self) {}

    async fn redraw(&mut self) {
        self.request_redraw();
    }

    fn request_redraw(&mut self) {
        let mut state = self.state.borrow_mut();
        let redraws = state.last_redraw.redraws + 1;
        let lines = state.current_lines.clone();
        let selected_line = state.current_selected_line;
        state.last_redraw = ScreenSnapshot {
            lines,
            selected_line,
            redraws,
        };
    }

    fn is_dirty(&self) -> bool {
        false
    }

    fn set_selected_line(&mut self, line: u8) {
        self.state.borrow_mut().current_selected_line = line;
    }
}

type ActionChannel = Channel<CriticalSectionRawMutex, UiAction, 16>;
type CommandChannel = Channel<CriticalSectionRawMutex, InternalCommand, 32>;
type SettingsChannel = Channel<CriticalSectionRawMutex, SettingsCommand, 8>;

struct HostSettingsDriver {
    path: PathBuf,
}

impl SettingsDriver for HostSettingsDriver {
    async fn save_drive_id(&mut self, _: u8) {}
    async fn save_boot_rom(&mut self, _: &str) {}
    async fn delete_rom(&mut self, _: &str) {}
    async fn install_rom_start(&mut self, _: &str, _: u32, _: u32) {}
    async fn install_rom_chunk(&mut self, _: &[u8]) {}
    async fn install_rom_finish(&mut self) {}
    async fn load_rom_to_memory(&mut self, _: &str) {}
    async fn save_sound_settings(&mut self, _: &SoundSettings) {}
    async fn save_last_location(&mut self, location: &DriveLocation) {
        let _ = std::fs::write(&self.path, location.to_bytes());
    }
}

#[derive(Clone)]
struct SessionHandles {
    screen: RecordingDisplay,
    action_channel: &'static ActionChannel,
    log: SharedLog,
    settings_path: PathBuf,
    pin: HostDetPin,
}

#[allow(clippy::too_many_arguments)]
async fn run_session<F, Fut>(
    image_path: PathBuf,
    settings_path: PathBuf,
    present: bool,
    initial_location: Option<DriveLocation>,
    driver: F,
) where
    F: FnOnce(SessionHandles) -> Fut,
    Fut: core::future::Future<Output = ()>,
{
    let screen = RecordingDisplay::new();
    let screen_handle = screen.clone();
    let action_channel: &'static ActionChannel = Box::leak(Box::new(ActionChannel::new()));
    let command_channel: &'static CommandChannel =
        Box::leak(Box::new(CommandChannel::new()));
    let settings_channel: &'static SettingsChannel =
        Box::leak(Box::new(SettingsChannel::new()));
    let log = SharedLog::default();
    let pin = HostDetPin::new(present);

    let storage_cell: &'static Mutex<CriticalSectionRawMutex, HostFatStorage> = Box::leak(
        Box::new(Mutex::new(FatStorage::new(
            HostBlockDev::open(&image_path).expect("open host FAT image"),
            pin.clone(),
        ))),
    );
    if present {
        let _ = storage_cell.lock().await.ensure_mounted().await;
    }
    let raw_storage = StorageWrapper(storage_cell);
    let storage = CountingStorage {
        inner: raw_storage,
        log: log.clone(),
    };
    let opener = HostOpener {
        storage: raw_storage,
        log: log.clone(),
    };

    let location: &'static Mutex<CriticalSectionRawMutex, DriveLocation> = Box::leak(
        Box::new(Mutex::new(DriveLocation::Root)),
    );
    let motor: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    let config: &'static SnooperConfig = Box::leak(Box::new(SnooperConfig::new(8)));

    let mut controller = MountControllerTask::new(location, motor, command_channel.receiver())
        .with_settings_tx(settings_channel.sender());
    let track_buffer: &'static DualCoreTrackBuffer = Box::leak(Box::new(
        DualCoreTrackBuffer::new(Box::into_raw(Box::new([[0u8; 8192]; 2]))),
    ));
    let mut track = TrackCacheTask::new(
        track_buffer.split().0,
        opener,
        HostHandoff,
        location,
        motor,
        MockLeds,
    );
    let mut settings_task = SettingsSaveTask::new(
        HostSettingsDriver {
            path: settings_path.clone(),
        },
        settings_channel.receiver(),
    );
    let context = UiContext {
        action_rx: action_channel.receiver(),
        cmd_tx: command_channel.sender(),
        settings_tx: settings_channel.sender(),
    };
    let rom_name = HString::<32>::from_str("-- Not available --").unwrap();
    let mut menu = MainMenuTask::new(
        screen,
        MockLeds,
        MockIndicator,
        storage.clone(),
        storage,
        location,
        config,
        rom_name,
        250_000_000,
        context,
        SoundSettings::default(),
    );
    if let Some(loc) = initial_location {
        menu = menu.with_initial_location(loc);
    }

    let handles = SessionHandles {
        screen: screen_handle,
        action_channel,
        log,
        settings_path,
        pin,
    };

    let background = async {
        let _ = join5(
            async {
                let _ = controller.run().await;
            },
            async {
                let _ = track.run().await;
            },
            async {
                let _ = settings_task.run().await;
            },
            async {
                let _ = menu.run().await;
            },
            pending::<()>(),
        )
        .await;
    };
    let driver_fut = driver(handles);
    match select(background, driver_fut).await {
        Either::Second(()) => {}
        Either::First(()) => panic!("Background tasks exited unexpectedly"),
    }
    clear_active_children().await;
    LOCATION_CHANGED.reset();
}

async fn wait_for_screen<F>(display: &RecordingDisplay, desc: &str, cond: F)
where
    F: Fn(&ScreenSnapshot) -> bool,
{
    for _ in 0..200_000 {
        if cond(&display.snapshot()) {
            return;
        }
        yield_now().await;
    }
    panic!(
        "Timed out waiting for {}; last screen: {:?}",
        desc,
        display.snapshot()
    );
}

async fn wait_for_redraw(display: &RecordingDisplay, previous: usize) {
    for _ in 0..200_000 {
        if display.redraw_count() > previous {
            return;
        }
        yield_now().await;
    }
    panic!(
        "Timed out waiting for redraw after {}; screen: {:?}",
        previous,
        display.snapshot()
    );
}

async fn wait_for_screen_change(
    display: &RecordingDisplay,
    before: &ScreenSnapshot,
    desc: &str,
) -> ScreenSnapshot {
    for _ in 0..200_000 {
        let snap = display.snapshot();
        if snap.lines != before.lines || snap.selected_line != before.selected_line {
            return snap;
        }
        yield_now().await;
    }
    panic!(
        "Timed out waiting for screen change after {}; last screen: {:?}",
        desc,
        display.snapshot()
    );
}

fn send_action(channel: &'static ActionChannel, action: UiAction) {
    channel.sender().try_send(action).unwrap();
}

async fn send_action_and_wait_change(
    display: &RecordingDisplay,
    channel: &'static ActionChannel,
    action: UiAction,
    desc: &str,
) -> ScreenSnapshot {
    let before = display.snapshot();
    send_action(channel, action);
    wait_for_screen_change(display, &before, desc).await
}

fn selected_row(snap: &ScreenSnapshot) -> Option<&str> {
    snap.lines[1..]
        .iter()
        .find(|line| line.starts_with('>'))
        .map(|s| s.as_str())
}

async fn scroll_to_selected(
    display: &RecordingDisplay,
    channel: &'static ActionChannel,
    target: &str,
    max_steps: usize,
) {
    for _ in 0..max_steps {
        let snap = display.snapshot();
        if selected_row(&snap).is_some_and(|row| row.contains(target)) {
            return;
        }
        send_action_and_wait_change(display, channel, UiAction::ScrollDown, "scroll down").await;
    }
    panic!(
        "Could not scroll to selected item containing {:?}; screen: {:?}",
        target,
        display.snapshot()
    );
}

async fn wait_for_settings(settings_path: &Path, expected: &DriveLocation) {
    for _ in 0..100_000 {
        if let Ok(bytes) = std::fs::read(settings_path) {
            if let Some(loc) = DriveLocation::from_bytes(&bytes) {
                if &loc == expected {
                    return;
                }
            }
        }
        yield_now().await;
    }
    let got = std::fs::read(settings_path)
        .ok()
        .and_then(|b| DriveLocation::from_bytes(&b));
    panic!(
        "Timed out waiting for settings {:?}; got {:?}",
        expected, got
    );
}

async fn wait_for_opened_path(log: &SharedLog, expected: &str) {
    for _ in 0..100_000 {
        if log.opened_paths().iter().any(|p| p == expected) {
            return;
        }
        yield_now().await;
    }
    panic!(
        "Timed out waiting for open_sd_file({:?}); opened={:?}",
        expected,
        log.opened_paths()
    );
}

fn find_tool(name: &str, fallback: &str) -> StdString {
    if let Ok(output) = Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {} || true", name))
        .output()
    {
        let path = StdString::from_utf8_lossy(&output.stdout).trim().to_string();
        if !path.is_empty() {
            return path;
        }
    }
    if Path::new(fallback).exists() {
        return StdString::from(fallback);
    }
    panic!(
        "Required external tool '{}' not found (install dosfstools or set MKFS_VFAT)",
        name
    );
}

fn make_d64(tag: u8) -> StdVec<u8> {
    let mut data = std::vec![0u8; 174848];
    let mut x: u32 = 0x1234_5678 ^ (tag as u32);
    for b in data.iter_mut() {
        x = x.wrapping_mul(1103515245).wrapping_add(12345);
        *b = (x >> 16) as u8;
    }
    // Track 18 sector 0 starts at 0x16500; disk ID lives at +162/+163.
    data[0x16500 + 162] = b'A' + (tag % 26);
    data[0x16500 + 163] = b'A' + (tag % 26);
    data
}

fn make_g64() -> StdVec<u8> {
    let mut data = std::vec![0u8; 12 + 84 * 4 + 84 * 4];
    data[..8].copy_from_slice(b"GCR-1541");
    data
}

fn write_fat_file(
    dir: &fatfs::Dir<HostBlockDev, fatfs::DefaultTimeProvider, fatfs::LossyOemCpConverter>,
    name: &str,
    data: &[u8],
) -> Result<(), StdString> {
    let mut file = dir
        .create_file(name)
        .map_err(|e| format!("create_file {}: {:?}", name, e))?;
    file.write_all(data)
        .map_err(|e| format!("write {}: {:?}", name, e))?;
    file.flush().map_err(|e| format!("flush {}: {:?}", name, e))
}

fn create_fat_image(path: &Path) -> Result<(), StdString> {
    {
        let file = File::create(path).map_err(|e| format!("create image: {}", e))?;
        file.set_len(64 * 1024 * 1024)
            .map_err(|e| format!("size image: {}", e))?;
    }
    let mkfs = env_or_tool("MKFS_VFAT", "mkfs.vfat", "/usr/sbin/mkfs.vfat");
    let status = Command::new(&mkfs)
        .args(["-F", "32", "-n", "PICO1541"])
        .arg(path)
        .status()
        .map_err(|e| format!("run {}: {}", mkfs, e))?;
    if !status.success() {
        return Err(format!("{} failed with {}", mkfs, status));
    }

    let dev = HostBlockDev::open(path)?;
    let fs = FileSystem::new(dev, FsOptions::new())
        .map_err(|e| format!("mount FAT32: {:?}", e))?;
    {
        let root = fs.root_dir();

        let demos = root
            .create_dir("DEMOS")
            .map_err(|e| format!("create DEMOS: {:?}", e))?;
        write_fat_file(&demos, "DEMO1.PRG", b"demo1")?;

        let games = root
            .create_dir("GAMES")
            .map_err(|e| format!("create GAMES: {:?}", e))?;
        write_fat_file(&games, "DEMO.PRG", &[1, 8, 1, 2, 3, 4])?;
        write_fat_file(&games, "DEMO.G64", &make_g64())?;
        write_fat_file(&games, "ELITE.D64", &make_d64(1))?;
        write_fat_file(
            &games,
            "Last Ninja - The Palace Disk 1 of 2.d64",
            &make_d64(2),
        )?;
        write_fat_file(
            &games,
            "Last Ninja - The Palace Disk 2 of 2.d64",
            &make_d64(3),
        )?;
        let long_name =
            "This is a very long filename that exceeds sixty three characters in length for testing.d64";
        write_fat_file(&games, long_name, &make_d64(4))?;
        write_fat_file(&games, ".pico1541.cfg", b"hidden-config")?;

        let large = root
            .create_dir("LARGE")
            .map_err(|e| format!("create LARGE: {:?}", e))?;
        for i in 0..520 {
            let name = format!("ITEM{:04}.TXT", i);
            write_fat_file(&large, &name, format!("item{}", i).as_bytes())?;
        }

        write_fat_file(&root, ".DS_Store", b"hidden-ds-store")?;

    }

    fs.unmount().map_err(|e| format!("unmount image: {:?}", e))?;
    Ok(())
}

fn env_or_tool(env_name: &str, tool: &str, fallback: &str) -> StdString {
    if let Ok(path) = std::env::var(env_name) {
        if !path.is_empty() {
            return path;
        }
    }
    find_tool(tool, fallback)
}

fn delete_fat_file(path: &Path, dir_name: &str, file_name: &str) -> Result<(), StdString> {
    let dev = HostBlockDev::open(path)?;
    let fs = FileSystem::new(dev, FsOptions::new())
        .map_err(|e| format!("mount FAT32 for delete: {:?}", e))?;
    {
        let root = fs.root_dir();
        let dir = root
            .open_dir(dir_name)
            .map_err(|e| format!("open dir {}: {:?}", dir_name, e))?;
        dir.remove(file_name)
            .map_err(|e| format!("remove {}: {:?}", file_name, e))?;
    }
    fs.unmount().map_err(|e| format!("unmount after delete: {:?}", e))?;
    Ok(())
}

fn read_saved_location(path: &Path) -> DriveLocation {
    let bytes = std::fs::read(path).expect("read settings file");
    DriveLocation::from_bytes(&bytes).expect("parse saved location")
}

#[test]
#[ignore = "real FAT32 host twin; run via scripts/fwtwin.sh"]
fn test_fwtwin_real_fat32_host_twin() {
    let workdir = match std::env::var_os("PICO1541_FWTWIN_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => std::env::temp_dir().join(format!("pico1541_fwtwin_{}", std::process::id())),
    };
    std::fs::create_dir_all(&workdir).expect("create workdir");
    let image_path = workdir.join("card.img");
    let settings_path = workdir.join("settings.store");

    create_fat_image(&image_path).expect("create real FAT32 image");
    let _ = std::fs::remove_file(&settings_path);

    // ── Session 1: fresh boot, browsing, large folder, mounts, hidden files, settings ──
    block_on(run_session(
        image_path.clone(),
        settings_path.clone(),
        true,
        None,
        move |handles| async move {
            let screen = handles.screen.clone();
            let action = handles.action_channel;
            let log = handles.log.clone();

            wait_for_screen(&screen, "main menu", |s| {
                s.lines[0].contains("Main Menu") && screen_rows_contain(s, "SD Card")
            })
            .await;

            // Let boot-time Unmount/LocationChanged signals settle before driving the menu.
            for _ in 0..200 {
                yield_now().await;
            }
            LOCATION_CHANGED.reset();

            scroll_to_selected(&screen, action, "SD Card", 10).await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "SD root listing", |s| {
                screen_rows_contain(s, "GAMES/") && screen_rows_contain(s, "LARGE/")
            })
            .await;

            // Hidden dot-files must never appear in the browser UI.
            let root_rows = screen.rows_joined();
            assert!(!root_rows.contains(".DS_Store"), "Dot-file leaked into root UI");
            assert!(!root_rows.contains("pico1541"), "Hidden config leaked into root UI");

            // Large folder: page forward to the end and back to the start.
            scroll_to_selected(&screen, action, "LARGE/", 10).await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "LARGE listing", |s| {
                s.lines[0] == "LARGE" && screen_rows_contain(s, "ITEM0000.TXT")
            })
            .await;

            for i in 0..11 {
                let before = screen.snapshot();
                send_action(action, UiAction::SkipDown);
                wait_for_screen_change(&screen, &before, &format!("SkipDown {}", i)).await;
            }
            wait_for_screen(&screen, "last LARGE entry", |s| {
                screen_rows_contain(s, "ITEM0519.TXT")
                    && selected_row(s).is_some_and(|r| r.contains("ITEM0519.TXT"))
            })
            .await;

            for i in 0..11 {
                let before = screen.snapshot();
                send_action(action, UiAction::SkipUp);
                wait_for_screen_change(&screen, &before, &format!("SkipUp {}", i)).await;
            }
            wait_for_screen(&screen, "first LARGE entry", |s| {
                selected_row(s).is_some_and(|r| r.contains("ITEM0000.TXT"))
            })
            .await;

            // Back restores the parent cursor on LARGE (index 2 in the root listing).
            send_action(action, UiAction::Back);
            wait_for_screen(&screen, "root restored with cursor on LARGE", |s| {
                s.lines[0].contains("SD")
                    && selected_row(s).is_some_and(|r| r.contains("LARGE/"))
            })
            .await;

            // Enter GAMES and scroll immediately; delayed LOCATION_CHANGED echo must not
            // reload the directory or jump the cursor.
            let _ = send_action_and_wait_change(&screen, action, UiAction::ScrollUp, "up to GAMES").await;
            wait_for_screen(&screen, "cursor on GAMES/", |s| {
                selected_row(s).is_some_and(|r| r.contains("GAMES/"))
            })
            .await;
            send_action(action, UiAction::Select);
            send_action(action, UiAction::ScrollDown);
            send_action(action, UiAction::ScrollDown);
            wait_for_screen(&screen, "GAMES scrolled to ELITE.D64", |s| {
                s.lines[0] == "GAMES"
                    && s.selected_line == 3
                    && selected_row(s).is_some_and(|r| r.contains("ELITE.D64"))
            })
            .await;
            let rows = screen.rows_joined();
            assert!(!rows.contains("LARGE/"), "Stale parent entries shown in GAMES");
            assert!(!rows.contains(".pico1541"), "Hidden config leaked into GAMES UI");

            let calls_before = log.calls_for("/GAMES");
            let redraws_before = screen.redraw_count();
            LOCATION_CHANGED.signal(());
            wait_for_redraw(&screen, redraws_before).await;
            let echo_snap = screen.snapshot();
            assert_eq!(echo_snap.selected_line, 3, "Echo must not jump cursor to 0");
            assert!(selected_row(&echo_snap).is_some_and(|r| r.contains("ELITE.D64")));
            assert_eq!(
                log.calls_for("/GAMES"),
                calls_before,
                "Echo LOCATION_CHANGED must not reload /GAMES"
            );

            // Back restores root cursor on GAMES (index 1 in root).
            send_action(action, UiAction::Back);
            wait_for_screen(&screen, "root restored after GAMES", |s| {
                s.lines[0].contains("SD")
                    && selected_row(s).is_some_and(|r| r.contains("GAMES/"))
            })
            .await;

            // Re-enter GAMES for mount/unmount checks.
            scroll_to_selected(&screen, action, "GAMES/", 10).await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "GAMES listing", |s| {
                s.lines[0] == "GAMES"
                    && screen_rows_contain(s, "DEMO.PRG")
                    && screen_rows_contain(s, "DEMO.G64")
            })
            .await;

            // PRG mount/unmount preserves cursor and star.
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "PRG mounted", |s| {
                selected_row(s).is_some_and(|r| r.contains("*DEMO.PRG"))
                    && s.selected_line == 1
            })
            .await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "PRG unmounted", |s| {
                selected_row(s).is_some_and(|r| r.contains("> DEMO.PRG") && !r.contains('*'))
                    && s.selected_line == 1
            })
            .await;

            // G64 mount/unmount.
            let _ = send_action_and_wait_change(&screen, action, UiAction::ScrollDown, "to G64").await;
            wait_for_screen(&screen, "cursor on DEMO.G64", |s| {
                selected_row(s).is_some_and(|r| r.contains("DEMO.G64"))
            })
            .await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "G64 mounted", |s| {
                selected_row(s).is_some_and(|r| r.contains("*DEMO.G64"))
                    && s.selected_line == 2
            })
            .await;
            wait_for_opened_path(&log, "/GAMES/DEMO.G64").await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "G64 unmounted", |s| {
                selected_row(s).is_some_and(|r| r.contains("> DEMO.G64") && !r.contains('*'))
                    && s.selected_line == 2
            })
            .await;

            // D64 mount/unmount.
            let _ = send_action_and_wait_change(&screen, action, UiAction::ScrollDown, "to D64").await;
            wait_for_screen(&screen, "cursor on ELITE.D64", |s| {
                selected_row(s).is_some_and(|r| r.contains("ELITE.D64"))
            })
            .await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "D64 mounted", |s| {
                selected_row(s).is_some_and(|r| r.contains("*ELITE.D64"))
                    && s.selected_line == 3
            })
            .await;
            wait_for_opened_path(&log, "/GAMES/ELITE.D64").await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "D64 unmounted", |s| {
                selected_row(s).is_some_and(|r| r.contains("> ELITE.D64") && !r.contains('*'))
                    && s.selected_line == 3
            })
            .await;

            // Middle-differing names: each must mount its own file.
            let _ = send_action_and_wait_change(&screen, action, UiAction::ScrollDown, "to disk 1").await;
            wait_for_screen(&screen, "cursor on Disk 1", |s| {
                selected_row(s).is_some_and(|r| r.contains("Disk 1 of 2.d64"))
            })
            .await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "Disk 1 mounted", |s| {
                selected_row(s).is_some_and(|r| r.contains("*Last Ninja") && r.contains("Disk 1 of 2.d64"))
            })
            .await;
            wait_for_opened_path(&log, "/GAMES/Last Ninja - The Palace Disk 1 of 2.d64").await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "Disk 1 unmounted", |s| {
                selected_row(s).is_some_and(|r| r.contains("Disk 1 of 2.d64") && !r.contains('*'))
            })
            .await;

            let _ = send_action_and_wait_change(&screen, action, UiAction::ScrollDown, "to disk 2").await;
            wait_for_screen(&screen, "cursor on Disk 2", |s| {
                selected_row(s).is_some_and(|r| r.contains("Disk 2 of 2.d64"))
            })
            .await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "Disk 2 mounted", |s| {
                selected_row(s).is_some_and(|r| r.contains("*Last Ninja") && r.contains("Disk 2 of 2.d64"))
            })
            .await;
            wait_for_opened_path(&log, "/GAMES/Last Ninja - The Palace Disk 2 of 2.d64").await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "Disk 2 unmounted", |s| {
                selected_row(s).is_some_and(|r| r.contains("Disk 2 of 2.d64") && !r.contains('*'))
            })
            .await;

            // A filename longer than 63 chars is listed distinctly without panicking.
            let _ = send_action_and_wait_change(&screen, action, UiAction::ScrollDown, "to >63 name").await;
            wait_for_screen(&screen, "cursor on long filename", |s| {
                selected_row(s)
                    .is_some_and(|r| r.contains("This is a very long filename"))
            })
            .await;

            // Return to ELITE.D64, mount it, and persist the location for restart.
            for _ in 0..3 {
                let _ = send_action_and_wait_change(&screen, action, UiAction::ScrollUp, "up to ELITE").await;
            }
            wait_for_screen(&screen, "cursor back on ELITE.D64", |s| {
                selected_row(s).is_some_and(|r| r.contains("ELITE.D64"))
            })
            .await;
            send_action(action, UiAction::Select);
            wait_for_screen(&screen, "ELITE.D64 mounted for restart", |s| {
                s.lines[0] == "GAMES"
                    && selected_row(s).is_some_and(|r| r.contains("*ELITE.D64"))
            })
            .await;
            wait_for_opened_path(&log, "/GAMES/ELITE.D64").await;
            wait_for_settings(
                &handles.settings_path,
                &DriveLocation::DiskImage {
                    path: HString::try_from("/GAMES/ELITE.D64").unwrap(),
                    use_internal: false,
                },
            )
            .await;

            // Hidden dot-files must not appear in any listed directory, including C64 listing data.
            for (path, names) in log.names.lock().unwrap().clone() {
                for name in names {
                    assert!(
                        !name.starts_with('.'),
                        "Hidden dot-file {:?} leaked in listing of {}",
                        name,
                        path
                    );
                }
            }
        },
    ));

    // ── Session 2: boot restore with the persisted location ──
    let saved = read_saved_location(&settings_path);
    assert_eq!(
        saved,
        DriveLocation::DiskImage {
            path: HString::try_from("/GAMES/ELITE.D64").unwrap(),
            use_internal: false,
        }
    );
    block_on(run_session(
        image_path.clone(),
        settings_path.clone(),
        true,
        Some(saved),
        move |handles| async move {
            let screen = handles.screen.clone();
            wait_for_screen(&screen, "boot restored /GAMES with *ELITE.D64", |s| {
                s.lines[0] == "GAMES"
                    && screen_rows_contain(s, "*ELITE.D64")
            })
            .await;
        },
    ));

    // ── Session 3: delete the saved image; restore falls back to /GAMES ──
    delete_fat_file(&image_path, "GAMES", "ELITE.D64").expect("delete ELITE.D64 from FAT image");
    let saved = read_saved_location(&settings_path);
    block_on(run_session(
        image_path.clone(),
        settings_path.clone(),
        true,
        Some(saved),
        move |handles| async move {
            let screen = handles.screen.clone();
            wait_for_screen(&screen, "boot restored /GAMES fallback", |s| {
                s.lines[0] == "GAMES"
                    && screen_rows_contain(s, "DEMO.PRG")
                    && !screen_rows_contain(s, "ELITE.D64")
            })
            .await;
            assert!(!screen.rows_joined().contains('*'));
            wait_for_settings(
                &handles.settings_path,
                &DriveLocation::VirtualDirectory {
                    path: HString::try_from("/GAMES").unwrap(),
                    use_internal: false,
                },
            )
            .await;
        },
    ));

    // ── Session 4: SD card unavailable; restore falls back to Main Menu ──
    let saved = read_saved_location(&settings_path);
    block_on(run_session(
        image_path.clone(),
        settings_path.clone(),
        false,
        Some(saved),
        move |handles| async move {
            let screen = handles.screen.clone();
            wait_for_screen(&screen, "main menu with SD unavailable", |s| {
                s.lines[0].contains("Main Menu") && screen_rows_contain(s, "SD Card (X)")
            })
            .await;
            handles.pin.set_present(false);
        },
    ));

    // The image file stays in the scratch directory for the caller to clean up.
    assert!(image_path.exists());
}

fn screen_rows_contain(snap: &ScreenSnapshot, needle: &str) -> bool {
    snap.lines[1..].iter().any(|line| line.contains(needle))
}
