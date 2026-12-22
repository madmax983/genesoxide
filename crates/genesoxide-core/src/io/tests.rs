use super::*;
use proptest::prelude::*;

/// Data, control and serial registers by number.
const DATA1: u8 = 1;
const DATA2: u8 = 2;
const CTRL1: u8 = 4;
const CTRL2: u8 = 5;

fn io_with(port1: PortDevice, port2: PortDevice) -> Controllers {
    let mut io = Controllers::new();
    io.connect(0, port1);
    io.connect(1, port2);
    io
}

fn read(io: &mut Controllers, reg: u8) -> u8 {
    io.read_register(reg, 0xA0)
}

/// The console's usual set-up: TH an output, high.
fn drive_th_high(io: &mut Controllers) {
    io.write_register(DATA1, 0x40);
    io.write_register(CTRL1, 0x40);
}

/// Reads port 1 at each TH level in turn.
fn poll(io: &mut Controllers, levels: &[u8]) -> Vec<u8> {
    levels
        .iter()
        .map(|&th| {
            io.write_register(DATA1, th);
            read(io, DATA1)
        })
        .collect()
}

#[test]
fn button_masks_are_twelve_distinct_bits() {
    use Button as B;
    let all = [
        B::Up,
        B::Down,
        B::Left,
        B::Right,
        B::A,
        B::B,
        B::C,
        B::Start,
        B::X,
        B::Y,
        B::Z,
        B::Mode,
    ];
    let mask = all.iter().fold(0, |m, b| {
        assert_eq!(m & b.mask(), 0);
        m | b.mask()
    });
    assert_eq!(mask, 0xFFF);
}

#[test]
fn three_button_pad_has_two_groups() {
    let mut io = Controllers::new();
    io.set_pad_type(0, false, PadType::ThreeButton);
    drive_th_high(&mut io);
    for (button, high, low) in [
        (Button::Up, 0x7E, 0x32),
        (Button::Down, 0x7D, 0x31),
        (Button::Left, 0x7B, 0x33),
        (Button::Right, 0x77, 0x33),
        (Button::B, 0x6F, 0x33),
        (Button::C, 0x5F, 0x33),
        (Button::A, 0x7F, 0x23),
        (Button::Start, 0x7F, 0x13),
        (Button::Mode, 0x7F, 0x33),
    ] {
        io.set_buttons(0, false, button.mask());
        for _ in 0..4 {
            assert_eq!(poll(&mut io, &[0x40, 0]), [high, low], "{button:?}");
        }
    }
}

#[test]
fn six_button_burst_shows_every_group_in_order() {
    let mut io = Controllers::new();
    for b in [Button::X, Button::Z, Button::A, Button::Up] {
        io.set_button(0, false, b, true);
    }
    drive_th_high(&mut io);
    let burst = [0x40, 0, 0x40, 0, 0x40, 0, 0x40, 0, 0x40, 0];
    let expected = [
        0x7E, 0x22, 0x7E, 0x22, 0x7E, 0x20, // signature: directions all low
        0x7A, // Mode X Y Z = 1010
        0x2F, 0x7E, 0x22,
    ];
    assert_eq!(poll(&mut io, &burst), expected);
    // Without a pause the extras do not come round again...
    assert_eq!(poll(&mut io, &burst)[..8], [0x7E, 0x22].repeat(4));
    // ...after 1.5 ms they do.
    io.write_register(DATA1, 0x40);
    io.advance(SIX_BUTTON_TIMEOUT_CYCLES);
    assert_eq!(poll(&mut io, &burst), expected);
}

#[test]
fn timers_run_on_without_a_sync() {
    let mut io = Controllers::new();
    drive_th_high(&mut io);
    poll(&mut io, &[0, 0x40, 0, 0x40, 0]);
    assert_eq!(read(&mut io, DATA1), 0x30);
    io.advance(SIX_BUTTON_TIMEOUT_CYCLES);
    assert_eq!(read(&mut io, DATA1), 0x33);
    io.sync();
    assert_eq!(read(&mut io, DATA1), 0x33);
}

