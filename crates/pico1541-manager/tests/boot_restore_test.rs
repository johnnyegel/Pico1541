use core::cell::RefCell;
use core::str::FromStr;
use std::collections::HashSet;
use std::rc::Rc;
use std::string::String as StdString;

use embassy_futures::block_on;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::mutex::Mutex;
use embedded_io_async::{ErrorType, Read, Seek, SeekFrom};
use heapless::String;
use pico1541_common::snooper::SnooperConfig;
use pico1541_common::sound::SoundSettings;
use pico1541_common::DriveLocation;
use pico1541_manager::driver::{
    DisplayDriver, FileInfo, FileStorageDriver, IndicatorDriver, RgbLedDriver, StatusLedMode,
};
use pico1541_manager::formats::Error as FormatError;
use pico1541_manager::storage::Error as StorageError;
use pico1541_manager::tasks::ui::{MainMenuTask, PageState, UiContext};
use pico1541_manager::{InternalCommand, MountPayload, SettingsCommand};

static TIME_NOW: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[no_mangle]
fn _embassy_time_now() -> u64 {
    TIME_NOW.load(core::sync::atomic::Ordering::Acquire)
}

#[no_mangle]
fn _embassy_time_schedule_wake(at: u64, waker: &core::task::Waker) {
    TIME_NOW.fetch_max(at, core::sync::atomic::Ordering::AcqRel);
    waker.wake_by_ref();
}

static LOCATION: Mutex<CriticalSectionRawMutex, DriveLocation> = Mutex::new(DriveLocation::Root);

#[derive(Clone)]
struct MockDisplay;

impl DisplayDriver for MockDisplay {
    async fn clear(&mut self) {}
    async fn print(&mut self, _line: u8, _text: &str) {}
    async fn print_large(&mut self, _line: u8, _text: &str) {}
    async fn update(&mut self) {}
    async fn redraw(&mut self) {}
    fn request_redraw(&mut self) {}
    fn is_dirty(&self) -> bool {
        false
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

struct MockFile {
    present: bool,
}

impl ErrorType for MockFile {
    type Error = StorageError;
}

impl Read for MockFile {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        if self.present {
            for b in buf.iter_mut() {
                *b = 0;
            }
            Ok(buf.len().min(1))
        } else {
            Err(StorageError::Io)
        }
    }
}

impl Seek for MockFile {
    async fn seek(&mut self, _pos: SeekFrom) -> Result<u64, Self::Error> {
        if self.present {
            Ok(0)
        } else {
            Err(StorageError::Io)
        }
    }
}

#[derive(Clone)]
struct MockStorage {
    available: Rc<core::cell::Cell<bool>>,
    dirs: Rc<RefCell<HashSet<StdString>>>,
    files: Rc<RefCell<HashSet<StdString>>>,
}

impl MockStorage {
    fn new(available: bool, dirs: &[&str], files: &[&str]) -> Self {
        Self {
            available: Rc::new(core::cell::Cell::new(available)),
            dirs: Rc::new(RefCell::new(dirs.iter().map(|s| StdString::from(*s)).collect())),
            files: Rc::new(RefCell::new(files.iter().map(|s| StdString::from(*s)).collect())),
        }
    }
}

impl FileStorageDriver for MockStorage {
    type File = MockFile;

    async fn is_available(&self) -> bool {
        self.available.get()
    }

    async fn list_dir(
        &mut self,
        path: &str,
        _callback: impl FnMut(FileInfo),
    ) -> Result<(), FormatError> {
        if self.dirs.borrow().contains(path) {
            Ok(())
        } else {
            Err(FormatError::Io)
        }
    }

    async fn open_file(&mut self, path: &str) -> Result<(), FormatError> {
        if self.files.borrow().contains(path) {
            Ok(())
        } else {
            Err(FormatError::FileNotFound)
        }
    }

    fn open_file_handle(&self, path: &str) -> Self::File {
        MockFile {
            present: self.files.borrow().contains(path),
        }
    }

