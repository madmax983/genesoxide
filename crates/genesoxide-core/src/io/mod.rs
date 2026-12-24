//! Controller I/O chip (`0xA10000..=0xA1001F`) and the devices on its ports.
//!
//! The chip has three identical ports: controller 1, controller 2 and the rear
//! EXT port. Each has a data register, a direction register (bit set = the
//! console drives that line) and serial registers. [`Controllers`] owns the
//! registers and the connected devices; both CPUs' buses reach it through
//! [`Controllers::read_register`] / [`Controllers::write_register`].
//!
//! Players are numbered in the order their pads are connected: the pads on
//! port 1, then port 2, then a J-Cart's two sockets.

mod mouse;
mod pad;
mod tap;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

pub use mouse::Mouse;
pub use pad::Pad;
pub use pad::{
    PadType, Phase, SIX_BUTTON_TIMEOUT_CYCLES, TH_COUNT_MAX, TH_RELEASE_LATENCY_CYCLES, count_rise,
    phase,
};
pub use tap::{FourWaySelect, TeamPlayer};

/// Genesis controller buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Up,
    Down,
    Left,
    Right,
    A,
    B,
    C,
    Start,
    // 6-button extensions
    X,
    Y,
    Z,
    Mode,
}

impl Button {
    /// This button's bit in a `SetControllerState` mask.
    #[must_use]
    pub const fn mask(self) -> u16 {
        match self {
            Self::Up => 1 << 0,
            Self::Down => 1 << 1,
            Self::Left => 1 << 2,
            Self::Right => 1 << 3,
            Self::A => 1 << 4,
            Self::B => 1 << 5,
            Self::C => 1 << 6,
            Self::Start => 1 << 7,
            Self::X => 1 << 8,
            Self::Y => 1 << 9,
            Self::Z => 1 << 10,
            Self::Mode => 1 << 11,
        }
    }
}

/// What is plugged into a controller port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PortDevice {
    /// Nothing; every line reads high.
    None,
    /// One control pad.
    #[default]
    Pad,
    /// Sega Team Player (or a compatible multitap) with four pads.
    TeamPlayer,
    /// EA 4-Way Play. It occupies both ports and connects four pads.
    FourWayPlay,
    /// Sega Mega Mouse.
    Mouse,
}

impl PortDevice {
    /// Pads (or mice) the device connects. The 4-Way Play counts once although
    /// it fills both ports.
    #[must_use]
    pub const fn players(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Pad | Self::Mouse => 1,
            Self::TeamPlayer | Self::FourWayPlay => 4,
        }
    }
}

/// What a data-register read returns: bit 7 and every line the console drives
/// come from the register itself, the others from the device.
///
/// Proved in `verus/controller_io.rs`.
#[must_use]
pub const fn read_lines(data: u8, ctrl: u8, device: u8) -> u8 {
    let driven = ctrl | 0x80;
    (data & driven) | (device & !driven)
}

/// Pins of a port with nothing plugged in.
const UNCONNECTED: u8 = 0x7F;
/// Pins the 4-Way Play shows on port 1 while no pad is selected.
const FOUR_WAY_ID: u8 = 0x7C;

/// A port's registers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PortRegisters {
    /// Direction register.
    ctrl: u8,
    /// Last value written to the data register.
    #[serde(default)]
    data: u8,
    /// Serial transmit register. Serial transfers are not emulated, the
    /// registers only hold their value.
    #[serde(default = "tx_reset")]
    tx: u8,
    /// Serial mode register.
    #[serde(default)]
    serial_mode: u8,
}

/// Power-on value of the controller ports' transmit registers.
const fn tx_reset() -> u8 {
    0xFF
}

/// Power-on value of the EXT port's transmit register.
const EXT_TX_RESET: u8 = 0xFB;

impl PortRegisters {
    const fn new(tx: u8) -> Self {
        Self {
            ctrl: 0,
            data: 0,
            tx,
            serial_mode: 0,
        }
    }
}

/// One controller port: its registers and the device plugged into it.
///
/// The flattened fields keep the layout save states had when a port was always
/// a single pad.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControllerPort {
    #[serde(flatten)]
    pad: Pad,
    #[serde(flatten)]
    regs: PortRegisters,
    #[serde(default)]
    device: PortDevice,
    /// Pads 2-4 of a multitap; `pad` is the first.
    #[serde(default)]
    tap_pads: [Pad; 3],
    #[serde(default)]
    team_player: TeamPlayer,
    #[serde(default)]
    mouse: Mouse,
}

