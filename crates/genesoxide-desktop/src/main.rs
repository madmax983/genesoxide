//! Genesoxide desktop frontend.
//!
//! CLI-first Genesis emulator. No GUI chrome, just run the ROM.
//!
//! ```text
//! genesoxide run sonic.bin --scale 3
//! genesoxide info sonic.bin
//! ```
//!
//! Player 1 keys: arrows = D-pad, Z/X/C = A/B/C, A/S/D = X/Y/Z, Left Shift =
//! Mode, Enter = Start. Player 2: I/J/K/L = D-pad, V/B/N = A/B/C, G/H/Y =
//! X/Y/Z, T = Mode, U = Start. Gamepads play as player 1, 2, 3... in the order
//! they are first used. `port1` / `port2` in the config plug in multitaps or
//! the mouse.
//!
//! Other keys: P = pause, F or `.` = step a frame while paused, `,` = step
//! back, hold Backspace = rewind, F5 = save state to the current slot, F7 =
//! load it, F6 = next slot (0-9), Escape = quit.

mod audio;
mod input;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use genesoxide_config::{GenesisConfig, RegionSetting};
use genesoxide_core::rom::{decode_mdx, normalize_dump};
use genesoxide_core::{Command, FRAME_HEIGHT, FRAME_WIDTH, GenesisCore, Region};
use gilrs::{EventType, Gilrs};
use input::{GamepadSeats, MouseMotion, MouseSeat};
use pixels::{Pixels, SurfaceTexture};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{DeviceEvent, DeviceId, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Window, WindowId};

#[derive(Parser)]
#[command(name = "genesoxide", about = "Sega Genesis emulator")]
struct Cli {
    #[command(subcommand)]
    command: CliCommand,
}

#[derive(Subcommand)]
enum CliCommand {
    /// Run a Genesis ROM.
    Run {
        /// Path to ROM file (or config name).
        rom: String,
        /// Window scale factor.
        #[arg(long, default_value = "3")]
        scale: u32,
        /// Config file path.
        #[arg(long, default_value = "genesoxide.toml")]
        config: PathBuf,
    },
    /// Display ROM header information.
    Info {
        /// Path to ROM file.
        rom: PathBuf,
    },
    /// Verify ROM checksum.
    Verify {
        /// Path to ROM file.
        rom: PathBuf,
    },
    /// Run headless and dump audio output to a WAV file.
    DumpAudio {
        /// Path to ROM file.
        rom: PathBuf,
        /// Output WAV file path.
        #[arg(short, long, default_value = "output.wav")]
        output: PathBuf,
        /// Number of frames to run.
        #[arg(short, long, default_value = "600")]
        frames: u32,
        /// Sample rate in Hz.
        #[arg(long, default_value = "44100")]
        sample_rate: u32,
        /// Skip N frames before recording (lets the game boot first).
        #[arg(long, default_value = "0")]
        skip: u32,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        CliCommand::Run { rom, scale, config } => cmd_run(&rom, scale, &config),
        CliCommand::Info { rom } => cmd_info(&rom),
        CliCommand::Verify { rom } => cmd_verify(&rom),
        CliCommand::DumpAudio {
            rom,
            output,
            frames,
            sample_rate,
            skip,
        } => cmd_dump_audio(&rom, &output, frames, sample_rate, skip),
    }
}

/// Returns the core's active framebuffer dimensions as `(width, height)` u32.
const fn frame_dims_u32(core: &GenesisCore) -> (u32, u32) {
    let (w, h) = core.frame_dimensions();
    (w as u32, h as u32)
}

/// How often (in frames) to flush dirty SRAM to disk during play, so a crash
/// or forced kill does not lose recent progress. ~3 seconds at 60 Hz.
const SRAM_FLUSH_INTERVAL: u32 = 180;

/// Derives the `.srm` battery-save path for a ROM. When `saves_dir` is set the
/// file lives there (named after the ROM stem); otherwise it sits next to the
/// ROM with its extension replaced by `.srm`.
fn srm_path_for(rom_path: &Path, saves_dir: Option<&str>) -> PathBuf {
    saves_dir.map_or_else(
        || rom_path.with_extension("srm"),
        |dir| {
            let stem = rom_path
                .file_stem()
                .map_or_default(std::ffi::OsString::from);
            let mut file = stem;
            file.push(".srm");
            Path::new(dir).join(file)
        },
    )
}