    async fn list_dir_range(
        &mut self,
        path: &str,
        _start_index: usize,
        _count: usize,
        _callback: impl FnMut(FileInfo),
    ) -> Result<(), FormatError> {
        if self.dirs.borrow().contains(path) {
            Ok(())
        } else {
            Err(FormatError::Io)
        }
    }
}

type CommandChannel = Channel<CriticalSectionRawMutex, InternalCommand, 32>;
type SettingsChannel = Channel<CriticalSectionRawMutex, SettingsCommand, 8>;

struct RestoreRig {
    task: MainMenuTask<MockDisplay, MockLeds, MockIndicator, MockStorage, MockStorage>,
    command_channel: &'static CommandChannel,
}

impl RestoreRig {
    fn new(
        storage: MockStorage,
        internal: MockStorage,
        saved: DriveLocation,
    ) -> Self {
        let command_channel: &'static CommandChannel =
            Box::leak(Box::new(CommandChannel::new()));
        let settings_channel: &'static SettingsChannel =
            Box::leak(Box::new(SettingsChannel::new()));
        let config: &'static SnooperConfig = Box::leak(Box::new(SnooperConfig::new(8)));
        let context = UiContext {
            action_rx: Box::leak(Box::new(Channel::new())).receiver(),
            cmd_tx: command_channel.sender(),
            settings_tx: settings_channel.sender(),
        };
        let task = MainMenuTask::new(
            MockDisplay,
            MockLeds,
            MockIndicator,
            storage,
            internal,
            &LOCATION,
            config,
            String::from_str("").unwrap(),
            250_000_000,
            context,
            SoundSettings::default(),
        )
        .with_initial_location(saved);
        Self {
            task,
            command_channel,
        }
    }

