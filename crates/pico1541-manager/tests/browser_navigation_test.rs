use core::cell::{Cell, RefCell};
use core::future::pending;
use core::str::FromStr;
use std::collections::HashMap;
use std::rc::Rc;
use std::string::String as StdString;
use std::vec::Vec as StdVec;

use embassy_futures::block_on;
use embassy_futures::select::{select, Either};
use embassy_futures::yield_now;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::mutex::Mutex;
use heapless::String;
use heapless::Vec as HVec;
use pico1541_common::snooper::SnooperConfig;
use pico1541_common::DriveLocation;
use pico1541_manager::driver::{
    DisplayDriver, FileInfo, FileStorageDriver, IndicatorDriver, RgbLedDriver, StatusLedMode,
};
use pico1541_manager::formats::Error as FormatError;
use pico1541_manager::storage::MemoryStorage;
use pico1541_manager::tasks::mount_manager::{
    clear_active_children, set_active_children, CachedChildEntry, SHARED_CACHE_CAPACITY,
};
use pico1541_manager::tasks::ui::browser::run_sd_card_menu;
use pico1541_manager::tasks::ui::{MenuContext, PageState, UiContext};
use pico1541_manager::{InternalCommand, SettingsCommand, UiAction, LOCATION_CHANGED};

#[no_mangle]
fn _embassy_time_now() -> u64 {
    0
}

#[no_mangle]
fn _embassy_time_schedule_wake(_at: u64, _waker: &core::task::Waker) {}

static TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());
static LOCATION: Mutex<CriticalSectionRawMutex, DriveLocation> = Mutex::new(DriveLocation::Root);

type ActionChannel = Channel<CriticalSectionRawMutex, UiAction, 16>;
type CommandChannel = Channel<CriticalSectionRawMutex, InternalCommand, 32>;
type SettingsChannel = Channel<CriticalSectionRawMutex, SettingsCommand, 8>;

fn file_info(name: &str, is_dir: bool, size: u32) -> FileInfo {
    let mut info = FileInfo {
        name: [0u8; 64],
        size,
        is_dir,
    };
    let bytes = name.as_bytes();
    let len = bytes.len().min(63);
    info.name[..len].copy_from_slice(&bytes[..len]);
    info
}

fn dir_info(name: &str) -> FileInfo {
    file_info(name, true, 0)
}

fn file_entry(name: &str) -> FileInfo {
    file_info(name, false, 1000)
}

#[derive(Clone)]
struct TreeMockStorage {
    dirs: Rc<RefCell<HashMap<StdString, StdVec<FileInfo>>>>,
    list_dir_calls: Rc<RefCell<HashMap<StdString, usize>>>,
    available: Rc<Cell<bool>>,
}

impl TreeMockStorage {
    fn new(dirs: &[(&str, &[FileInfo])]) -> Self {
        let map = dirs
            .iter()
            .map(|(path, entries)| (StdString::from(*path), entries.to_vec()))
            .collect();
        Self {
            dirs: Rc::new(RefCell::new(map)),
            list_dir_calls: Rc::new(RefCell::new(HashMap::new())),
            available: Rc::new(Cell::new(true)),
        }
    }

    fn calls_for(&self, path: &str) -> usize {
        self.list_dir_calls
            .borrow()
            .get(path)
            .copied()
            .unwrap_or(0)
    }
}

impl FileStorageDriver for TreeMockStorage {
    type File = MemoryStorage<'static>;

    async fn is_available(&self) -> bool {
        self.available.get()
    }

    async fn list_dir(
        &mut self,
        path: &str,
        mut callback: impl FnMut(FileInfo),
    ) -> Result<(), FormatError> {
        *self
            .list_dir_calls
            .borrow_mut()
            .entry(StdString::from(path))
            .or_insert(0) += 1;

        let dirs = self.dirs.borrow();
        let entries = dirs.get(path).ok_or(FormatError::Io)?;
        for entry in entries {
            callback(*entry);
        }
        Ok(())
    }

    async fn open_file(&mut self, _path: &str) -> Result<(), FormatError> {
        Ok(())
    }

    fn open_file_handle(&self, _path: &str) -> Self::File {
        MemoryStorage::new(&[])
    }
}

