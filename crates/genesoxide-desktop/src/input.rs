//! Host input: which key, gamepad or mouse button drives which player.

use genesoxide_config::{DesktopConfig, PortSetting};
use genesoxide_core::{Button, Command, GenesisCore, MAX_PLAYERS, PadType, PortDevice};
use gilrs::Button as PadButton;
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

/// The player and button a key stands for.
pub const fn key_to_button(key: KeyCode) -> Option<(u8, Button)> {
    Some(match key {
        KeyCode::ArrowUp => (0, Button::Up),
        KeyCode::ArrowDown => (0, Button::Down),
        KeyCode::ArrowLeft => (0, Button::Left),
        KeyCode::ArrowRight => (0, Button::Right),
        KeyCode::KeyZ => (0, Button::A),
        KeyCode::KeyX => (0, Button::B),
        KeyCode::KeyC => (0, Button::C),
        // The row above Z/X/C.
        KeyCode::KeyA => (0, Button::X),
        KeyCode::KeyS => (0, Button::Y),
        KeyCode::KeyD => (0, Button::Z),
        KeyCode::ShiftLeft => (0, Button::Mode),
        KeyCode::Enter => (0, Button::Start),

        KeyCode::KeyI => (1, Button::Up),
        KeyCode::KeyK => (1, Button::Down),
        KeyCode::KeyJ => (1, Button::Left),
        KeyCode::KeyL => (1, Button::Right),
        KeyCode::KeyV => (1, Button::A),
        KeyCode::KeyB => (1, Button::B),
        KeyCode::KeyN => (1, Button::C),
        KeyCode::KeyG => (1, Button::X),
        KeyCode::KeyH => (1, Button::Y),
        KeyCode::KeyY => (1, Button::Z),
        KeyCode::KeyT => (1, Button::Mode),
        KeyCode::KeyU => (1, Button::Start),
        _ => return None,
    })
}

/// Maps a gilrs gamepad button to a Genesis controller button.
///
/// Face buttons South/East/West/North and the two shoulders map to the six
/// Genesis face buttons A/B/C/X/Y/Z; Start→Start, Select→Mode, and the D-pad to
/// directions. Returns `None` for buttons with no Genesis equivalent.
pub const fn pad_button_to_genesis(button: PadButton) -> Option<Button> {
    Some(match button {
        PadButton::South => Button::A,
        PadButton::East => Button::B,
        PadButton::West => Button::C,
        PadButton::North => Button::X,
        PadButton::LeftTrigger | PadButton::LeftTrigger2 => Button::Y,
        PadButton::RightTrigger | PadButton::RightTrigger2 => Button::Z,
        PadButton::Start => Button::Start,
        PadButton::Select | PadButton::Mode => Button::Mode,
        PadButton::DPadUp => Button::Up,
        PadButton::DPadDown => Button::Down,
        PadButton::DPadLeft => Button::Left,
        PadButton::DPadRight => Button::Right,
        _ => return None,
    })
}

/// The Mega Mouse button a host mouse button presses.
pub const fn mouse_button_to_genesis(button: MouseButton) -> Option<Button> {
    Some(match button {
        MouseButton::Left => Button::B,
        MouseButton::Right => Button::C,
        MouseButton::Middle => Button::A,
        MouseButton::Back | MouseButton::Forward => Button::Start,
        MouseButton::Other(_) => return None,
    })
}

/// Command that presses or releases `button` for `player`.
pub const fn button_command(player: u8, button: Button, pressed: bool) -> Command {
    if pressed {
        Command::PressButton {
            port: player,
            button,
        }
    } else {
        Command::ReleaseButton {
            port: player,
            button,
        }
    }
}

const fn port_device(setting: PortSetting) -> PortDevice {
    match setting {
        PortSetting::None => PortDevice::None,
        PortSetting::Pad => PortDevice::Pad,
        PortSetting::TeamPlayer => PortDevice::TeamPlayer,
        PortSetting::FourWayPlay => PortDevice::FourWayPlay,
        PortSetting::Mouse => PortDevice::Mouse,
    }
}

/// The port the mouse is on and the player number its buttons use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseSeat {
    pub port: u8,
    pub player: u8,
}

/// Plugs the configured devices in. Returns where the mouse is, if any.
pub fn connect_devices(core: &mut GenesisCore, config: &DesktopConfig) -> Option<MouseSeat> {
    let devices = if [config.port1, config.port2].contains(&PortSetting::FourWayPlay) {
        // One device, two plugs.
        [PortDevice::FourWayPlay; 2]
    } else {
        [port_device(config.port1), port_device(config.port2)]
    };
    for (port, device) in (0u8..).zip(devices) {
        core.execute(Command::ConnectDevice { port, device });
    }

    let on_port1 = devices[0].players();
    for player in 0..MAX_PLAYERS {
        let six_button = if player < on_port1 {
            config.pad1_six_button
        } else {
            config.pad2_six_button
        };
        core.execute(Command::SetPadType {
            port: player,
            pad_type: six_button.map(|six| {
                if six {
                    PadType::SixButton
                } else {
                    PadType::ThreeButton
                }
            }),
        });
    }

    match devices {
        [PortDevice::Mouse, _] => Some(MouseSeat { port: 0, player: 0 }),
        [_, PortDevice::Mouse] => Some(MouseSeat {
            port: 1,
            player: on_port1,
        }),
        _ => None,
    }
}

