//! Genesoxide core emulation library.
//!
//! Pure Genesis/Mega Drive emulation with no I/O dependencies.
//! Frontends drive the emulator via [`Command`] and poll state via [`CoreQuery`].
//!
//! The crate is `no_std` + `alloc` unless the default `std` feature is on, so
//! the same core runs on the desktop and on microcontrollers such as the
//! ESP32-S3 (see `docs/adr/0014-no-std-core-and-esp32-s3.md`). Tests always
//! link `std`.

#![cfg_attr(not(any(feature = "std", test)), no_std)]

extern crate alloc;

pub mod api;
pub mod bus;
pub mod cartridge;
pub mod cpu;
pub mod io;
mod math;
pub mod open_bus;
mod prelude;
pub mod psg;
pub mod region;
pub mod rewind;
pub mod rom;
pub mod save_state;
pub mod scheduler;
pub mod timing;
pub mod vdp;
pub mod vdp_color;
pub mod vdp_command;
pub mod vdp_dma;
pub mod vdp_interlace;
pub mod vdp_interrupt;
pub mod vdp_layers;
pub mod vdp_pattern;
pub mod vdp_plane;
pub mod vdp_sprite;
pub mod vdp_timing;
pub mod ym2612;
pub mod ym2612_timer;
pub mod z80;
pub mod z80_arbiter;

pub use api::{
    AudioEqKind, AudioEqStage, AudioOutputConfig, AudioOutputProfile, Button, Command, CoreOptions,
    CoreQuery, GenesisCore, GenesisCoreSnapshot, PadType, PortDevice,
};
pub use api::{
    FRAME_HEIGHT, FRAME_PERIOD_NS, FRAME_PERIOD_NS_PAL, FRAME_RGBA_BYTES, FRAME_RGBA_BYTES_MAX,
    FRAME_WIDTH, MAX_FRAME_HEIGHT, MAX_FRAME_HEIGHT_INTERLACED,
};
pub use io::MAX_PLAYERS;
pub use rewind::{
    ArrayDelta, CompressedTimeline, FrameDelta, FrameInput, KeyframePolicy, RewindBuffer,
    RewindConfig, RewindStatus,
};
pub use save_state::{FormatError, SaveStateError};
pub use scheduler::Region;
pub use vdp_color::{NoScanlines, Pixel, Scanline, ScanlineSink};