    fn mount_command(&self) -> Option<InternalCommand> {
        self.command_channel.receiver().try_receive().ok()
    }
}

fn some_dir(path: &str) -> DriveLocation {
    DriveLocation::VirtualDirectory {
        path: String::try_from(path).unwrap(),
        use_internal: false,
    }
}

fn some_internal_dir(path: &str) -> DriveLocation {
    DriveLocation::VirtualDirectory {
        path: String::try_from(path).unwrap(),
        use_internal: true,
    }
}

fn some_image(path: &str) -> DriveLocation {
    DriveLocation::DiskImage {
        path: String::try_from(path).unwrap(),
        use_internal: false,
    }
}

enum ExpectedMount {
    VirtualDirectory(&'static str, bool),
    D64(&'static str, bool),
    G64(&'static str, bool),
}

fn assert_mount(rig: &RestoreRig, expected: ExpectedMount) {
    let cmd = rig
        .mount_command()
        .expect("Expected a Mount command to be sent");
    let payload = match cmd {
        InternalCommand::Mount(payload) => payload,
        other => panic!("Expected Mount command, got {:?}", other),
    };
    match (payload, expected) {
        (MountPayload::VirtualDirectory(path, use_internal), ExpectedMount::VirtualDirectory(expected_path, expected_internal)) => {
            assert_eq!(path.as_str(), expected_path);
            assert_eq!(use_internal, expected_internal);
        }
        (MountPayload::D64(path, use_internal), ExpectedMount::D64(expected_path, expected_internal)) => {
            assert_eq!(path.as_str(), expected_path);
            assert_eq!(use_internal, expected_internal);
        }
        (MountPayload::G64(path, use_internal), ExpectedMount::G64(expected_path, expected_internal)) => {
            assert_eq!(path.as_str(), expected_path);
            assert_eq!(use_internal, expected_internal);
        }
        (other, expected) => panic!(
            "Unexpected mount payload {:?} (expected variant {})",
            other,
            match expected {
                ExpectedMount::VirtualDirectory(..) => "VirtualDirectory",
                ExpectedMount::D64(..) => "D64",
                ExpectedMount::G64(..) => "G64",
            }
        ),
    }
}

#[test]
fn test_restore_root_returns_main_menu() {
    let storage = MockStorage::new(true, &["/"], &[]);
    let internal = MockStorage::new(true, &["/files"], &[]);
    let mut rig = RestoreRig::new(storage, internal, DriveLocation::Root);

    let state = block_on(rig.task.restore_initial_location());
    assert_eq!(state, PageState::MainMenu);
    assert!(rig.mount_command().is_none(), "Root restore must not send Mount");
}

#[test]
fn test_restore_existing_sd_directory() {
    let storage = MockStorage::new(true, &["/", "/GAMES"], &[]);
    let internal = MockStorage::new(true, &["/files"], &[]);
    let mut rig = RestoreRig::new(storage, internal, some_dir("/GAMES"));

    let state = block_on(rig.task.restore_initial_location());
    assert_eq!(state, PageState::SdCardMenu);
    assert_mount(&rig, ExpectedMount::VirtualDirectory("/GAMES", false));
}

#[test]
fn test_restore_existing_d64_and_g64() {
    {
        let storage = MockStorage::new(true, &["/", "/GAMES"], &["/GAMES/ELITE.D64"]);
        let internal = MockStorage::new(true, &["/files"], &[]);
        let mut rig = RestoreRig::new(storage, internal, some_image("/GAMES/ELITE.D64"));
        let state = block_on(rig.task.restore_initial_location());
        assert_eq!(state, PageState::SdCardMenu);
        assert_mount(&rig, ExpectedMount::D64("/GAMES/ELITE.D64", false));
    }

    {
        let storage = MockStorage::new(true, &["/", "/GAMES"], &["/GAMES/DEMO.G64"]);
        let internal = MockStorage::new(true, &["/files"], &[]);
        let mut rig = RestoreRig::new(storage, internal, some_image("/GAMES/DEMO.G64"));
        let state = block_on(rig.task.restore_initial_location());
        assert_eq!(state, PageState::SdCardMenu);
        assert_mount(&rig, ExpectedMount::G64("/GAMES/DEMO.G64", false));
    }

    {
        let storage = MockStorage::new(true, &["/", "/GAMES"], &["/GAMES/demo.g64"]);
        let internal = MockStorage::new(true, &["/files"], &[]);
        let mut rig = RestoreRig::new(storage, internal, some_image("/GAMES/demo.g64"));
        let state = block_on(rig.task.restore_initial_location());
        assert_eq!(state, PageState::SdCardMenu);
        assert_mount(&rig, ExpectedMount::G64("/GAMES/demo.g64", false));
    }
}

#[test]
fn test_restore_deleted_disk_image_falls_back_to_parent_dir() {
    let storage = MockStorage::new(true, &["/", "/GAMES"], &[]);
    let internal = MockStorage::new(true, &["/files"], &[]);
    let mut rig = RestoreRig::new(storage, internal, some_image("/GAMES/MISSING.D64"));

    let state = block_on(rig.task.restore_initial_location());
    assert_eq!(state, PageState::SdCardMenu);
    assert_mount(&rig, ExpectedMount::VirtualDirectory("/GAMES", false));
}

#[test]
fn test_restore_deleted_directory_falls_back_to_storage_root() {
    {
        let storage = MockStorage::new(true, &["/"], &[]);
        let internal = MockStorage::new(true, &["/files"], &[]);
        let mut rig = RestoreRig::new(storage, internal, some_dir("/DELETED"));

        let state = block_on(rig.task.restore_initial_location());
        assert_eq!(state, PageState::SdCardMenu);
        assert_mount(&rig, ExpectedMount::VirtualDirectory("/", false));
    }

    {
        let storage = MockStorage::new(true, &["/"], &[]);
        let internal = MockStorage::new(true, &["/files"], &[]);
        let mut rig = RestoreRig::new(
            storage,
            internal,
            some_internal_dir("/files/DELETED"),
        );

        let state = block_on(rig.task.restore_initial_location());
        assert_eq!(state, PageState::InternalMenu);
        assert_mount(&rig, ExpectedMount::VirtualDirectory("/files", true));
    }
}

#[test]
fn test_restore_sd_unavailable_falls_back_to_main_menu() {
    let storage = MockStorage::new(false, &["/", "/GAMES"], &[]);
    let internal = MockStorage::new(true, &["/files"], &[]);
    let mut rig = RestoreRig::new(storage, internal, some_dir("/GAMES"));

    let state = block_on(rig.task.restore_initial_location());
    assert_eq!(state, PageState::MainMenu);
    assert!(
        rig.mount_command().is_none(),
        "Unavailable SD card must not send Mount"
    );
}