/// Derives the `.eep` serial-EEPROM save path for a ROM. Serial EEPROM and
/// battery SRAM are mutually exclusive per cart, but the raw EEPROM dump is a
/// distinct byte image, so it gets its own extension to avoid format ambiguity.
/// Placement mirrors [`srm_path_for`].
fn eep_path_for(rom_path: &Path, saves_dir: Option<&str>) -> PathBuf {
    saves_dir.map_or_else(
        || rom_path.with_extension("eep"),
        |dir| {
            let stem = rom_path
                .file_stem()
                .map_or_default(std::ffi::OsString::from);
            let mut file = stem;
            file.push(".eep");
            Path::new(dir).join(file)
        },
    )
}

/// Number of save-state slots (F6 cycles through `0..STATE_SLOTS`).
const STATE_SLOTS: u8 = 10;

/// Derives the save-state path for `slot` of a ROM: `<stem>.ss<slot>`, next to
/// the ROM or in `saves_dir` when set. Placement mirrors [`srm_path_for`].
fn state_path_for(rom_path: &Path, saves_dir: Option<&str>, slot: u8) -> PathBuf {
    let ext = format!("ss{slot}");
    saves_dir.map_or_else(
        || rom_path.with_extension(&ext),
        |dir| {
            let mut file = rom_path
                .file_stem()
                .map_or_default(std::ffi::OsString::from);
            file.push(".");
            file.push(&ext);
            Path::new(dir).join(file)
        },
    )
}

/// The slot after `slot`, wrapping to 0 after the last.
const fn next_state_slot(slot: u8) -> u8 {
    (slot + 1) % STATE_SLOTS
}

/// Writes the core's save state to `path`. The file is written beside its
/// final name and renamed over it, so a failed write never destroys the slot's
/// previous state.
fn save_state_to(core: &GenesisCore, path: &Path) -> Result<()> {
    let bytes = core.save_state().context("Failed to encode save state")?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, &bytes).with_context(|| format!("Failed to write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("Failed to replace {}", path.display()))?;
    Ok(())
}

/// Loads the save state at `path` into the core. On any error the running
/// game is left as it was.
fn load_state_from(core: &mut GenesisCore, path: &Path) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
    core.load_state(&bytes)
        .with_context(|| format!("Failed to load {}", path.display()))?;
    Ok(())
}

/// Writes the core's SRAM to `srm_path` if it holds data worth persisting.
fn flush_sram(core: &GenesisCore, srm_path: &Path) {
    if !core.sram_worth_saving() {
        return;
    }
    if let Some(parent) = srm_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(e) = fs::write(srm_path, core.sram()) {
        eprintln!("Warning: failed to write SRAM {}: {e}", srm_path.display());
    }
}

/// Writes the core's serial EEPROM to `eep_path` if the cart has one.
fn flush_eeprom(core: &GenesisCore, eep_path: &Path) {
    if !core.eeprom_worth_saving() {
        return;
    }
    if let Some(parent) = eep_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(e) = fs::write(eep_path, core.eeprom_data()) {
        eprintln!(
            "Warning: failed to write EEPROM {}: {e}",
            eep_path.display()
        );
    }
}

/// Reads a ROM file and undoes copier formats. Only the `.mdx` extension tells
/// that format apart.
fn read_rom(path: &Path) -> Result<Vec<u8>> {
    let data = fs::read(path).with_context(|| format!("Failed to read ROM: {}", path.display()))?;
    let is_mdx = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mdx"));
    let data = if is_mdx { decode_mdx(&data) } else { data };
    Ok(normalize_dump(data))
}