impl Default for ControllerPort {
    fn default() -> Self {
        Self {
            pad: Pad::default(),
            regs: PortRegisters::new(tx_reset()),
            device: PortDevice::default(),
            tap_pads: Default::default(),
            team_player: TeamPlayer::default(),
            mouse: Mouse::default(),
        }
    }
}

impl ControllerPort {
    /// The connected device.
    #[must_use]
    pub const fn device(&self) -> PortDevice {
        self.device
    }

    /// Held buttons of the port's first pad (or of the mouse).
    #[must_use]
    pub const fn buttons(&self) -> u16 {
        self.pad.buttons
    }

    const fn pad_at(&self, index: usize) -> &Pad {
        if index == 0 {
            &self.pad
        } else {
            &self.tap_pads[index - 1]
        }
    }

    const fn pad_at_mut(&mut self, index: usize) -> &mut Pad {
        if index == 0 {
            &mut self.pad
        } else {
            &mut self.tap_pads[index - 1]
        }
    }

    /// Returns the port and its device to their power-on state. Held buttons,
    /// pad types and the device itself stay.
    fn power_cycle(&mut self) {
        self.regs = PortRegisters::new(tx_reset());
        self.team_player = TeamPlayer::default();
        self.mouse = Mouse::default();
        for i in 0..4 {
            self.pad_at_mut(i).power_cycle();
        }
    }
}

/// Controller state the two ports share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedIo {
    /// The rear EXT port. Nothing connects to it.
    ext: PortRegisters,
    four_way: FourWaySelect,
    /// The two pads plugged into a J-Cart.
    jcart_pads: [Pad; 2],
    /// 68000 cycles not yet applied to the pads' timers. Advancing eight pads
    /// after every instruction would cost far more than this sum.
    elapsed: u32,
}

impl Default for SharedIo {
    fn default() -> Self {
        Self {
            ext: PortRegisters::new(EXT_TX_RESET),
            four_way: FourWaySelect::default(),
            jcart_pads: Default::default(),
            elapsed: 0,
        }
    }
}

/// Which pad a player holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Socket {
    Port1(usize),
    Port2(usize),
    JCart(usize),
}

/// The I/O chip with everything plugged into it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Controllers {
    /// Controller port 1.
    pub port1: ControllerPort,
    /// Controller port 2.
    pub port2: ControllerPort,
    /// State the ports share.
    pub shared: SharedIo,
}

/// Most pads that can be connected at once: two Team Players and a J-Cart.
pub const MAX_PLAYERS: u8 = 10;

impl Controllers {
    /// Two pads, no buttons held.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the chip and the devices to their power-on state. What is
    /// plugged in and what is held stays.
    pub fn power_cycle(&mut self) {
        self.port1.power_cycle();
        self.port2.power_cycle();
        let mut shared = SharedIo::default();
        core::mem::swap(&mut shared.jcart_pads, &mut self.shared.jcart_pads);
        for pad in &mut shared.jcart_pads {
            pad.power_cycle();
        }
        self.shared = shared;
    }

    /// Plugs `device` into a port (0 or 1; others are ignored). The 4-Way Play
    /// takes both ports, so plugging it in fills them and replacing it on one
    /// port leaves an ordinary pad on the other.
    pub fn connect(&mut self, port: u8, device: PortDevice) {
        if port > 1 {
            return;
        }
        if device == PortDevice::FourWayPlay {
            self.port1.device = device;
            self.port2.device = device;
        } else {
            for p in [&mut self.port1, &mut self.port2] {
                if p.device == PortDevice::FourWayPlay {
                    p.device = PortDevice::Pad;
                }
            }
            let target = if port == 0 {
                &mut self.port1
            } else {
                &mut self.port2
            };
            target.device = device;
        }
        self.shared.four_way = FourWaySelect::default();
        for p in [&mut self.port1, &mut self.port2] {
            p.team_player = TeamPlayer::default();
            p.mouse = Mouse::default();
        }
    }

    /// The pad `player` (0-based) holds, or `None` if no pad is connected for
    /// that player.
    fn socket(&self, player: u8, jcart: bool) -> Option<Socket> {
        let mut index = usize::from(player);
        let on_port1 = usize::from(self.port1.device.players());
        if index < on_port1 {
            return Some(Socket::Port1(index));
        }
        index -= on_port1;
        let on_port2 = match self.port2.device {
            PortDevice::FourWayPlay => 0, // All four are on port 1.
            device => usize::from(device.players()),
        };
        if index < on_port2 {
            return Some(Socket::Port2(index));
        }
        index -= on_port2;
        (jcart && index < 2).then_some(Socket::JCart(index))
    }