#[test]
fn released_th_rises_after_the_pull_up_delay() {
    let mut io = Controllers::new();
    io.set_button(0, false, Button::B, true);
    drive_th_high(&mut io);
    io.write_register(DATA1, 0);
    assert_eq!(read(&mut io, DATA1), 0x33);
    io.write_register(CTRL1, 0);
    assert_eq!(read(&mut io, DATA1) & 0x3F, 0x33, "still the low group");
    io.advance(TH_RELEASE_LATENCY_CYCLES);
    assert_eq!(read(&mut io, DATA1) & 0x3F, 0x2F);
}

#[test]
fn driven_lines_read_back_the_register() {
    let mut io = Controllers::new();
    io.write_register(CTRL1, 0x7F);
    io.write_register(DATA1, 0x95);
    assert_eq!(read(&mut io, DATA1), 0x95);
    assert_eq!(read(&mut io, CTRL1), 0x7F);
}

#[test]
fn registers_power_on_and_hold_their_values() {
    let mut io = Controllers::new();
    let all = |io: &mut Controllers| (0..16).map(|r| read(io, r)).collect::<Vec<_>>();
    let power_on = [
        0xA0, 0x7F, 0x7F, 0x7F, 0, 0, 0, 0xFF, 0, 0, 0xFF, 0, 0, 0xFB, 0, 0,
    ];
    assert_eq!(all(&mut io), power_on);
    for reg in 0..16 {
        io.write_register(reg, 0x5D);
    }
    assert_eq!(
        all(&mut io)[7..],
        [0x5D, 0, 0x58, 0x5D, 0, 0x58, 0x5D, 0, 0x58],
        "status bits are read-only, receive registers empty"
    );
    assert_eq!(read(&mut io, 6), 0x5D);
    io.power_cycle();
    assert_eq!(all(&mut io), power_on);
}

#[test]
fn an_empty_port_reads_high() {
    let mut io = io_with(PortDevice::None, PortDevice::Pad);
    drive_th_high(&mut io);
    assert_eq!(poll(&mut io, &[0x40, 0]), [0x7F, 0x3F]);
    // Player 1 is the pad on port 2.
    io.set_button(0, false, Button::Up, true);
    assert_eq!(read(&mut io, DATA2), 0x7E);
}

/// One Team Player report, as Sega's library reads it: TH low, then TR edges.
fn team_player_report(io: &mut Controllers, data: u8, ctrl: u8, nibbles: usize) -> Vec<u8> {
    io.write_register(ctrl, 0x60);
    io.write_register(data, 0x60);
    let mut out = vec![read(io, data) & 0x0F];
    io.write_register(data, 0x20);
    out.push(read(io, data) & 0x0F);
    let mut tr = 0x20;
    for _ in 2..nibbles {
        tr ^= 0x20;
        io.write_register(data, tr);
        let pins = read(io, data);
        assert_eq!((pins >> 4) & 1, tr >> 5, "TL acknowledges TR");
        out.push(pins & 0x0F);
    }
    out
}

#[test]
fn team_player_sends_pad_types_then_buttons() {
    for (port, data, ctrl) in [(0, DATA1, CTRL1), (1, DATA2, CTRL2)] {
        let mut io = Controllers::new();
        io.connect(port, PortDevice::TeamPlayer);
        let first = port;
        for (i, pad_type) in [
            PadType::ThreeButton,
            PadType::SixButton,
            PadType::ThreeButton,
            PadType::ThreeButton,
        ]
        .into_iter()
        .enumerate()
        {
            io.set_pad_type(first + i as u8, false, pad_type);
        }
        io.set_buttons(first, false, Button::Right.mask());
        io.set_buttons(first + 1, false, Button::X.mask() | Button::Start.mask());
        io.set_buttons(first + 3, false, Button::B.mask());
        assert_eq!(
            team_player_report(&mut io, data, ctrl, 17),
            [
                0x3, 0xF, 0x0, 0x0, // header
                0, 1, 0, 0, // pad types
                0x7, 0xF, // pad 1
                0xF, 0x7, 0xB, // pad 2 with its extras
                0xF, 0xF, // pad 3
                0xF, 0xE, // pad 4
            ]
        );
        assert_eq!(io.player_count(false), 5);
    }
}

