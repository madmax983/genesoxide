//! Reproducible emulation workloads for profiling and benchmarks.
//!
//! The profiler (`genesoxide-profile`, driven by `cargo xtask profile`) and the
//! criterion benches run the same workloads, so a hotspot found under
//! callgrind can be timed with criterion and the fix measured both ways.
//!
//! The synthetic ROMs are built with [`RomBuilder`] and are original code:
//!
//! * [`Workload::Blank`]: a zero-filled ROM (the 68000 runs `ori.b #0,d0`
//!   forever). Lower bound: frame bookkeeping, idle VDP lines, audio mixing.
//! * [`Workload::Midline`]: rewrites the backdrop register in a tight loop, so
//!   every active line takes the VDP's mid-line span path.
//! * [`Workload::Scene`]: a game-like frame. H40, both scroll planes full of
//!   tiles with mixed palettes, priorities and flips, 80 sprites of mixed sizes
//!   DMA'd from work RAM every V-blank, scrolling, a 68000 main loop doing
//!   read-modify-write and `mulu` work, and a Z80 sound driver keying all six
//!   FM channels and the PSG. The closest thing to a commercial game that can
//!   live in the repository.
//! * [`Workload::Rom`]: any ROM file (the BCD verifier, the 240p Test Suite,
//!   or a cartridge dump on a developer's machine).

use std::path::{Path, PathBuf};

use genesoxide_core::{Command, GenesisCore, RewindConfig};

use crate::rom_builder::{RomBuilder, VINT_VECTOR, vblank_dma_handler};

/// One profiling / benchmark workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Workload {
    /// Zero-filled 1 KB ROM.
    Blank,
    /// Backdrop rewritten mid-line on every active line.
    Midline,
    /// Game-like scene: planes, 80 sprites, DMA, scrolling, FM + PSG music.
    Scene,
    /// A ROM file read from disk.
    Rom(PathBuf),
}

impl Workload {
    /// The built-in synthetic workloads, in report order.
    pub const SYNTHETIC: [Self; 3] = [Self::Blank, Self::Midline, Self::Scene];

    /// Parses a workload name: `blank`, `midline`, `scene`, or a path to a ROM.
    #[must_use]
    pub fn parse(name: &str) -> Self {
        match name {
            "blank" => Self::Blank,
            "midline" => Self::Midline,
            "scene" => Self::Scene,
            path => Self::Rom(PathBuf::from(path)),
        }
    }

    /// A short name for file names and reports (a ROM uses its file stem).
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Self::Blank => "blank".into(),
            Self::Midline => "midline".into(),
            Self::Scene => "scene".into(),
            Self::Rom(path) => path
                .file_stem()
                .map_or_else(|| "rom".into(), |s| s.to_string_lossy().into_owned()),
        }
    }

    /// The ROM image.
    ///
    /// # Errors
    ///
    /// Returns the I/O error if a [`Workload::Rom`] file cannot be read.
    pub fn rom(&self) -> std::io::Result<Vec<u8>> {
        Ok(match self {
            Self::Blank => vec![0; 1024],
            Self::Midline => midline_rom(),
            Self::Scene => scene_rom(),
            Self::Rom(path) => std::fs::read(path)?,
        })
    }

    /// A core with this workload loaded, rewind off (the device configuration),
    /// stepped `warmup` frames so boot code is behind it.
    ///
    /// # Errors
    ///
    /// Returns the I/O error if a [`Workload::Rom`] file cannot be read.
    pub fn boot(&self, warmup: u32) -> std::io::Result<GenesisCore> {
        let mut core = GenesisCore::new();
        core.execute(Command::SetRewindConfig(RewindConfig {
            enabled: false,
            ..RewindConfig::default()
        }));
        core.execute(Command::LoadRom(self.rom()?));
        for _ in 0..warmup {
            core.execute(Command::StepFrame);
        }
        Ok(core)
    }
}

/// The ROMs named by the test-ROM environment variables that exist on disk
/// (`GENESOXIDE_BCD_VERIFIER_ROM`, `GENESOXIDE_240P_ROM`).
#[must_use]
pub fn env_roms() -> Vec<Workload> {
    ["GENESOXIDE_BCD_VERIFIER_ROM", "GENESOXIDE_240P_ROM"]
        .iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .filter(|path| Path::new(path).is_file())
        .map(Workload::Rom)
        .collect()
}