fn cmd_run(rom_name: &str, scale: u32, config_path: &Path) -> Result<()> {
    let config = GenesisConfig::load(config_path).unwrap_or_default();
    let rom_path = config.resolve_rom(rom_name);
    let rom_data = read_rom(&rom_path)?;

    let mut core = GenesisCore::new();

    // Apply the configured region override before loading the ROM so the ROM's
    // header-derived region only takes effect in `auto` mode.
    let region_override = match config.desktop.region {
        RegionSetting::Auto => None,
        RegionSetting::Ntsc => Some(Region::Ntsc),
        RegionSetting::Pal => Some(Region::Pal),
    };
    core.execute(Command::SetRegionOverride(region_override));

    core.execute(Command::LoadRom(rom_data));

    // Battery-save persistence: derive the `.srm` path and load any existing
    // save into the cartridge SRAM before the game boots.
    let srm_path = srm_path_for(&rom_path, config.desktop.saves_dir.as_deref());
    if srm_path.exists() {
        match fs::read(&srm_path) {
            Ok(bytes) => {
                core.load_sram(&bytes);
                eprintln!("Loaded SRAM: {}", srm_path.display());
            }
            Err(e) => eprintln!("Warning: failed to read SRAM {}: {e}", srm_path.display()),
        }
    }

    // Serial-EEPROM persistence: derive the `.eep` path and load any existing
    // save into the cartridge EEPROM before the game boots.
    let eep_path = eep_path_for(&rom_path, config.desktop.saves_dir.as_deref());
    if eep_path.exists() {
        match fs::read(&eep_path) {
            Ok(bytes) => {
                core.load_eeprom(&bytes);
                eprintln!("Loaded EEPROM: {}", eep_path.display());
            }
            Err(e) => eprintln!("Warning: failed to read EEPROM {}: {e}", eep_path.display()),
        }
    }

    // Apply the configured rewind settings (mapping the config-crate struct to
    // the core struct).
    core.execute(Command::SetRewindConfig(genesoxide_core::RewindConfig {
        enabled: config.rewind.enabled,
        keyframe_base_interval: config.rewind.keyframe_base_interval,
        max_history_seconds: config.rewind.max_history_seconds,
        delta_spike_threshold: config.rewind.delta_spike_threshold,
    }));

    let mouse = input::connect_devices(&mut core, &config.desktop);

    if let Some(header) = core.rom_header() {
        eprintln!("Loaded: {}", header.title_overseas);
        eprintln!("Region: {}", header.region);
    }

    // Gamepad input via gilrs (optional — keyboard still works without one).
    let gilrs = match Gilrs::new() {
        Ok(g) => Some(g),
        Err(e) => {
            eprintln!("Warning: gamepad support unavailable: {e}");
            None
        }
    };

    let event_loop = EventLoop::new().context("Failed to create event loop")?;
    event_loop.set_control_flow(ControlFlow::Poll);

    let audio = audio::AudioOutput::open();
    if let Some(ref a) = audio {
        core.execute(Command::SetAudioSampleRate(a.sample_rate()));
    } else {
        eprintln!("Warning: no audio output device available");
    }

    // Pace at the effective region's frame period (NTSC ~16.69 ms, PAL ~20.12 ms)
    // and size the surface from the core's active dimensions (224 or 240 lines).
    let frame_duration = Duration::from_nanos(core.frame_period_ns());
    let frame_dims = frame_dims_u32(&core);

    let mut app = App {
        core,
        scale,
        window: None,
        pixels: None,
        audio,
        last_frame_time: None,
        frame_duration,
        frame_dims,
        rewind_held: false,
        paused: false,
        audio_log_counter: 0,
        srm_path,
        eep_path,
        rom_path,
        saves_dir: config.desktop.saves_dir,
        state_slot: 0,
        frames_since_flush: 0,
        gilrs,
        seats: GamepadSeats::default(),
        mouse,
        mouse_motion: MouseMotion::default(),
        last_dims: (FRAME_WIDTH as u32, FRAME_HEIGHT as u32),
    };

    event_loop.run_app(&mut app).context("Event loop error")?;

    // Final save-on-exit flush (covers a clean event-loop return).
    flush_sram(&app.core, &app.srm_path);
    app.core.clear_sram_dirty();
    flush_eeprom(&app.core, &app.eep_path);
    app.core.clear_eeprom_dirty();
    Ok(())
}