    fn pad_mut(&mut self, player: u8, jcart: bool) -> Option<&mut Pad> {
        Some(match self.socket(player, jcart)? {
            Socket::Port1(i) => self.port1.pad_at_mut(i),
            Socket::Port2(i) => self.port2.pad_at_mut(i),
            Socket::JCart(i) => &mut self.shared.jcart_pads[i],
        })
    }

    /// Number of players with a pad (or mouse) connected.
    #[must_use]
    pub fn player_count(&self, jcart: bool) -> u8 {
        (0..MAX_PLAYERS)
            .take_while(|&p| self.socket(p, jcart).is_some())
            .count() as u8
    }

    /// Replaces the set of buttons `player` holds.
    pub fn set_buttons(&mut self, player: u8, jcart: bool, mask: u16) {
        if let Some(pad) = self.pad_mut(player, jcart) {
            pad.buttons = mask;
        }
    }

    /// Presses or releases one of `player`'s buttons.
    pub fn set_button(&mut self, player: u8, jcart: bool, button: Button, down: bool) {
        if let Some(pad) = self.pad_mut(player, jcart) {
            if down {
                pad.buttons |= button.mask();
            } else {
                pad.buttons &= !button.mask();
            }
        }
    }

    /// Buttons `player` holds, or 0 without a pad.
    #[must_use]
    pub fn buttons(&self, player: u8, jcart: bool) -> u16 {
        match self.socket(player, jcart) {
            Some(Socket::Port1(i)) => self.port1.pad_at(i).buttons,
            Some(Socket::Port2(i)) => self.port2.pad_at(i).buttons,
            Some(Socket::JCart(i)) => self.shared.jcart_pads[i].buttons,
            None => 0,
        }
    }

    /// Sets the type of `player`'s pad.
    pub fn set_pad_type(&mut self, player: u8, jcart: bool, pad_type: PadType) {
        if let Some(pad) = self.pad_mut(player, jcart) {
            pad.pad_type = pad_type;
        }
    }

    /// Type of `player`'s pad.
    #[must_use]
    pub fn pad_type(&self, player: u8, jcart: bool) -> Option<PadType> {
        Some(match self.socket(player, jcart)? {
            Socket::Port1(i) => self.port1.pad_at(i).pad_type,
            Socket::Port2(i) => self.port2.pad_at(i).pad_type,
            Socket::JCart(i) => self.shared.jcart_pads[i].pad_type,
        })
    }

    /// Moves the mouse on `port`, in screen directions (right and down
    /// positive). Ignored unless a mouse is connected there.
    pub fn move_mouse(&mut self, port: u8, dx: i32, dy: i32) {
        let target = match port {
            0 => &mut self.port1,
            1 => &mut self.port2,
            _ => return,
        };
        if target.device == PortDevice::Mouse {
            target.mouse.add_movement(dx, dy.saturating_neg());
        }
    }

    /// Lets `cycles` 68000 cycles pass.
    #[inline]
    pub const fn advance(&mut self, cycles: u32) {
        self.shared.elapsed = self.shared.elapsed.saturating_add(cycles);
    }

    /// Applies the elapsed cycles to every pad's timers. Called before a pad
    /// changes state and at each frame end.
    pub fn sync(&mut self) {
        let cycles = core::mem::take(&mut self.shared.elapsed);
        for port in [&mut self.port1, &mut self.port2] {
            for i in 0..4 {
                port.pad_at_mut(i).advance(cycles);
            }
        }
        for pad in &mut self.shared.jcart_pads {
            pad.advance(cycles);
        }
    }

    /// The pins of a controller port as its device drives them.
    fn device_pins(&self, port: &ControllerPort, first: bool) -> u8 {
        let elapsed = self.shared.elapsed;
        match port.device {
            PortDevice::None => UNCONNECTED,
            PortDevice::Pad => port.pad.pins(elapsed),
            PortDevice::TeamPlayer => port
                .team_player
                .pins(core::array::from_fn(|i| port.pad_at(i))),
            PortDevice::FourWayPlay => {
                if first {
                    self.shared
                        .four_way
                        .pad()
                        .map_or(FOUR_WAY_ID, |i| port.pad_at(i).pins(elapsed))
                } else {
                    UNCONNECTED
                }
            }
            PortDevice::Mouse => port.mouse.pins(port.pad.start_a_c_b()),
        }
    }