/// The `midline_backdrop_split` scene: an endless loop writing VDP reg 0x07.
fn midline_rom() -> Vec<u8> {
    let mut b = RomBuilder::new();
    b.set_register(0x00, 0x04)
        .set_register(0x01, 0x40)
        .set_register(0x07, 0x00)
        .set_register(0x0C, 0x81)
        .set_register(0x0F, 0x02);
    b.write_cram(
        0,
        &[
            0x000E, 0x00E0, 0x0E00, 0x00EE, 0x0E0E, 0x0EE0, 0x0EEE, 0x0080,
        ],
    );
    b.emit(&[
        0x303C, 0x8700, // move.w #$8700,d0
        0x3080, // loop: move.w d0,(a0)
        0x5240, // addq.w #1,d0
        0x0240, 0x8707, // andi.w #$8707,d0
        0x60F6, // bra.s loop
    ]);
    b.finish()
}

/// Work-RAM address of the sprite table the V-blank handler DMAs to VRAM.
const SPRITE_RAM: u32 = 0x00FF_8000;
/// Sprites in the scene (the H40 maximum).
const SPRITES: u16 = 80;
/// VRAM layout of the scene.
const PLANE_A: u16 = 0xC000;
const SPRITE_TABLE: u16 = 0xD800;
const HSCROLL_TABLE: u16 = 0xFC00;

/// Builds [`Workload::Scene`].
#[must_use]
pub fn scene_rom() -> Vec<u8> {
    let mut b = RomBuilder::new();
    b.mask_all_interrupts();
    load_z80_driver(&mut b, &z80_driver());

    // H40, display + V-int + DMA, plane A 0xC000, window 0xB000, plane B
    // 0xE000, sprites 0xD800, H-scroll 0xFC00, 64x32 planes, full-screen scroll.
    for (reg, value) in [
        (0x00, 0x04),
        (0x01, 0x74),
        (0x02, 0x30),
        (0x03, 0x2C),
        (0x04, 0x07),
        (0x05, 0x6C),
        (0x07, 0x00),
        (0x0A, 0xFF),
        (0x0B, 0x00),
        (0x0C, 0x81),
        (0x0D, 0x3F),
        (0x0F, 0x02),
        (0x10, 0x01),
        (0x11, 0x00),
        (0x12, 0x00),
    ] {
        b.set_register(reg, value);
    }

    // Four palettes of 16 distinct colours.
    let cram: Vec<u16> = (0u16..64)
        .map(|i| ((i & 7) << 1) | (((i >> 3) & 7) << 5) | (((i ^ (i >> 3)) & 7) << 9))
        .collect();
    b.write_cram(0, &cram);

    // Tiles 1..=15: diagonal stripes, every colour index used.
    for tile in 1u16..16 {
        let mut rows = [[0u8; 8]; 8];
        for (y, row) in rows.iter_mut().enumerate() {
            for (x, px) in row.iter_mut().enumerate() {
                *px = ((x + y + tile as usize) % 16) as u8;
            }
        }
        b.write_tile(tile, &rows);
    }

    // Fill 0xC000..0xF000 (plane A, window, sprite table, plane B) with
    // nametable entries cycling through tiles 0-15, palettes, priority and
    // flips. The sprite table is rebuilt by DMA every V-blank.
    b.set_vram_addr(PLANE_A);
    b.emit(&[
        0x323C, 0x0001, // move.w #1,d1
        0x343C, 0x17FF, // move.w #6143,d2
        0x3281, // loop: move.w d1,(a1)
        0x0641, 0x2803, // addi.w #$2803,d1
        0x0241, 0xF80F, // andi.w #$F80F,d1
        0x51CA, 0xFFF4, // dbra d2,loop
    ]);

    // Sprite table in work RAM: mixed sizes, palettes, priorities, linked.
    for i in 0..SPRITES {
        let base = SPRITE_RAM + u32::from(i) * 8;
        let y = 128 + (i * 37) % 240;
        let size = ((i % 4) << 10) | (((i / 4) % 4) << 8);
        let link = if i + 1 == SPRITES { 0 } else { i + 1 };
        let attr = ((i & 1) << 15) | ((i % 4) << 13) | (1 + i % 15);
        let x = 128 + (i * 53) % 320;
        for (offset, word) in [(0, y), (2, size | link), (4, attr), (6, x)] {
            let addr = base + offset;
            b.emit(&[0x33FC, word, (addr >> 16) as u16, addr as u16]);
        }
    }

    b.set_handler(VINT_VECTOR, &scene_vblank_handler());
    b.lower_interrupt_mask();

    // Main loop: move every sprite right by one pixel (read-modify-write in
    // work RAM) with a multiply per sprite, forever.
    b.emit(&[
        0x45F9,
        0x00FF,
        0x8006, // outer: lea $FF8006,a2
        0x363C,
        SPRITES - 1, // move.w #79,d3
        0x3012,      // inner: move.w (a2),d0
        0x5240,      // addq.w #1,d0
        0x0240,
        0x01FF, // andi.w #$1FF,d0
        0x3480, // move.w d0,(a2)
        0x504A, // addq.w #8,a2
        0xC0FC,
        0x0003, // mulu.w #3,d0
        0x51CB,
        0xFFEE, // dbra d3,inner
        0x60E0, // bra.s outer
    ]);
    b.finish()
}