struct App {
    core: GenesisCore,
    scale: u32,
    window: Option<Window>,
    pixels: Option<Pixels<'static>>,
    audio: Option<audio::AudioOutput>,
    last_frame_time: Option<Instant>,
    frame_duration: Duration,
    /// Current active framebuffer dimensions `(width, height)`; re-checked each
    /// frame so a V28↔V30 mode switch resizes the pixel surface.
    frame_dims: (u32, u32),
    /// True while Backspace is held (hold-to-rewind).
    rewind_held: bool,
    /// True when emulation is paused (P toggles).
    paused: bool,
    /// Frame counter for periodic audio diagnostics logging.
    audio_log_counter: u32,
    /// Battery-save file path for this ROM.
    srm_path: PathBuf,
    /// Serial-EEPROM save file path for this ROM.
    eep_path: PathBuf,
    /// The running ROM's path, from which save-state slot paths derive.
    rom_path: PathBuf,
    /// Configured directory for save files (`None` = next to the ROM).
    saves_dir: Option<String>,
    /// Save-state slot F5/F7 use (F6 cycles it).
    state_slot: u8,
    /// Frames elapsed since the last periodic SRAM/EEPROM flush.
    frames_since_flush: u32,
    /// Gamepad input context (`None` when unavailable).
    gilrs: Option<Gilrs>,
    /// Which gamepad plays as which player.
    seats: GamepadSeats,
    /// Where the emulated mouse is plugged in, if it is.
    mouse: Option<MouseSeat>,
    /// Host mouse movement not yet reported.
    mouse_motion: MouseMotion,
    /// Last framebuffer dimensions the Pixels buffer was sized to. Used to
    /// detect an H32<->H40 mode switch at a frame boundary and resize the
    /// Pixels texture buffer to match the core's native-width framebuffer.
    last_dims: (u32, u32),
}

impl App {
    /// Path of the current save-state slot.
    fn state_path(&self) -> PathBuf {
        state_path_for(&self.rom_path, self.saves_dir.as_deref(), self.state_slot)
    }