/// Which gamepad each player holds: the first one connected plays as player 1.
#[derive(Debug, Default)]
pub struct GamepadSeats {
    seats: Vec<Option<usize>>,
}

impl GamepadSeats {
    /// The player holding gamepad `id`, seating it at the first free place if
    /// it is new.
    pub fn player(&mut self, id: usize) -> u8 {
        let seat = self
            .seats
            .iter()
            .position(|s| *s == Some(id))
            .or_else(|| self.seats.iter().position(Option::is_none))
            .unwrap_or_else(|| {
                self.seats.push(None);
                self.seats.len() - 1
            });
        self.seats[seat] = Some(id);
        // Players past the last pad are ignored by the core.
        u8::try_from(seat).unwrap_or(u8::MAX)
    }

    /// Frees the place of an unplugged gamepad and returns whose it was.
    pub fn unseat(&mut self, id: usize) -> Option<u8> {
        let seat = self.seats.iter().position(|s| *s == Some(id))?;
        self.seats[seat] = None;
        u8::try_from(seat).ok()
    }
}

/// Turns fractional host mouse movement into whole steps, keeping the rest.
#[derive(Debug, Default)]
pub struct MouseMotion {
    rest: (f64, f64),
}

impl MouseMotion {
    /// Adds a movement and returns the whole steps to report.
    pub fn add(&mut self, dx: f64, dy: f64) -> (i32, i32) {
        let x = self.rest.0 + dx;
        let y = self.rest.1 + dy;
        self.rest = (x.fract(), y.fract());
        (x as i32, y as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_keyboard_players_reach_all_twelve_buttons() {
        let keys = [
            KeyCode::ArrowUp,
            KeyCode::ArrowDown,
            KeyCode::ArrowLeft,
            KeyCode::ArrowRight,
            KeyCode::KeyZ,
            KeyCode::KeyX,
            KeyCode::KeyC,
            KeyCode::KeyA,
            KeyCode::KeyS,
            KeyCode::KeyD,
            KeyCode::ShiftLeft,
            KeyCode::Enter,
            KeyCode::KeyI,
            KeyCode::KeyK,
            KeyCode::KeyJ,
            KeyCode::KeyL,
            KeyCode::KeyV,
            KeyCode::KeyB,
            KeyCode::KeyN,
            KeyCode::KeyG,
            KeyCode::KeyH,
            KeyCode::KeyY,
            KeyCode::KeyT,
            KeyCode::KeyU,
        ];
        let mut held = [0u16; 2];
        for key in keys {
            let (player, button) = key_to_button(key).unwrap();
            held[usize::from(player)] |= button.mask();
        }
        assert_eq!(held, [0xFFF; 2]);
        // Emulator control keys stay free.
        for key in [KeyCode::KeyP, KeyCode::KeyF, KeyCode::Period, KeyCode::F5] {
            assert_eq!(key_to_button(key), None);
        }
    }

    #[test]
    fn gamepads_take_the_first_free_place() {
        let mut seats = GamepadSeats::default();
        assert_eq!(seats.player(7), 0);
        assert_eq!(seats.player(3), 1);
        assert_eq!(seats.player(7), 0);
        assert_eq!(seats.unseat(7), Some(0));
        assert_eq!(seats.unseat(7), None);
        assert_eq!(seats.player(9), 0);
        assert_eq!(seats.player(3), 1);
    }

    #[test]
    fn slow_mouse_movement_adds_up() {
        let mut motion = MouseMotion::default();
        assert_eq!(motion.add(0.6, -0.6), (0, 0));
        assert_eq!(motion.add(0.6, -0.6), (1, -1));
        assert_eq!(motion.add(3.0, 0.0), (3, 0));
    }

    #[test]
    fn ports_follow_the_config() {
        let mut core = GenesisCore::new();
        let mut config = DesktopConfig::default();
        assert_eq!(connect_devices(&mut core, &config), None);
        assert_eq!(core.snapshot().port1.device(), PortDevice::Pad);

        config.port1 = PortSetting::TeamPlayer;
        config.port2 = PortSetting::Mouse;
        assert_eq!(
            connect_devices(&mut core, &config),
            Some(MouseSeat { port: 1, player: 4 })
        );
        assert_eq!(core.snapshot().port1.device(), PortDevice::TeamPlayer);

        // Either port may name the 4-Way Play; it takes both.
        config.port1 = PortSetting::Pad;
        config.port2 = PortSetting::FourWayPlay;
        assert_eq!(connect_devices(&mut core, &config), None);
        assert_eq!(core.snapshot().port1.device(), PortDevice::FourWayPlay);
        assert_eq!(core.snapshot().port2.device(), PortDevice::FourWayPlay);

        config.port1 = PortSetting::Mouse;
        config.port2 = PortSetting::None;
        assert_eq!(
            connect_devices(&mut core, &config),
            Some(MouseSeat { port: 0, player: 0 })
        );
        assert_eq!(core.snapshot().port2.device(), PortDevice::None);
    }

    #[test]
    fn host_buttons_map_to_the_mega_mouse() {
        assert_eq!(mouse_button_to_genesis(MouseButton::Left), Some(Button::B));
        assert_eq!(mouse_button_to_genesis(MouseButton::Right), Some(Button::C));
        assert_eq!(
            mouse_button_to_genesis(MouseButton::Middle),
            Some(Button::A)
        );
        assert_eq!(mouse_button_to_genesis(MouseButton::Other(9)), None);
    }
}
