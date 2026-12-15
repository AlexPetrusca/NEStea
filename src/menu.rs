// Native macOS menu bar (via muda) + the recently-opened ROM list.
//
// The menu only *reports* what was clicked (`MenuAction`); the emulator decides what to do with it,
// the same way it handles key presses. Check items mirror emulator state and are kept in sync with
// `set_checked` when the same setting is toggled from the keyboard.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{channel, Receiver};
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{AboutMetadata, CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

const MAX_RECENT: usize = 10;
const RECENT_PREFIX: &str = "recent:";

pub enum MenuAction {
    Open,
    OpenRecent(PathBuf),
    ClearRecent,
    Reset,
    Pause,
    FastForward,
    SaveState(u8),
    LoadState(u8),
    UndoSave,
    Mute,
    MutePulseOne,
    MutePulseTwo,
    MuteTriangle,
    MuteNoise,
    MuteDmc,
    FullBass,
    HideBackground,
    HideSprites,
    TurboA,
    TurboB,
    TurboFaster,
    TurboSlower,
    Controls,
}

pub struct AppMenu {
    _menu: Menu,
    events: Receiver<MenuEvent>,
    recent_menu: Submenu,
    recent: Vec<PathBuf>,
    rom_only: Vec<MenuItem>,
    rom_only_menus: Vec<Submenu>,

    pub pause: CheckMenuItem,
    pub fast_forward: CheckMenuItem,
    pub mute: CheckMenuItem,
    pub mute_pulse_one: CheckMenuItem,
    pub mute_pulse_two: CheckMenuItem,
    pub mute_triangle: CheckMenuItem,
    pub mute_noise: CheckMenuItem,
    pub mute_dmc: CheckMenuItem,
    pub full_bass: CheckMenuItem,
    pub hide_background: CheckMenuItem,
    pub hide_sprites: CheckMenuItem,
    pub turbo_a: CheckMenuItem,
    pub turbo_b: CheckMenuItem,
}

fn item(id: &str, text: &str, accel: Option<Accelerator>) -> MenuItem {
    MenuItem::with_id(id, text, true, accel)
}

fn check(id: &str, text: &str, accel: Option<Accelerator>) -> CheckMenuItem {
    CheckMenuItem::with_id(id, text, true, false, accel)
}

fn cmd(key: Code) -> Option<Accelerator> {
    Some(Accelerator::new(Modifiers::META, key))
}

fn key(key: Code) -> Option<Accelerator> {
    Some(Accelerator::new(Modifiers::empty(), key))
}

const DIGITS: [Code; 10] = [Code::Digit0, Code::Digit1, Code::Digit2, Code::Digit3, Code::Digit4,
                            Code::Digit5, Code::Digit6, Code::Digit7, Code::Digit8, Code::Digit9];

/// True while macOS is handling a key press. Menu shortcuts fire from key presses too, but the emulator
/// already reads every key itself (SDL sees all of them), so those menu events are dropped to avoid
/// running the action twice. Clicks still come through.
#[cfg(target_os = "macos")]
fn is_key_press() -> bool {
    use objc2_app_kit::{NSApplication, NSEventType};
    let Some(mtm) = objc2::MainThreadMarker::new() else { return false };
    NSApplication::sharedApplication(mtm).currentEvent().is_some_and(|e| e.r#type() == NSEventType::KeyDown)
}

#[cfg(not(target_os = "macos"))]
fn is_key_press() -> bool {
    false
}

fn slot_name(slot: u8) -> String {
    format!("Slot {}", slot)
}

impl AppMenu {
    /// Builds the menu bar and installs it into the running NSApplication.
    /// Call after SDL has created its window (SDL sets up NSApp), on the main thread.
    pub fn new() -> Self {
        let menu = Menu::new();

        let app_menu = Submenu::new("NEStea", true);
        app_menu.append_items(&[
            &PredefinedMenuItem::about(Some("About NEStea"), Some(AboutMetadata {
                name: Some("NEStea".into()),
                comments: Some("A NES emulator written in Rust.".into()),
                ..Default::default()
            })),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(None),
            &PredefinedMenuItem::hide_others(None),
            &PredefinedMenuItem::show_all(None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::quit(Some("Quit NEStea")),
        ]).unwrap();

        // File
        let recent_menu = Submenu::new("Open Recent", true);
        let reset = item("reset", "Reset", cmd(Code::KeyR));
        let file_menu = Submenu::new("File", true);
        file_menu.append_items(&[
            &item("open", "Open ROM…", cmd(Code::KeyO)),
            &recent_menu,
            &PredefinedMenuItem::separator(),
            &reset,
        ]).unwrap();

        // Emulation
        let pause = check("pause", "Pause", cmd(Code::KeyP));
        let fast_forward = check("fast_forward", "Fast Forward", key(Code::Space));
        let emulation_menu = Submenu::new("Emulation", true);
        emulation_menu.append_items(&[&pause, &fast_forward]).unwrap();

        // States: number keys load, ⌘ + number saves
        let save_menu = Submenu::new("Save State", true);
        let load_menu = Submenu::new("Load State", true);
        for slot in [1, 2, 3, 4, 5, 6, 7, 8, 9, 0] {
            save_menu.append(&item(&format!("save:{}", slot), &slot_name(slot), cmd(DIGITS[slot as usize]))).unwrap();
            load_menu.append(&item(&format!("load:{}", slot), &slot_name(slot), key(DIGITS[slot as usize]))).unwrap();
        }
        let undo_save = item("undo_save", "Undo Last Save Overwrite", key(Code::Backquote));
        let states_menu = Submenu::new("States", true);
        states_menu.append_items(&[&save_menu, &load_menu, &PredefinedMenuItem::separator(), &undo_save]).unwrap();

        // Audio
        let mute = check("mute", "Mute", key(Code::F1));
        let mute_pulse_one = check("mute_pulse_one", "Mute Pulse 1", key(Code::F2));
        let mute_pulse_two = check("mute_pulse_two", "Mute Pulse 2", key(Code::F3));
        let mute_triangle = check("mute_triangle", "Mute Triangle", key(Code::F4));
        let mute_noise = check("mute_noise", "Mute Noise", key(Code::F5));
        let mute_dmc = check("mute_dmc", "Mute DMC", key(Code::F6));
        let full_bass = check("full_bass", "Full Bass", None);
        let audio_menu = Submenu::new("Audio", true);
        audio_menu.append_items(&[
            &mute, &PredefinedMenuItem::separator(),
            &mute_pulse_one, &mute_pulse_two, &mute_triangle, &mute_noise, &mute_dmc,
            &PredefinedMenuItem::separator(), &full_bass,
        ]).unwrap();

        // Video
        let hide_background = check("hide_background", "Hide Background", key(Code::F11));
        let hide_sprites = check("hide_sprites", "Hide Sprites", key(Code::F12));
        let video_menu = Submenu::new("Video", true);
        video_menu.append_items(&[&hide_background, &hide_sprites]).unwrap();

        // Input
        let turbo_a = check("turbo_a", "Turbo A", key(Code::F9));
        let turbo_b = check("turbo_b", "Turbo B", key(Code::F10));
        let input_menu = Submenu::new("Input", true);
        input_menu.append_items(&[
            &turbo_a, &turbo_b, &PredefinedMenuItem::separator(),
            &item("turbo_faster", "Faster Turbo", key(Code::Equal)),
            &item("turbo_slower", "Slower Turbo", key(Code::Minus)),
        ]).unwrap();

        // Help
        let help_menu = Submenu::new("Help", true);
        help_menu.append(&item("controls", "Controls", None)).unwrap();

        menu.append_items(&[
            &app_menu, &file_menu, &emulation_menu, &states_menu,
            &audio_menu, &video_menu, &input_menu, &help_menu,
        ]).unwrap();
        menu.init_for_nsapp();
        help_menu.set_as_help_menu_for_nsapp();

        let (sender, events) = channel();
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if !is_key_press() {
                let _ = sender.send(event);
            }
        })));

        let mut app_menu = AppMenu {
            _menu: menu,
            events,
            recent_menu,
            recent: load_recent(),
            rom_only: vec![reset, undo_save],
            rom_only_menus: vec![save_menu, load_menu],
            pause, fast_forward,
            mute, mute_pulse_one, mute_pulse_two, mute_triangle, mute_noise, mute_dmc, full_bass,
            hide_background, hide_sprites, turbo_a, turbo_b,
        };
        app_menu.rebuild_recent();
        app_menu.set_rom_loaded(false);
        app_menu
    }

    /// Returns the next clicked menu item, if any. Never blocks.
    pub fn poll(&self) -> Option<MenuAction> {
        let event = self.events.try_recv().ok()?;
        let id = event.id.as_ref();
        if let Some(path) = id.strip_prefix(RECENT_PREFIX) {
            return Some(MenuAction::OpenRecent(PathBuf::from(path)));
        }
        if let Some(slot) = id.strip_prefix("save:") {
            return slot.parse().ok().map(MenuAction::SaveState);
        }
        if let Some(slot) = id.strip_prefix("load:") {
            return slot.parse().ok().map(MenuAction::LoadState);
        }
        Some(match id {
            "open" => MenuAction::Open,
            "clear_recent" => MenuAction::ClearRecent,
            "reset" => MenuAction::Reset,
            "pause" => MenuAction::Pause,
            "fast_forward" => MenuAction::FastForward,
            "undo_save" => MenuAction::UndoSave,
            "mute" => MenuAction::Mute,
            "mute_pulse_one" => MenuAction::MutePulseOne,
            "mute_pulse_two" => MenuAction::MutePulseTwo,
            "mute_triangle" => MenuAction::MuteTriangle,
            "mute_noise" => MenuAction::MuteNoise,
            "mute_dmc" => MenuAction::MuteDmc,
            "full_bass" => MenuAction::FullBass,
            "hide_background" => MenuAction::HideBackground,
            "hide_sprites" => MenuAction::HideSprites,
            "turbo_a" => MenuAction::TurboA,
            "turbo_b" => MenuAction::TurboB,
            "turbo_faster" => MenuAction::TurboFaster,
            "turbo_slower" => MenuAction::TurboSlower,
            "controls" => MenuAction::Controls,
            _ => return None,
        })
    }

    /// Items that need a game (reset, save states) are greyed out until a ROM is loaded.
    pub fn set_rom_loaded(&self, loaded: bool) {
        for item in &self.rom_only { item.set_enabled(loaded); }
        for menu in &self.rom_only_menus { menu.set_enabled(loaded); }
    }

    /// Moves `path` to the top of the recent list and saves it.
    pub fn add_recent(&mut self, path: &Path) {
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.recent.retain(|p| p != &path);
        self.recent.insert(0, path);
        self.recent.truncate(MAX_RECENT);
        save_recent(&self.recent);
        self.rebuild_recent();
    }

    pub fn remove_recent(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        save_recent(&self.recent);
        self.rebuild_recent();
    }

    pub fn clear_recent(&mut self) {
        self.recent.clear();
        save_recent(&self.recent);
        self.rebuild_recent();
    }

    fn rebuild_recent(&mut self) {
        while self.recent_menu.remove_at(0).is_some() {}
        for path in &self.recent {
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let id = format!("{}{}", RECENT_PREFIX, path.display());
            self.recent_menu.append(&item(&id, &name, None)).unwrap();
        }
        if !self.recent.is_empty() {
            self.recent_menu.append(&PredefinedMenuItem::separator()).unwrap();
        }
        let clear = item("clear_recent", "Clear Menu", None);
        clear.set_enabled(!self.recent.is_empty());
        self.recent_menu.append(&clear).unwrap();
    }
}