    /// Keeps the host cursor inside the window, hidden, while the game has the
    /// mouse; lets go when the window loses focus.
    fn capture_mouse(&self, capture: bool) {
        let (Some(window), Some(_)) = (&self.window, self.mouse) else {
            return;
        };
        if capture {
            // Platforms support one mode or the other.
            let grabbed = window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined));
            if let Err(e) = grabbed {
                eprintln!("Warning: cannot capture the mouse: {e}");
            }
        } else if let Err(e) = window.set_cursor_grab(CursorGrabMode::None) {
            eprintln!("Warning: cannot release the mouse: {e}");
        }
        window.set_cursor_visible(!capture);
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let (fb_w, fb_h) = self.frame_dims;
        let size = LogicalSize::new(fb_w * self.scale, fb_h * self.scale);

        let attrs = Window::default_attributes()
            .with_title("genesoxide")
            .with_inner_size(size)
            .with_min_inner_size(LogicalSize::new(fb_w, fb_h));

        let window = event_loop
            .create_window(attrs)
            .expect("Failed to create window");

        // Store window first, then create pixels from the stored reference
        self.window = Some(window);
        let window_ref = self.window.as_ref().unwrap();
        let physical = window_ref.inner_size();
        let surface = SurfaceTexture::new(physical.width, physical.height, window_ref);
        let pixels = Pixels::new(fb_w, fb_h, surface).expect("Failed to create pixel buffer");

        // SAFETY: pixels lifetime is tied to self.window which we keep alive
        // for the duration of the App. Window is never moved or dropped while
        // pixels exists.
        self.pixels =
            Some(unsafe { std::mem::transmute::<pixels::Pixels<'_>, pixels::Pixels<'_>>(pixels) });
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                flush_sram(&self.core, &self.srm_path);
                self.core.clear_sram_dirty();
                flush_eeprom(&self.core, &self.eep_path);
                self.core.clear_eeprom_dirty();
                event_loop.exit();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(key) = event.physical_key {
                    let pressed = event.state.is_pressed();
                    if let Some((player, button)) = input::key_to_button(key) {
                        self.core
                            .execute(input::button_command(player, button, pressed));
                        return;
                    }
                    match key {
                        KeyCode::Escape => {
                            flush_sram(&self.core, &self.srm_path);
                            self.core.clear_sram_dirty();
                            flush_eeprom(&self.core, &self.eep_path);
                            self.core.clear_eeprom_dirty();
                            event_loop.exit();
                        }
                        // Backspace: hold-to-rewind.
                        KeyCode::Backspace => {
                            self.rewind_held = pressed;
                        }
                        // P: toggle pause (only on key press).
                        KeyCode::KeyP => {
                            if pressed {
                                self.paused = !self.paused;
                                self.core.execute(if self.paused {
                                    Command::Pause
                                } else {
                                    Command::Resume
                                });
                            }
                        }
                        // '.' or F: single-frame step forward while paused.
                        KeyCode::Period | KeyCode::KeyF => {
                            if pressed && self.paused {
                                // step_frame() is a no-op while the core is
                                // paused, so momentarily resume for one frame.
                                self.core.execute(Command::Resume);
                                self.core.execute(Command::StepFrame);
                                self.core.execute(Command::Pause);
                            }
                        }
                        // F5: save state to the current slot.
                        KeyCode::F5 => {
                            if pressed {
                                let path = self.state_path();
                                match save_state_to(&self.core, &path) {
                                    Ok(()) => eprintln!("Saved state: {}", path.display()),
                                    Err(e) => eprintln!("Warning: {e:#}"),
                                }
                            }
                        }
                        // F7: load state from the current slot.
                        KeyCode::F7 => {
                            if pressed {
                                let path = self.state_path();
                                match load_state_from(&mut self.core, &path) {
                                    Ok(()) => eprintln!("Loaded state: {}", path.display()),
                                    Err(e) => eprintln!("Warning: {e:#}"),
                                }
                            }
                        }
                        // F6: select the next save-state slot.
                        KeyCode::F6 => {
                            if pressed {
                                self.state_slot = next_state_slot(self.state_slot);
                                eprintln!("Save-state slot {}", self.state_slot);
                            }
                        }
                        // ',' : single-frame step backward.
                        KeyCode::Comma if pressed => {
                            self.core.execute(Command::StepBack);
                        }
                        _ => {}
                    }
                }
            }
            WindowEvent::Focused(focused) => self.capture_mouse(focused),
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(seat) = self.mouse
                    && let Some(button) = input::mouse_button_to_genesis(button)
                {
                    self.core.execute(input::button_command(
                        seat.player,
                        button,
                        state.is_pressed(),
                    ));
                }
            }
            WindowEvent::RedrawRequested => {
                if self.rewind_held {
                    self.core.execute(Command::StepBack);
                } else if !self.paused {
                    self.core.execute(Command::StepFrame);
                }

                // Periodically flush dirty battery SRAM so a crash does not
                // discard recent saves.
                self.frames_since_flush = self.frames_since_flush.saturating_add(1);
                if self.frames_since_flush >= SRAM_FLUSH_INTERVAL {
                    if self.core.sram_is_dirty() {
                        flush_sram(&self.core, &self.srm_path);
                        self.core.clear_sram_dirty();
                    }
                    if self.core.eeprom_is_dirty() {
                        flush_eeprom(&self.core, &self.eep_path);
                        self.core.clear_eeprom_dirty();
                    }
                    self.frames_since_flush = 0;
                }

                // Push audio samples to output (rate-matched to the device clock).
                if let Some(audio) = &mut self.audio {
                    let samples = self.core.audio_samples();
                    audio.push_frame(samples);
                    self.core.clear_audio_buffer();

                    // Periodically report audio-path health (~ every 2 seconds).
                    self.audio_log_counter += 1;
                    if self.audio_log_counter >= 120 {
                        self.audio_log_counter = 0;
                        let d = audio.diagnostics();
                        eprintln!(
                            "Audio: fill {}/{} ({:.0}% of target {}) underruns={} dropped={} ratio={:.4}",
                            d.fill,
                            d.capacity,
                            if d.target_fill > 0 {
                                d.fill as f32 / d.target_fill as f32 * 100.0
                            } else {
                                0.0
                            },
                            d.target_fill,
                            d.underruns,
                            d.dropped,
                            d.last_ratio,
                        );
                    }
                }

                // Copy framebuffer to pixel surface. The core framebuffer is
                // native size — width follows the H32/H40 horizontal mode
                // (256/320) and height follows the V28/V30 vertical mode
                // (224/240). Either a width change (H32↔H40) or a height change
                // (V28↔V30) is applied at this frame boundary, so resize the
                // Pixels texture buffer to match before copying. The
                // window/surface physical size is left unchanged; Pixels scales
                // the buffer up to the surface for us. Region (and hence frame
                // pacing) is fixed once at startup via SetRegionOverride, so
                // frame_duration does not change here.
                if let Some(pixels) = &mut self.pixels {
                    let dims = self.core.framebuffer_dimensions();
                    if dims != self.last_dims && pixels.resize_buffer(dims.0, dims.1).is_ok() {
                        self.last_dims = dims;
                    }
                    let fb = self.core.framebuffer_rgba();
                    pixels.frame_mut().copy_from_slice(fb);
                    let _ = pixels.render();
                }

                self.last_frame_time = Some(Instant::now());
            }
            _ => {}
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        let (Some(seat), DeviceEvent::MouseMotion { delta }) = (self.mouse, event) else {
            return;
        };
        let (dx, dy) = self.mouse_motion.add(delta.0, delta.1);
        if (dx, dy) != (0, 0) {
            self.core.execute(Command::MoveMouse {
                port: seat.port,
                dx,
                dy,
            });
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        // Drain gamepad events and feed them to the players holding the pads.
        if let Some(gilrs) = &mut self.gilrs {
            while let Some(event) = gilrs.next_event() {
                let id = usize::from(event.id);
                let (button, pressed) = match event.event {
                    EventType::ButtonPressed(b, _) => (b, true),
                    EventType::ButtonReleased(b, _) => (b, false),
                    EventType::Disconnected => {
                        if let Some(player) = self.seats.unseat(id) {
                            self.core.execute(Command::SetControllerState {
                                port: player,
                                buttons: 0,
                            });
                        }
                        continue;
                    }
                    _ => continue,
                };
                if let Some(button) = input::pad_button_to_genesis(button) {
                    let player = self.seats.player(id);
                    self.core
                        .execute(input::button_command(player, button, pressed));
                }
            }
        }

        if let Some(last) = self.last_frame_time {
            let elapsed = last.elapsed();
            if elapsed < self.frame_duration {
                std::thread::sleep(self.frame_duration.checked_sub(elapsed).unwrap());
            }
        }

        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}