/// V-blank: DMA the sprite table, then scroll both planes (H and V) by a frame
/// counter kept in d4. Uses only d4/d5 (the main loop never touches them).
fn scene_vblank_handler() -> Vec<u16> {
    let mut words = vblank_dma_handler(SPRITE_TABLE, SPRITE_RAM, SPRITES * 4);
    let rte = words.pop();
    debug_assert_eq!(rte, Some(0x4E73));
    let hscroll_hi = 0x4000 | (HSCROLL_TABLE & 0x3FFF);
    let hscroll_lo = HSCROLL_TABLE >> 14;
    words.extend_from_slice(&[
        0x5244, // addq.w #1,d4
        0x30BC, hscroll_hi, 0x30BC, hscroll_lo, // VRAM write 0xFC00
        0x3284,     // move.w d4,(a1)       plane A H-scroll
        0x3A04,     // move.w d4,d5
        0xE24D,     // lsr.w #1,d5
        0x3285,     // move.w d5,(a1)       plane B H-scroll
        0x30BC, 0x4000, 0x30BC, 0x0010, // VSRAM write 0
        0x3285, // move.w d5,(a1)       plane A V-scroll
        0x3284, // move.w d4,(a1)       plane B V-scroll
        0x4E73, // rte
    ]);
    words
}

/// `ld a,reg ; ld (port),a ; ld a,value ; ld (port+1),a` for YM2612 part 0/1.
fn ym_write(code: &mut Vec<u8>, part: u8, reg: u8, value: u8) {
    let port = 0x4000 + u16::from(part) * 2;
    let [lo, hi] = port.to_le_bytes();
    code.extend_from_slice(&[0x3E, reg, 0x32, lo, hi, 0x3E, value, 0x32, lo + 1, hi]);
}