#[derive(Clone, Debug)]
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

struct MockLeds;

impl RgbLedDriver for MockLeds {
    fn set_color(&mut self, _r: bool, _g: bool, _b: bool) {}
    fn set_status(&mut self, _mode: StatusLedMode) {}
}

struct MockIndicator;

impl IndicatorDriver for MockIndicator {
    fn beep(&mut self) {}
}

#[derive(Clone, Copy)]
struct Channels {
    action: &'static ActionChannel,
    command: &'static CommandChannel,
    settings: &'static SettingsChannel,
}

impl Channels {
    fn new() -> Self {
        Self {
            action: Box::leak(Box::new(ActionChannel::new())),
            command: Box::leak(Box::new(CommandChannel::new())),
            settings: Box::leak(Box::new(SettingsChannel::new())),
        }
    }

    fn context(&self) -> UiContext {
        UiContext {
            action_rx: self.action.receiver(),
            cmd_tx: self.command.sender(),
            settings_tx: self.settings.sender(),
        }
    }
}

struct BrowserPaths {
    sd_path: String<128>,
    internal_path: String<128>,
    usb_path: String<128>,
    mounted_file_path: Option<String<128>>,
    rom_name: String<32>,
}

impl BrowserPaths {
    fn new() -> Self {
        Self {
            sd_path: String::from_str("/").unwrap(),
            internal_path: String::from_str("/files").unwrap(),
            usb_path: String::from_str("/").unwrap(),
            mounted_file_path: None,
            rom_name: String::new(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_browser<F, Fut>(
    display: &mut RecordingDisplay,
    storage: &mut TreeMockStorage,
    internal: &mut TreeMockStorage,
    leds: &mut MockLeds,
    indicator: &mut MockIndicator,
    config: &SnooperConfig,
    paths: &mut BrowserPaths,
    channels: Channels,
    driver: F,
) -> PageState
where
    F: FnOnce() -> Fut,
    Fut: core::future::Future<Output = ()>,
{
    let mut ctx = MenuContext {
        display,
        leds,
        _indicator: indicator,
        storage,
        internal,
        location: &LOCATION,
        config,
        sd_path: &mut paths.sd_path,
        internal_path: &mut paths.internal_path,
        usb_path: &mut paths.usb_path,
        mounted_file_path: &mut paths.mounted_file_path,
        rom_name: &mut paths.rom_name,
        sys_clock_freq: 250_000_000,
        context: channels.context(),
    };
    let browser = run_sd_card_menu(&mut ctx);
    let driver_fut = driver();
    match select(browser, driver_fut).await {
        Either::First(page) => page,
        Either::Second(_) => panic!("Driver finished before the browser exited"),
    }
}

async fn wait_for_screen<F>(display: &RecordingDisplay, desc: &str, cond: F)
where
    F: Fn(&ScreenSnapshot) -> bool,
{
    for _ in 0..50_000 {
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

async fn wait_for_redraw(display: &RecordingDisplay, previous_redraws: usize) {
    for _ in 0..50_000 {
        if display.redraw_count() > previous_redraws {
            return;
        }
        yield_now().await;
    }
    panic!(
        "Timed out waiting for redraw after {}; last screen: {:?}",
        previous_redraws,
        display.snapshot()
    );
}

async fn reset_global_state() {
    LOCATION_CHANGED.reset();
    clear_active_children().await;
    *LOCATION.lock().await = DriveLocation::Root;
}

async fn set_location(location: DriveLocation) {
    *LOCATION.lock().await = location;
    LOCATION_CHANGED.signal(());
}

fn root_location() -> DriveLocation {
    DriveLocation::VirtualDirectory {
        path: String::try_from("/").unwrap(),
        use_internal: false,
    }
}

fn dir_location(path: &str) -> DriveLocation {
    DriveLocation::VirtualDirectory {
        path: String::try_from(path).unwrap(),
        use_internal: false,
    }
}

fn dir_location_internal(path: &str) -> DriveLocation {
    DriveLocation::VirtualDirectory {
        path: String::try_from(path).unwrap(),
        use_internal: true,
    }
}

fn image_location(path: &str) -> DriveLocation {
    DriveLocation::DiskImage {
        path: String::try_from(path).unwrap(),
        use_internal: false,
    }
}

async fn finish_driver() {
    pending::<()>().await;
}

fn send_action(channels: Channels, action: UiAction) {
    channels.action.sender().try_send(action).unwrap();
}

async fn exit_with_home(channels: Channels) {
    send_action(channels, UiAction::Home);
    finish_driver().await;
}

#[test]
fn test_enter_subdir_shows_subdir_entries_and_preserves_cursor_on_delayed_location_changed() {
    let _lock = TEST_MUTEX.lock().unwrap();
    let display = RecordingDisplay::new();
    let screen = display.clone();
    let root_entries = [dir_info("GAMES"), file_entry("ELITE.D64"), dir_info("DEMOS")];
    let games_entries = [
        file_entry("ONE.PRG"),
        file_entry("TWO.PRG"),
        file_entry("THREE.PRG"),
    ];
    let storage = TreeMockStorage::new(&[("/", &root_entries), ("/GAMES", &games_entries)]);
    let calls = storage.clone();
    let channels = Channels::new();
    let mut display = display;
    let mut storage = storage;
    let mut internal = TreeMockStorage::new(&[("/files", &[])]);
    let mut leds = MockLeds;
    let mut indicator = MockIndicator;
    let config = SnooperConfig::new(8);
    let mut paths = BrowserPaths::new();

    let page = block_on(async {
        reset_global_state().await;
        let mut cached = HVec::<CachedChildEntry, SHARED_CACHE_CAPACITY>::new();
        for (name, is_dir) in [("GAMES", true), ("ELITE.D64", false), ("DEMOS", true)] {
            cached
                .push(CachedChildEntry {
                    petscii_name: [0u8; 16],
                    real_name: String::try_from(name).unwrap(),
                    is_dir,
                })
                .unwrap();
        }
        set_active_children(String::try_from("/").unwrap(), false, cached).await;
        *LOCATION.lock().await = root_location();

        run_browser(
            &mut display,
            &mut storage,
            &mut internal,
            &mut leds,
            &mut indicator,
            &config,
            &mut paths,
            channels,
            || async {
                wait_for_screen(&screen, "initial root render", |s| {
                    s.lines[0] == "SD CARD" && s.lines[1].contains("GAMES/")
                })
                .await;

                send_action(channels, UiAction::Select);
                send_action(channels, UiAction::ScrollDown);
                send_action(channels, UiAction::ScrollDown);

                wait_for_screen(&screen, "subdirectory render with cursor at index 2", |s| {
                    s.lines[0] == "GAMES"
                        && s.selected_line == 3
                        && s.lines[3].contains("> THREE.PRG")
                })
                .await;

                let calls_before = calls.calls_for("/GAMES");
                assert!(calls_before > 0, "Expected /GAMES to be loaded at least once");
                let redraws_before = screen.redraw_count();

                set_location(dir_location("/GAMES")).await;
                wait_for_redraw(&screen, redraws_before).await;

                let snap = screen.snapshot();
                assert_eq!(snap.lines[0], "GAMES", "Title must remain GAMES");
                assert_eq!(snap.selected_line, 3, "Cursor must not jump to index 0");
                assert!(snap.lines[1].contains("ONE.PRG"));
                assert!(snap.lines[2].contains("TWO.PRG"));
                assert!(snap.lines[3].contains("> THREE.PRG"));
                let rows = screen.rows_joined();
                assert!(!rows.contains("GAMES/"), "Stale root entries were rendered");
                assert!(!rows.contains("ELITE.D64"), "Stale root entries were rendered");
                assert_eq!(
                    calls.calls_for("/GAMES"),
                    calls_before,
                    "Echo LOCATION_CHANGED must not reload /GAMES"
                );

                exit_with_home(channels).await;
            },
        )
        .await
    });

    assert_eq!(page, PageState::MainMenu);
}

#[test]
fn test_back_navigation_restores_parent_entries_and_cursor_stack() {
    let _lock = TEST_MUTEX.lock().unwrap();
    let display = RecordingDisplay::new();
    let screen = display.clone();
    let root_entries = [
        dir_info("DEMOS"),
        file_entry("ELITE.D64"),
        dir_info("GAMES"),
    ];
    let games_entries = [file_entry("GAME1.PRG"), file_entry("GAME2.PRG")];
    let storage = TreeMockStorage::new(&[("/", &root_entries), ("/GAMES", &games_entries)]);
    let channels = Channels::new();
    let mut display = display;
    let mut storage = storage;
    let mut internal = TreeMockStorage::new(&[("/files", &[])]);
    let mut leds = MockLeds;
    let mut indicator = MockIndicator;
    let config = SnooperConfig::new(8);
    let mut paths = BrowserPaths::new();

    let page = block_on(async {
        reset_global_state().await;
        *LOCATION.lock().await = root_location();

        run_browser(
            &mut display,
            &mut storage,
            &mut internal,
            &mut leds,
            &mut indicator,
            &config,
            &mut paths,
            channels,
            || async {
                wait_for_screen(&screen, "initial root render", |s| {
                    s.lines[0] == "SD CARD" && s.lines[1].contains("DEMOS/")
                })
                .await;

                send_action(channels, UiAction::ScrollDown);
                send_action(channels, UiAction::ScrollDown);
                wait_for_screen(&screen, "root cursor at GAMES index 2", |s| {
                    s.selected_line == 3 && s.lines[3].contains("> GAMES/")
                })
                .await;

                send_action(channels, UiAction::Select);
                wait_for_screen(&screen, "inside GAMES", |s| {
                    s.lines[0] == "GAMES" && s.lines[1].contains("GAME1.PRG")
                })
                .await;
                *LOCATION.lock().await = dir_location("/GAMES");

                send_action(channels, UiAction::Back);
                wait_for_screen(&screen, "back to root with restored cursor", |s| {
                    s.lines[0] == "SD CARD"
                        && s.selected_line == 3
                        && s.lines[3].contains("> GAMES/")
                })
                .await;

                *LOCATION.lock().await = root_location();
                let redraws_before = screen.redraw_count();
                LOCATION_CHANGED.signal(());
                wait_for_redraw(&screen, redraws_before).await;

                let snap = screen.snapshot();
                assert_eq!(snap.lines[0], "SD CARD");
                assert_eq!(snap.selected_line, 3, "Back must restore cursor on GAMES");
                assert!(screen.rows_joined().contains("DEMOS/"));
                assert!(screen.rows_joined().contains("ELITE.D64"));

                exit_with_home(channels).await;
            },
        )
        .await
    });

    assert_eq!(page, PageState::MainMenu);
}

#[test]
fn test_mount_and_unmount_disk_image_preserves_cursor() {
    let _lock = TEST_MUTEX.lock().unwrap();
    let display = RecordingDisplay::new();
    let screen = display.clone();
    let root_entries = [dir_info("GAMES"), file_entry("ELITE.D64")];
    let storage = TreeMockStorage::new(&[("/", &root_entries)]);
    let channels = Channels::new();
    let mut display = display;
    let mut storage = storage;
    let mut internal = TreeMockStorage::new(&[("/files", &[])]);
    let mut leds = MockLeds;
    let mut indicator = MockIndicator;
    let config = SnooperConfig::new(8);
    let mut paths = BrowserPaths::new();

    let page = block_on(async {
        reset_global_state().await;
        *LOCATION.lock().await = root_location();

        run_browser(
            &mut display,
            &mut storage,
            &mut internal,
            &mut leds,
            &mut indicator,
            &config,
            &mut paths,
            channels,
            || async {
                wait_for_screen(&screen, "initial root render", |s| {
                    s.lines[0] == "SD CARD" && s.lines[1].contains("GAMES/")
                })
                .await;

                send_action(channels, UiAction::ScrollDown);
                wait_for_screen(&screen, "cursor on ELITE.D64", |s| {
                    s.selected_line == 2 && s.lines[2].contains("> ELITE.D64")
                })
                .await;

                send_action(channels, UiAction::Select);
                wait_for_screen(&screen, "mounted ELITE.D64 indicator", |s| {
                    s.lines[0] == "SD CARD"
                        && s.selected_line == 2
                        && s.lines[2].contains("*ELITE.D64")
                })
                .await;

                let redraws_before = screen.redraw_count();
                set_location(image_location("/ELITE.D64")).await;
                wait_for_redraw(&screen, redraws_before).await;
                let snap = screen.snapshot();
                assert_eq!(snap.selected_line, 2);
                assert!(snap.lines[2].contains("*ELITE.D64"));

                send_action(channels, UiAction::Select);
                wait_for_screen(&screen, "unmounted ELITE.D64", |s| {
                    s.lines[0] == "SD CARD"
                        && s.selected_line == 2
                        && s.lines[2].contains("> ELITE.D64")
                        && !s.lines[2].contains('*')
                })
                .await;

                *LOCATION.lock().await = root_location();
                let redraws_before = screen.redraw_count();
                LOCATION_CHANGED.signal(());
                wait_for_redraw(&screen, redraws_before).await;

                let snap = screen.snapshot();
                assert_eq!(snap.selected_line, 2, "Cursor must remain on ELITE.D64");
                assert!(!screen.rows_joined().contains('*'));
                assert!(snap.lines[2].contains("> ELITE.D64"));

                exit_with_home(channels).await;
            },
        )
        .await
    });

    assert_eq!(page, PageState::MainMenu);
}

#[test]
fn test_external_cd_commands_sync_browser() {
    let _lock = TEST_MUTEX.lock().unwrap();

    // First run: external mount/unmount/CD and a switched-storage return to main menu.
    {
        let display = RecordingDisplay::new();
        let screen = display.clone();
        let games_entries = [
            file_entry("ALPHA.PRG"),
            file_entry("BETA.PRG"),
            file_entry("ELITE.D64"),
        ];
        let demos_entries = [file_entry("DEMO1.PRG"), file_entry("DEMO2.PRG")];
        let storage = TreeMockStorage::new(&[
            ("/GAMES", &games_entries),
            ("/DEMOS", &demos_entries),
        ]);
        let channels = Channels::new();
        let mut display = display;
        let mut storage = storage;
        let mut internal = TreeMockStorage::new(&[("/files", &[])]);
        let mut leds = MockLeds;
        let mut indicator = MockIndicator;
        let config = SnooperConfig::new(8);
        let mut paths = BrowserPaths::new();

        let page = block_on(async {
            reset_global_state().await;
            *LOCATION.lock().await = dir_location("/GAMES");

            run_browser(
                &mut display,
                &mut storage,
                &mut internal,
                &mut leds,
                &mut indicator,
                &config,
                &mut paths,
                channels,
                || async {
                    wait_for_screen(&screen, "initial GAMES render", |s| {
                        s.lines[0] == "GAMES" && s.lines[1].contains("ALPHA.PRG")
                    })
                    .await;

                    send_action(channels, UiAction::ScrollDown);
                    send_action(channels, UiAction::ScrollDown);
                    wait_for_screen(&screen, "GAMES cursor at ELITE.D64", |s| {
                        s.selected_line == 3 && s.lines[3].contains("> ELITE.D64")
                    })
                    .await;

                    let redraws_before = screen.redraw_count();
                    set_location(image_location("/GAMES/ELITE.D64")).await;
                    wait_for_redraw(&screen, redraws_before).await;
                    let snap = screen.snapshot();
                    assert_eq!(snap.selected_line, 3);
                    assert!(snap.lines[3].contains("*ELITE.D64"));

                    let redraws_before = screen.redraw_count();
                    set_location(dir_location("/GAMES")).await;
                    wait_for_redraw(&screen, redraws_before).await;
                    let snap = screen.snapshot();
                    assert_eq!(snap.selected_line, 3, "External unmount keeps cursor");
                    assert!(!screen.rows_joined().contains('*'));
                    assert!(snap.lines[3].contains("> ELITE.D64"));

                    let redraws_before = screen.redraw_count();
                    set_location(dir_location("/DEMOS")).await;
                    wait_for_redraw(&screen, redraws_before).await;
                    let snap = screen.snapshot();
                    assert_eq!(snap.lines[0], "DEMOS");
                    assert_eq!(snap.selected_line, 1, "External CD resets cursor to 0");
                    assert!(snap.lines[1].contains("> DEMO1.PRG"));
                    assert!(screen.rows_joined().contains("DEMO2.PRG"));

                    set_location(dir_location_internal("/DEMOS")).await;
                    finish_driver().await;
                },
            )
            .await
        });

        assert_eq!(
            page,
            PageState::MainMenu,
            "Switched use_internal must return to MainMenu"
        );
    }

    // Second run: external Root returns to main menu.
    {
        let display = RecordingDisplay::new();
        let screen = display.clone();
        let games_entries = [
            file_entry("ALPHA.PRG"),
            file_entry("BETA.PRG"),
            file_entry("ELITE.D64"),
        ];
        let storage = TreeMockStorage::new(&[("/GAMES", &games_entries)]);
        let channels = Channels::new();
        let mut display = display;
        let mut storage = storage;
        let mut internal = TreeMockStorage::new(&[("/files", &[])]);
        let mut leds = MockLeds;
        let mut indicator = MockIndicator;
        let config = SnooperConfig::new(8);
        let mut paths = BrowserPaths::new();

        let page = block_on(async {
            reset_global_state().await;
            *LOCATION.lock().await = dir_location("/GAMES");

            run_browser(
                &mut display,
                &mut storage,
                &mut internal,
                &mut leds,
                &mut indicator,
                &config,
                &mut paths,
                channels,
                || async {
                    wait_for_screen(&screen, "initial GAMES render", |s| {
                        s.lines[0] == "GAMES" && s.lines[1].contains("ALPHA.PRG")
                    })
                    .await;

                    set_location(DriveLocation::Root).await;
                    finish_driver().await;
                },
            )
            .await
        });

        assert_eq!(page, PageState::MainMenu);
    }
}

#[test]
fn test_empty_subdirectory_and_back() {
    let _lock = TEST_MUTEX.lock().unwrap();
    let display = RecordingDisplay::new();
    let screen = display.clone();
    let root_entries = [
        file_entry("README.TXT"),
        dir_info("EMPTY"),
        file_entry("ELITE.D64"),
    ];
    let storage = TreeMockStorage::new(&[("/", &root_entries), ("/EMPTY", &[])]);
    let channels = Channels::new();
    let mut display = display;
    let mut storage = storage;
    let mut internal = TreeMockStorage::new(&[("/files", &[])]);
    let mut leds = MockLeds;
    let mut indicator = MockIndicator;
    let config = SnooperConfig::new(8);
    let mut paths = BrowserPaths::new();

    let page = block_on(async {
        reset_global_state().await;
        *LOCATION.lock().await = root_location();

        run_browser(
            &mut display,
            &mut storage,
            &mut internal,
            &mut leds,
            &mut indicator,
            &config,
            &mut paths,
            channels,
            || async {
                wait_for_screen(&screen, "initial root render", |s| {
                    s.lines[0] == "SD CARD" && s.lines[1].contains("README.TXT")
                })
                .await;

                send_action(channels, UiAction::ScrollDown);
                wait_for_screen(&screen, "cursor on EMPTY", |s| {
                    s.selected_line == 2 && s.lines[2].contains("> EMPTY/")
                })
                .await;

                send_action(channels, UiAction::Select);
                wait_for_screen(&screen, "empty directory message", |s| {
                    s.lines[0] == "EMPTY" && s.lines[1].contains("No files found")
                })
                .await;
                *LOCATION.lock().await = dir_location("/EMPTY");

                send_action(channels, UiAction::Back);
                wait_for_screen(&screen, "root restored after empty dir back", |s| {
                    s.lines[0] == "SD CARD"
                        && s.selected_line == 2
                        && s.lines[2].contains("> EMPTY/")
                })
                .await;
                *LOCATION.lock().await = root_location();
                let redraws_before = screen.redraw_count();
                LOCATION_CHANGED.signal(());
                wait_for_redraw(&screen, redraws_before).await;
                assert!(screen.rows_joined().contains("README.TXT"));
                assert!(screen.rows_joined().contains("ELITE.D64"));
                assert_eq!(screen.snapshot().selected_line, 2);

                exit_with_home(channels).await;
            },
        )
        .await
    });

    assert_eq!(page, PageState::MainMenu);
}