fn cmd_info(rom_path: &Path) -> Result<()> {
    let data = read_rom(rom_path)?;
    let header = genesoxide_core::rom::parse_header(&data).map_err(|e| anyhow::anyhow!("{e}"))?;

    println!("System:    {}", header.system_type);
    println!("Title:     {}", header.title_overseas);
    println!("Domestic:  {}", header.title_domestic);
    println!("Serial:    {}", header.serial);
    println!("Copyright: {}", header.copyright);
    println!("Region:    {}", header.region);
    println!("Devices:   {}", header.devices.trim());
    println!(
        "ROM:       0x{:06X}-0x{:06X} ({:.1} KB)",
        header.rom_start,
        header.rom_end,
        f64::from(header.rom_end - header.rom_start + 1) / 1024.0
    );
    println!("Checksum:  0x{:04X} (header)", header.checksum);

    let computed = genesoxide_core::rom::compute_checksum(&data);
    let valid = header.checksum == computed;
    println!(
        "Computed:  0x{:04X} {}",
        computed,
        if valid { "(OK)" } else { "(MISMATCH)" }
    );

    Ok(())
}

fn cmd_verify(rom_path: &Path) -> Result<()> {
    let data = read_rom(rom_path)?;

    if genesoxide_core::rom::verify_checksum(&data) {
        println!("OK: checksum valid");
        Ok(())
    } else {
        bail!("FAIL: checksum mismatch")
    }
}