/// The Z80 sound driver of [`Workload::Scene`].
///
/// It voices all six FM channels (algorithm 7, so every operator is audible),
/// keys them on, then loops about once per frame, changing channel 1's pitch,
/// re-keying it and retuning PSG tone 0.
#[must_use]
pub fn z80_driver() -> Vec<u8> {
    let mut code = vec![
        0xF3, // di
        0x31, 0x00, 0x20, // ld sp,$2000
    ];
    for part in 0..2u8 {
        for ch in 0..3u8 {
            for op in 0..4u8 {
                let slot = ch + op * 4;
                ym_write(&mut code, part, 0x30 + slot, 0x71); // DT/MUL
                ym_write(&mut code, part, 0x40 + slot, 0x20); // TL
                ym_write(&mut code, part, 0x50 + slot, 0x1F); // AR
                ym_write(&mut code, part, 0x60 + slot, 0x05); // D1R
                ym_write(&mut code, part, 0x70 + slot, 0x02); // D2R
                ym_write(&mut code, part, 0x80 + slot, 0x1F); // SL/RR
            }
            ym_write(&mut code, part, 0xB0 + ch, 0x3F); // FB 7, ALG 7
            ym_write(&mut code, part, 0xB4 + ch, 0xC0); // L+R
            ym_write(&mut code, part, 0xA4 + ch, 0x22 + ch); // block/fnum hi
            ym_write(&mut code, part, 0xA0 + ch, 0x69 + 16 * ch); // fnum lo
        }
    }
    for ch in [0u8, 1, 2, 4, 5, 6] {
        ym_write(&mut code, 0, 0x28, 0xF0 | ch); // key on
    }
    // PSG: tone 0 at full volume.
    code.extend_from_slice(&[0x3E, 0x90, 0x32, 0x11, 0x7F]);

    let main_loop = code.len() as u16;
    code.extend_from_slice(&[0x3E, 0xA0, 0x32, 0x00, 0x40]); // ld a,$A0 ; ld ($4000),a
    code.extend_from_slice(&[0x7B, 0x32, 0x01, 0x40]); // ld a,e ; ld ($4001),a
    code.push(0x1C); // inc e
    ym_write(&mut code, 0, 0x28, 0x00); // key off ch 1
    ym_write(&mut code, 0, 0x28, 0xF0); // key on ch 1
    code.extend_from_slice(&[
        0x7B, 0xE6, 0x0F, 0xF6, 0x80, // ld a,e ; and $0F ; or $80
        0x32, 0x11, 0x7F, // ld ($7F11),a       PSG tone 0 low bits
        0x16, 0x10, // ld d,16
        0x06, 0x00, // delay: ld b,0
        0x10, 0xFE, // djnz $
        0x15, // dec d
        0x20, 0xF9, // jr nz,delay
    ]);
    let [lo, hi] = main_loop.to_le_bytes();
    code.extend_from_slice(&[0xC3, lo, hi]); // jp main_loop
    code
}

/// Copies `driver` into Z80 RAM with the bus held, then resets the Z80 and
/// lets it run. Clobbers d0.
fn load_z80_driver(b: &mut RomBuilder, driver: &[u8]) {
    b.emit(&[
        0x33FC, 0x0100, 0x00A1, 0x1100, // move.w #$100,$A11100   BUSREQ
        0x33FC, 0x0100, 0x00A1, 0x1200, // move.w #$100,$A11200   reset off
        0x3039, 0x00A1, 0x1100, // wait: move.w $A11100,d0
        0x0240, 0x0100, // andi.w #$100,d0
        0x66F4, // bne.s wait
    ]);
    for (addr, &byte) in driver.iter().enumerate() {
        b.emit(&[0x13FC, u16::from(byte), 0x00A0, addr as u16]); // move.b #b,$A0xxxx
    }
    b.emit(&[
        0x33FC, 0x0000, 0x00A1, 0x1200, // reset on
        0x33FC, 0x0000, 0x00A1, 0x1100, // release the bus
        0x33FC, 0x0100, 0x00A1, 0x1200, // reset off: the Z80 starts at 0
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for w in Workload::SYNTHETIC {
            assert_eq!(Workload::parse(&w.name()), w);
        }
        let rom = Workload::parse("roms/sonic.bin");
        assert_eq!(rom, Workload::Rom(PathBuf::from("roms/sonic.bin")));
        assert_eq!(rom.name(), "sonic");
    }

    #[test]
    fn missing_rom_is_an_error() {
        assert!(Workload::parse("/nonexistent/x.bin").boot(0).is_err());
    }

    #[test]
    fn scene_draws_sprites_planes_and_plays_fm() {
        let mut core = Workload::Scene.boot(30).expect("synthetic");
        let fb = core.framebuffer_rgba().to_vec();
        let colours: std::collections::HashSet<&[u8; 4]> = fb.as_chunks::<4>().0.iter().collect();
        assert!(
            colours.len() > 16,
            "only {} colours on screen",
            colours.len()
        );
        core.execute(Command::StepFrame);
        let peak = core
            .audio_samples()
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.01, "the Z80 driver should be making sound: {peak}");
        // The scene scrolls, so consecutive frames differ.
        assert_ne!(fb, core.framebuffer_rgba());
    }

    #[test]
    fn midline_rom_matches_the_golden_scene_layout() {
        let rom = midline_rom();
        assert_eq!(&rom[4..8], &[0, 0, 2, 0]);
        let mut core = Workload::Midline.boot(4).expect("synthetic");
        core.execute(Command::StepFrame);
        assert_eq!(core.framebuffer_rgba().len() % 4, 0);
    }
}