#[test]
fn four_way_play_switches_pads_through_port_2() {
    let mut io = Controllers::new();
    io.connect(1, PortDevice::FourWayPlay);
    assert_eq!(io.player_count(false), 4);
    for (player, button) in [Button::Up, Button::Down, Button::Left, Button::Right]
        .into_iter()
        .enumerate()
    {
        io.set_button(player as u8, false, button, true);
    }
    drive_th_high(&mut io);
    io.write_register(CTRL2, 0x7F);
    // TH high selects the identification pattern.
    io.write_register(DATA2, 0x7C);
    assert_eq!(read(&mut io, DATA1) & 0x03, 0);
    for (pad, expected) in [0x7E, 0x7D, 0x7B, 0x77].into_iter().enumerate() {
        io.write_register(DATA2, (pad as u8) << 4 | 0x0C);
        assert_eq!(read(&mut io, DATA1), expected, "pad {pad}");
    }
    // With Up or Down high the selection holds.
    io.write_register(DATA2, 0x0F);
    assert_eq!(read(&mut io, DATA1), 0x77);
}

#[test]
fn connecting_replaces_both_halves_of_a_four_way_play() {
    let mut io = io_with(PortDevice::FourWayPlay, PortDevice::FourWayPlay);
    io.connect(1, PortDevice::Mouse);
    assert_eq!(io.port1.device(), PortDevice::Pad);
    assert_eq!(io.port2.device(), PortDevice::Mouse);
    io.connect(2, PortDevice::None);
    assert_eq!(io.port2.device(), PortDevice::Mouse, "no such port");
}

/// One mouse report: nibbles after TH goes low, waiting for each acknowledge.
fn mouse_report(io: &mut Controllers) -> Vec<u8> {
    io.write_register(DATA1, 0x60);
    io.write_register(CTRL1, 0x60);
    io.write_register(DATA1, 0x20);
    let mut out = vec![read(io, DATA1) & 0x0F];
    let mut tr = 0x20;
    for _ in 0..8 {
        tr ^= 0x20;
        io.write_register(DATA1, tr);
        // The acknowledge line first shows the mouse is busy.
        assert_ne!((read(io, DATA1) >> 4) & 1, tr >> 5);
        let pins = (0..4)
            .map(|_| read(io, DATA1))
            .find(|pins| (pins >> 4) & 1 == tr >> 5)
            .expect("the mouse acknowledges");
        out.push(pins & 0x0F);
    }
    io.write_register(DATA1, 0x60);
    out
}

#[test]
fn mouse_reports_signs_buttons_and_movement() {
    let mut io = io_with(PortDevice::Mouse, PortDevice::Pad);
    io.set_button(0, false, Button::B, true);
    // Right 0x25, up 3 (screen y is down-positive).
    io.move_mouse(0, 0x20, -1);
    io.move_mouse(0, 5, -2);
    assert_eq!(
        mouse_report(&mut io),
        [0xB, 0xF, 0xF, 0b00, 0b0001, 0x2, 0x5, 0x0, 0x3]
    );
    // Reported movement is gone; negative values are two's complement.
    io.move_mouse(0, -1, 0x10);
    assert_eq!(
        mouse_report(&mut io),
        [0xB, 0xF, 0xF, 0b11, 0b0001, 0xF, 0xF, 0xF, 0x0]
    );
    io.move_mouse(0, 1000, 0);
    assert_eq!(mouse_report(&mut io)[5..], [0xF, 0xF, 0x0, 0x0]);
}

