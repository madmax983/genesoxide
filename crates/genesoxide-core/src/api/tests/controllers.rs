//! Controller ports through the 68000 bus and the command API.

use super::*;

const DATA1: u32 = 0xA1_0003;
const DATA2: u32 = 0xA1_0005;
const CTRL1: u32 = 0xA1_0009;

fn core_with_devices(devices: &[u8]) -> GenesisCore {
    let mut rom = vec![0u8; 1024];
    rom[0x100..0x110].copy_from_slice(b"SEGA GENESIS    ");
    rom[0x190..0x190 + devices.len()].copy_from_slice(devices);
    let mut core = GenesisCore::new();
    core.execute(Command::LoadRom(rom));
    core
}

/// The low six pins at each step of a 6-button burst on port 1.
fn burst(core: &mut GenesisCore) -> Vec<u8> {
    let mut bus = core_bus_with_master_tick(core, 0);
    bus.write_byte(DATA1, 0x40);
    bus.write_byte(CTRL1, 0x40);
    [0x40, 0, 0x40, 0, 0x40, 0, 0x40, 0]
        .into_iter()
        .map(|th| {
            bus.write_byte(DATA1, th);
            bus.read_byte(DATA1) & 0x3F
        })
        .collect()
}

#[test]
fn pad_type_follows_the_header_unless_chosen() {
    let press_x = Command::PressButton {
        port: 0,
        button: Button::X,
    };
    let three = [0x3F, 0x33, 0x3F, 0x33, 0x3F, 0x33, 0x3F, 0x33];
    let six = [0x3F, 0x33, 0x3F, 0x33, 0x3F, 0x30, 0x3B, 0x3F];

    let mut core = core_with_devices(b"J");
    core.execute(press_x.clone());
    assert_eq!(burst(&mut core), three);

    let mut core = core_with_devices(b"J6");
    core.execute(press_x.clone());
    assert_eq!(burst(&mut core), six);

    let mut core = core_with_devices(b"J");
    core.execute(press_x);
    core.execute(Command::SetPadType {
        port: 0,
        pad_type: Some(PadType::SixButton),
    });
    assert_eq!(burst(&mut core), six);
    // The choice outlives a ROM change; clearing it goes back to the header.
    core.execute(Command::SetPadType {
        port: 0,
        pad_type: None,
    });
    core.execute(Command::PowerCycle);
    assert_eq!(burst(&mut core), three);
}

#[test]
fn chip_answers_on_both_lanes_and_listens_on_the_low_one() {
    let mut core = core_with_devices(b"J");
    let version = core.version_register_byte();
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    assert_eq!(
        bus.read_word(0xA1_0000),
        u16::from_be_bytes([version, version])
    );
    bus.write_byte(CTRL1 - 1, 0x7F);
    assert_eq!(bus.read_byte(CTRL1), 0, "even byte writes are lost");
    bus.write_word(CTRL1 - 1, 0xFF40);
    assert_eq!(bus.read_byte(CTRL1), 0x40);
    assert_eq!(core.read_byte(CTRL1), 0x40);
    core.write_byte_bus(CTRL1, 0x7F);
    core.write_word_bus(DATA1 - 1, 0x0055);
    assert_eq!(core.read_byte(DATA1), 0x55);
}

#[test]
fn players_are_numbered_across_a_multitap() {
    let mut core = core_with_devices(b"J");
    core.execute(Command::ConnectDevice {
        port: 0,
        device: PortDevice::TeamPlayer,
    });
    // Player 5 is now the pad on port 2.
    core.execute(Command::PressButton {
        port: 4,
        button: Button::Up,
    });
    let mut bus = core_bus_with_master_tick(&mut core, 0);
    assert_eq!(bus.read_byte(DATA2) & 0x3F, 0x3E);
    core.execute(Command::ReleaseButton {
        port: 4,
        button: Button::Up,
    });
    core.execute(Command::SetControllerState {
        port: 4,
        buttons: Button::Down.mask(),
    });
    assert_eq!(core.read_byte(DATA2) & 0x3F, 0x3D);
}

#[test]
fn mouse_moves_reach_the_port() {
    let mut core = core_with_devices(b"M");
    core.execute(Command::ConnectDevice {
        port: 1,
        device: PortDevice::Mouse,
    });
    let before = core.snapshot().port2;
    core.execute(Command::MoveMouse {
        port: 1,
        dx: 5,
        dy: -3,
    });
    assert_ne!(core.snapshot().port2, before);
}

#[test]
fn loading_a_state_keeps_what_is_plugged_in() {
    let mut core = core_with_devices(b"J");
    let with_pads = core.save_state().unwrap();
    core.execute(Command::ConnectDevice {
        port: 1,
        device: PortDevice::Mouse,
    });
    core.load_state(&with_pads).unwrap();
    assert_eq!(core.snapshot().port2.device(), PortDevice::Mouse);

    let with_mouse = core.save_state().unwrap();
    core.execute(Command::ConnectDevice {
        port: 0,
        device: PortDevice::FourWayPlay,
    });
    core.load_state(&with_mouse).unwrap();
    let snap = core.snapshot();
    assert_eq!(snap.port1.device(), PortDevice::FourWayPlay);
    assert_eq!(snap.port2.device(), PortDevice::FourWayPlay);
}