    /// Reads I/O register `reg` (0-15, the address divided by two) without
    /// side effects. `version` is the value of the version register.
    #[must_use]
    pub fn peek_register(&self, reg: u8, version: u8) -> u8 {
        let data = |regs: &PortRegisters, pins| read_lines(regs.data, regs.ctrl, pins);
        match reg {
            0x0 => version,
            0x1 => data(&self.port1.regs, self.device_pins(&self.port1, true)),
            0x2 => data(&self.port2.regs, self.device_pins(&self.port2, false)),
            0x3 => data(&self.shared.ext, UNCONNECTED),
            0x4 => self.port1.regs.ctrl,
            0x5 => self.port2.regs.ctrl,
            0x6 => self.shared.ext.ctrl,
            0x7 => self.port1.regs.tx,
            0x9 => self.port1.regs.serial_mode,
            0xA => self.port2.regs.tx,
            0xC => self.port2.regs.serial_mode,
            0xD => self.shared.ext.tx,
            0xF => self.shared.ext.serial_mode,
            // Receive registers: nothing is ever received.
            _ => 0,
        }
    }

    /// Reads I/O register `reg` as a CPU does.
    pub fn read_register(&mut self, reg: u8, version: u8) -> u8 {
        let value = self.peek_register(reg, version);
        match reg {
            0x1 => self.port1.mouse.after_read(),
            0x2 => self.port2.mouse.after_read(),
            _ => {}
        }
        value
    }

    /// Writes I/O register `reg`.
    pub fn write_register(&mut self, reg: u8, value: u8) {
        match reg {
            0x1 => {
                self.port1.regs.data = value;
                self.drive_port1();
            }
            0x2 => {
                self.port2.regs.data = value;
                self.drive_port2();
            }
            0x3 => self.shared.ext.data = value,
            // Changing a line's direction changes its level too.
            0x4 => {
                if self.port1.regs.ctrl != value {
                    self.port1.regs.ctrl = value;
                    self.drive_port1();
                }
            }
            0x5 => {
                if self.port2.regs.ctrl != value {
                    self.port2.regs.ctrl = value;
                    self.drive_port2();
                }
            }
            0x6 => self.shared.ext.ctrl = value,
            0x7 => self.port1.regs.tx = value,
            // Bits 0-2 are status flags, read-only.
            0x9 => self.port1.regs.serial_mode = value & 0xF8,
            0xA => self.port2.regs.tx = value,
            0xC => self.port2.regs.serial_mode = value & 0xF8,
            0xD => self.shared.ext.tx = value,
            0xF => self.shared.ext.serial_mode = value & 0xF8,
            _ => {}
        }
    }

    /// Passes port 1's line levels to its device.
    fn drive_port1(&mut self) {
        self.sync();
        let selected = self.shared.four_way.driven_pad();
        let port = &mut self.port1;
        let (data, ctrl) = (port.regs.data, port.regs.ctrl);
        match port.device {
            PortDevice::None => {}
            PortDevice::Pad => port.pad.write(data, ctrl),
            PortDevice::TeamPlayer => port.team_player.write(data, ctrl),
            PortDevice::FourWayPlay => port.pad_at_mut(selected).write(data, ctrl),
            PortDevice::Mouse => port.mouse.write(data, ctrl),
        }
    }

    /// Passes port 2's line levels to its device.
    fn drive_port2(&mut self) {
        self.sync();
        let port = &mut self.port2;
        let (data, ctrl) = (port.regs.data, port.regs.ctrl);
        match port.device {
            PortDevice::None => {}
            PortDevice::Pad => port.pad.write(data, ctrl),
            PortDevice::TeamPlayer => port.team_player.write(data, ctrl),
            PortDevice::FourWayPlay => self.shared.four_way.write(data, ctrl),
            PortDevice::Mouse => port.mouse.write(data, ctrl),
        }
    }

    /// The word a J-Cart returns in its read window: its first pad in the low
    /// byte (with TH in bit 6) and its second in the high byte, whose bit 6 is
    /// wired low (Micro Machines 2 checks it).
    #[must_use]
    pub const fn jcart_word(&self) -> u16 {
        let [first, second] = &self.shared.jcart_pads;
        let elapsed = self.shared.elapsed;
        u16::from_be_bytes([second.pins(elapsed) & 0x3F, first.pins(elapsed)])
    }

    /// Drives the TH line both J-Cart pads share.
    pub fn write_jcart(&mut self, th: bool) {
        self.sync();
        for pad in &mut self.shared.jcart_pads {
            pad.drive_th(th);
        }
    }
}