#[test]
fn moving_a_port_without_a_mouse_does_nothing() {
    let mut io = Controllers::new();
    let before = io.clone();
    io.move_mouse(0, 1, 1);
    io.move_mouse(2, 1, 1);
    assert_eq!(io, before);
}

#[test]
fn jcart_pads_share_th_and_come_after_the_ports() {
    let mut io = Controllers::new();
    assert_eq!(io.player_count(true), 4);
    io.set_button(2, true, Button::Up, true);
    io.set_button(3, true, Button::A, true);
    io.set_button(3, false, Button::Down, true); // no J-Cart: no such player
    io.write_jcart(true);
    assert_eq!(io.jcart_word(), 0x3F7E);
    io.write_jcart(false);
    assert_eq!(io.jcart_word(), 0x2332);
    assert_eq!(io.buttons(3, true), Button::A.mask());
    assert_eq!(io.buttons(3, false), 0);
    io.set_pad_type(2, true, PadType::ThreeButton);
    assert_eq!(io.pad_type(2, true), Some(PadType::ThreeButton));
    assert_eq!(io.pad_type(2, false), None);
    // Held buttons and pad types survive a power cycle.
    io.power_cycle();
    assert_eq!(io.pad_type(2, true), Some(PadType::ThreeButton));
    assert_eq!(io.jcart_word() & 0x7F, 0x7E);
}

#[test]
fn a_port_saved_before_multitaps_still_loads() {
    let old = r#"{"buttons":16,"th_state":false,"th_count":1,"ctrl":64,
        "pad_type":"SixButton","cycles_since_th_write":7}"#;
    let port: ControllerPort = serde_json::from_str(old).unwrap();
    assert_eq!(port.buttons(), Button::A.mask());
    assert_eq!(port.device(), PortDevice::Pad);
    assert_eq!(port.regs.ctrl, 0x40);
}

proptest! {
    /// Each bit of a data read comes from the register or the device.
    #[test]
    fn read_lines_takes_each_bit_from_one_side(data: u8, ctrl: u8, device: u8) {
        let value = read_lines(data, ctrl, device);
        for bit in 0..8 {
            let source = if bit == 7 || (ctrl >> bit) & 1 == 1 { data } else { device };
            prop_assert_eq!((value >> bit) & 1, (source >> bit) & 1);
        }
    }

    /// Whatever a game does to the ports, reading them never panics, driven
    /// lines read back and a save round-trips.
    #[test]
    fn any_register_traffic_is_survivable(
        devices in proptest::array::uniform2(0u8..5),
        ops in proptest::collection::vec((0u8..18, any::<u8>()), 0..200),
    ) {
        let device = |i| [
            PortDevice::None,
            PortDevice::Pad,
            PortDevice::TeamPlayer,
            PortDevice::FourWayPlay,
            PortDevice::Mouse,
        ][usize::from(i)];
        let mut io = io_with(device(devices[0]), device(devices[1]));
        for (op, value) in ops {
            match op {
                16 => io.advance(u32::from(value) * 100),
                17 => io.move_mouse(value & 1, i32::from(value) - 128, i32::from(value)),
                reg => io.write_register(reg, value),
            }
            for (data, ctrl) in [(DATA1, CTRL1), (DATA2, CTRL2)] {
                let driven = io.peek_register(ctrl, 0) | 0x80;
                let latch = if data == DATA1 { io.port1.regs.data } else { io.port2.regs.data };
                prop_assert_eq!(read(&mut io, data) & driven, latch & driven);
            }
        }
        for port in [&io.port1, &io.port2] {
            let json = serde_json::to_string(port).unwrap();
            prop_assert_eq!(&serde_json::from_str::<ControllerPort>(&json).unwrap(), port);
        }
    }
}