fn cmd_dump_audio(
    rom_path: &Path,
    output_path: &Path,
    frames: u32,
    sample_rate: u32,
    skip: u32,
) -> Result<()> {
    let rom_data = read_rom(rom_path)?;

    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom_data));
    core.execute(Command::SetAudioSampleRate(sample_rate));

    if let Some(header) = core.rom_header() {
        eprintln!("Loaded: {}", header.title_overseas);
    }

    // Skip frames (game boot, etc.) — discard audio
    if skip > 0 {
        eprintln!("Skipping {skip} frames...");
        for _ in 0..skip {
            core.execute(Command::StepFrame);
        }
        core.clear_audio_buffer();
    }

    // Collect audio for the requested number of frames
    eprintln!("Recording {frames} frames at {sample_rate} Hz...");
    let mut all_samples: Vec<f32> = Vec::new();
    for frame in 0..frames {
        core.execute(Command::StepFrame);
        all_samples.extend_from_slice(core.audio_samples());
        core.clear_audio_buffer();

        if (frame + 1) % 100 == 0 {
            eprintln!("  frame {}/{frames}", frame + 1);
        }
    }

    let duration_secs = all_samples.len() as f64 / (2.0 * f64::from(sample_rate));
    eprintln!(
        "Captured {} samples ({:.1}s stereo)",
        all_samples.len(),
        duration_secs
    );

    // Write WAV
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(output_path, spec)
        .with_context(|| format!("Failed to create WAV: {}", output_path.display()))?;

    for &sample in &all_samples {
        let clamped = sample.clamp(-1.0, 1.0);
        let i16_val = (clamped * 32767.0) as i16;
        writer.write_sample(i16_val)?;
    }
    writer.finalize()?;

    eprintln!("Wrote {}", output_path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tiny ROM whose reset vector spins on `BRA.S *`, tagged by `fill`.
    fn rom(fill: u8) -> Vec<u8> {
        let mut rom = vec![fill; 0x400];
        rom[0..4].copy_from_slice(&0x00FF_0000u32.to_be_bytes());
        rom[4..8].copy_from_slice(&0x0000_0200u32.to_be_bytes());
        rom[0x200..0x202].copy_from_slice(&[0x60, 0xFE]);
        rom
    }

    fn core_with(fill: u8) -> GenesisCore {
        let mut core = GenesisCore::new();
        core.execute(Command::LoadRom(rom(fill)));
        core
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("genesoxide-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn mdx_and_byte_swapped_files_read_as_the_plain_rom() {
        let mut plain = rom(0x11);
        plain[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
        let dir = scratch_dir("formats");
        fs::create_dir_all(&dir).unwrap();

        let mut mdx = vec![0; 4];
        mdx.extend(plain.iter().map(|b| b ^ 0x40));
        mdx.push(0);
        fs::write(dir.join("game.MDX"), mdx).unwrap();
        assert_eq!(read_rom(&dir.join("game.MDX")).unwrap(), plain);

        let mut swapped = plain.clone();
        for word in swapped.as_chunks_mut::<2>().0 {
            word.swap(0, 1);
        }
        fs::write(dir.join("game.v64"), swapped).unwrap();
        assert_eq!(read_rom(&dir.join("game.v64")).unwrap(), plain);

        assert!(read_rom(&dir.join("missing.bin")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn state_path_sits_next_to_the_rom_by_default() {
        assert_eq!(
            state_path_for(Path::new("roms/sonic.bin"), None, 3),
            PathBuf::from("roms/sonic.ss3")
        );
    }

    #[test]
    fn state_path_uses_saves_dir_when_set() {
        assert_eq!(
            state_path_for(Path::new("roms/sonic.bin"), Some("saves"), 0),
            PathBuf::from("saves/sonic.ss0")
        );
    }

    #[test]
    fn slots_cycle_through_ten_and_wrap() {
        let mut slot = 0;
        for expected in (1..STATE_SLOTS).chain([0]) {
            slot = next_state_slot(slot);
            assert_eq!(slot, expected);
        }
    }

    #[test]
    fn save_then_load_round_trips_through_a_file() {
        let dir = scratch_dir("roundtrip");
        let path = dir.join("nested").join("game.ss0");
        let mut core = core_with(0);
        for _ in 0..3 {
            core.execute(Command::StepFrame);
        }
        save_state_to(&core, &path).expect("saves");
        assert!(
            !path.with_extension("tmp").exists(),
            "temp file renamed away"
        );
        let saved = core.snapshot();

        for _ in 0..5 {
            core.execute(Command::StepFrame);
        }
        load_state_from(&mut core, &path).expect("loads");
        assert_eq!(core.snapshot(), saved);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_foreign_state_reports_an_error_and_keeps_the_game() {
        let dir = scratch_dir("foreign");
        let path = dir.join("other.ss0");
        save_state_to(&core_with(0xAA), &path).expect("saves");

        let mut core = core_with(0);
        let before = core.snapshot();
        let err = load_state_from(&mut core, &path).expect_err("foreign ROM");
        assert!(format!("{err:#}").contains("ROM"), "{err:#}");
        assert!(load_state_from(&mut core, &dir.join("absent.ss1")).is_err());
        assert_eq!(core.snapshot(), before);
        let _ = fs::remove_dir_all(&dir);
    }
}