pub const CONTROLS_HELP: &str = "\
Player 1
  D-pad: Arrow keys
  A: Z     B: X
  Start: Enter     Select: Right Shift

Player 2
  D-pad: P (up), ; (down), L (left), ' (right)
  A: A     B: S
  Start: +     Select: -

Emulator
  Space (hold): Fast forward
  1–0: Load state from that slot
  ⌘ + 1–0: Save state to that slot
  ` (backquote): Undo the last save-state overwrite
  F1: Mute all audio
  F2–F6: Mute pulse 1, pulse 2, triangle, noise, DMC
  F9 / F10: Toggle turbo A / turbo B
  = / -: Faster / slower turbo
  F11 / F12: Hide background / sprites
  Esc: Quit

File > Open ROM… (⌘O) loads a .nes file (or a .zip containing one); File > Open Recent lists the last 10.";

// ---------- recent ROM list: one path per line in ~/Library/Application Support/NEStea ----------

fn recent_file() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/NEStea/recent_roms.txt"))
}

fn load_recent() -> Vec<PathBuf> {
    let Some(file) = recent_file() else { return vec![] };
    let Ok(text) = fs::read_to_string(file) else { return vec![] };
    parse_recent(&text)
}

fn save_recent(paths: &[PathBuf]) {
    let Some(file) = recent_file() else { return };
    if let Some(dir) = file.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(file, format_recent(paths));
}

fn parse_recent(text: &str) -> Vec<PathBuf> {
    text.lines().filter(|l| !l.trim().is_empty()).map(PathBuf::from).take(MAX_RECENT).collect()
}

fn format_recent(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| p.display().to_string() + "\n").collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_recent_roundtrip_skips_blank_lines_and_caps_length() {
        let paths: Vec<PathBuf> = (0..12).map(|i| PathBuf::from(format!("/roms/game {}.nes", i))).collect();
        let text = format!("\n{}\n", format_recent(&paths));
        let parsed = parse_recent(&text);
        assert_eq!(parsed.len(), MAX_RECENT);
        assert_eq!(parsed[0], PathBuf::from("/roms/game 0.nes"));
    }
}
