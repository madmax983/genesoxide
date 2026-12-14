//! Cartridge backup RAM (SRAM / battery save): the byte buffer mapped over
//! the cartridge ROM window, its byte-lane layout, and the 0xA130F1 enable
//! register. The 68000 bus in `api.rs` routes accesses here.
//!
//! `verus/cart_sram.rs` mirrors the enable/allocate/read/write logic and
//! proves that an enabled SRAM is always backed, so lazy allocation never
//! changes what a read returns.

use serde::{Deserialize, Serialize};

use crate::prelude::*;
use crate::rom::{RomHeader, SramLayout};

/// Cartridge backup RAM (SRAM / battery save) state.
///
/// The SRAM window overlaps the cartridge-ROM address region (typically
/// 0x200000-0x20FFFF). Reads/writes in `[start, end]` are routed here when
/// `enabled`; otherwise the underlying ROM is seen. `enabled` is toggled by the
/// SSF SRAM-enable register at 0xA130F1 (bit 0). A header that declares
/// battery-backed SRAM leaves this permanently enabled by default; for ROMs
/// with no header descriptor a default 32KB window stays disabled until the
/// first write into the standard 0x200000 window (mirroring Genesis Plus GX's
/// header-less fallback), at which point it enables itself.
///
/// Invariant (proved in `verus/cart_sram.rs`): an enabled SRAM always has its
/// buffer. The header-less buffer is allocated only when the game enables or
/// writes the window, or the host loads a save, so carts without SRAM never
/// spend the 32KB (ADR 0017), and every read sees the zeros it would have seen
/// had the buffer been there from power-on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CartSram {
    /// Backing bytes. Length is the number of addressable SRAM bytes.
    pub data: Vec<u8>,
    /// Whether SRAM is currently mapped over the ROM window.
    pub enabled: bool,
    /// True if the ROM header declared battery-backed SRAM.
    pub has_battery: bool,
    /// True if the header declared an SRAM descriptor (vs. header-less default).
    pub header_declared: bool,
    /// True once a header-less default buffer has actually been written.
    pub touched: bool,
    /// SRAM window start address (68000 space).
    pub start: u32,
    /// SRAM window end address (68000 space).
    pub end: u32,
    /// Byte-lane layout (Both / `EvenOnly` / `OddOnly`).
    pub layout: SramLayout,
    /// Set on every SRAM write; cleared by the host after flushing to disk.
    pub dirty: bool,
}

/// Default header-less SRAM window (Genesis Plus GX convention).
const DEFAULT_SRAM_START: u32 = 0x20_0000;
const DEFAULT_SRAM_END: u32 = 0x20_FFFF;
/// Default header-less SRAM size (32KB).
const DEFAULT_SRAM_SIZE: usize = 0x8000;
/// SSF SRAM write-enable register (odd byte of the 0xA130F0 word).
pub const SSF_SRAM_ENABLE_ADDR: u32 = 0x00A1_30F1;

impl CartSram {
    /// A disabled, empty SRAM (used before a ROM is loaded).
    pub(crate) const fn empty() -> Self {
        Self {
            data: Vec::new(),
            enabled: false,
            has_battery: false,
            header_declared: false,
            touched: false,
            start: DEFAULT_SRAM_START,
            end: DEFAULT_SRAM_END,
            layout: SramLayout::Both,
            dirty: false,
        }
    }

    /// Builds SRAM state for a freshly loaded ROM from its parsed header.
    pub(crate) fn from_header(header: Option<&RomHeader>) -> Self {
        match header {
            Some(h) if h.has_sram && h.sram_end >= h.sram_start => {
                let span = (h.sram_end - h.sram_start) as usize;
                let byte_count = match h.sram_layout {
                    SramLayout::Both => span + 1,
                    SramLayout::EvenOnly | SramLayout::OddOnly => span / 2 + 1,
                };
                Self {
                    data: vec![0; byte_count.max(1)],
                    // Header-declared SRAM is mapped from power-on so it works
                    // without an explicit 0xA130F1 enable write.
                    enabled: true,
                    has_battery: true,
                    header_declared: true,
                    touched: false,
                    start: h.sram_start,
                    end: h.sram_end,
                    layout: h.sram_layout,
                    dirty: false,
                }
            }
            _ => Self {
                // Header-less fallback: a default 32KB buffer at the standard
                // window, disabled and not allocated until the game enables
                // it or writes to it (`ensure_backing`). Most carts never do,
                // and 32KB is a tenth of a device heap.
                data: Vec::new(),
                enabled: false,
                has_battery: false,
                header_declared: false,
                touched: false,
                start: DEFAULT_SRAM_START,
                end: DEFAULT_SRAM_END,
                layout: SramLayout::Both,
                dirty: false,
            },
        }
    }

    /// Maps a 68000 address in the SRAM window to a backing-byte index,
    /// honoring the byte-lane layout. Returns `None` if the address is outside
    /// the window or on a lane the SRAM does not back.
    fn index_of(&self, addr: u32) -> Option<usize> {
        if addr < self.start || addr > self.end {
            return None;
        }
        let off = addr - self.start;
        let idx = match self.layout {
            SramLayout::Both => off as usize,
            SramLayout::EvenOnly => {
                if addr & 1 != 0 {
                    return None;
                }
                (off >> 1) as usize
            }
            SramLayout::OddOnly => {
                if addr & 1 == 0 {
                    return None;
                }
                (off >> 1) as usize
            }
        };
        (idx < self.data.len()).then_some(idx)
    }

    /// Allocates the header-less default buffer if it is not yet. A header
    /// SRAM is allocated at load, and an enabled SRAM always has its buffer,
    /// so reads see the same zeros as if it had been there all along.
    pub(crate) fn ensure_backing(&mut self) {
        if self.data.is_empty() && !self.header_declared {
            self.data = vec![0; DEFAULT_SRAM_SIZE];
        }
    }

    /// The 0xA130F1 SRAM enable bit.
    pub(crate) fn set_enabled(&mut self, on: bool) {
        if on {
            self.ensure_backing();
        }
        self.enabled = on;
    }

    /// Returns the SRAM byte at `addr` if it is enabled and in range.
    pub(crate) fn read(&self, addr: u32) -> Option<u8> {
        if !self.enabled {
            return None;
        }
        self.index_of(addr).map(|i| self.data[i])
    }

    /// Attempts a byte write. Enables a header-less buffer on first touch.
    /// Returns true if the write landed in SRAM (and it should not fall
    /// through to the dropped-ROM-write path).
    pub(crate) fn write(&mut self, addr: u32, val: u8) -> bool {
        if addr < self.start || addr > self.end {
            return false;
        }
        // Header-less SRAM enables itself on first write into the window.
        if !self.enabled {
            if self.header_declared {
                // Explicitly banked out via 0xA130F1 — ignore ROM-window writes.
                return false;
            }
            self.set_enabled(true);
        }
        if !self.header_declared {
            self.touched = true;
        }
        if let Some(i) = self.index_of(addr) {
            self.data[i] = val;
            self.dirty = true;
            true
        } else {
            false
        }
    }

    /// Loads a persisted save: copies up to the buffer length (allocating a
    /// header-less buffer first) and leaves the SRAM clean.
    pub(crate) fn load(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.ensure_backing();
        }
        let n = bytes.len().min(self.data.len());
        self.data[..n].copy_from_slice(&bytes[..n]);
        self.dirty = false;
    }

    /// True if this SRAM holds data worth persisting to a `.srm` file.
    pub(crate) const fn worth_saving(&self) -> bool {
        self.has_battery || self.touched
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// What `verus/cart_sram.rs` calls the invariant.
    fn inv(s: &CartSram) -> bool {
        (!s.enabled || !s.data.is_empty())
            && (!s.header_declared || !s.data.is_empty())
            && (s.header_declared || s.data.is_empty() || s.data.len() == DEFAULT_SRAM_SIZE)
    }

    /// A header-less SRAM allocated at load, as before ADR 0017.
    fn eager_header_less() -> CartSram {
        let mut s = CartSram::from_header(None);
        s.data = vec![0; DEFAULT_SRAM_SIZE];
        s
    }

    /// The buffer an eager core would hold (`CartSram::view` in the proof).
    fn view(s: &CartSram) -> Vec<u8> {
        if s.data.is_empty() && !s.header_declared {
            vec![0; DEFAULT_SRAM_SIZE]
        } else {
            s.data.clone()
        }
    }

    #[derive(Debug, Clone)]
    enum Op {
        Enable(bool),
        Write(u32, u8),
        Read(u32),
        Load(Vec<u8>),
    }

    fn addr() -> impl Strategy<Value = u32> {
        prop_oneof![
            DEFAULT_SRAM_START - 4..DEFAULT_SRAM_END + 4,
            Just(DEFAULT_SRAM_START),
            Just(DEFAULT_SRAM_END),
        ]
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            any::<bool>().prop_map(Op::Enable),
            (addr(), any::<u8>()).prop_map(|(a, v)| Op::Write(a, v)),
            addr().prop_map(Op::Read),
            proptest::collection::vec(any::<u8>(), 0..8).prop_map(Op::Load),
        ]
    }

    #[test]
    fn header_less_sram_starts_unallocated_and_disabled() {
        let s = CartSram::from_header(None);
        assert_eq!(s.data, Vec::<u8>::new());
        assert!(!s.enabled);
        assert!(inv(&s));
        assert_eq!(s.read(DEFAULT_SRAM_START), None);
    }

    #[test]
    fn enabling_allocates_the_default_buffer_once() {
        let mut s = CartSram::from_header(None);
        s.set_enabled(true);
        assert_eq!(s.data.len(), DEFAULT_SRAM_SIZE);
        assert_eq!(s.read(DEFAULT_SRAM_START + 1), Some(0));
        let ptr = s.data.as_ptr();
        s.set_enabled(false);
        s.set_enabled(true);
        assert_eq!(s.data.as_ptr(), ptr, "re-enabling keeps the buffer");
        assert!(inv(&s));
    }

    #[test]
    fn disabling_never_allocates() {
        let mut s = CartSram::from_header(None);
        s.set_enabled(false);
        assert_eq!(s.data, Vec::<u8>::new());
        s.load(&[]);
        assert_eq!(s.data, Vec::<u8>::new());
    }

    proptest! {
        /// Lazy allocation is invisible: any sequence of bus and host
        /// operations reads the same bytes, returns the same results and
        /// ends with the same buffer as an eagerly allocated twin.
        #[test]
        fn lazy_sram_matches_an_eager_twin(ops in proptest::collection::vec(op(), 0..48)) {
            let mut lazy = CartSram::from_header(None);
            let mut eager = eager_header_less();
            for op in ops {
                match op {
                    Op::Enable(on) => {
                        lazy.set_enabled(on);
                        eager.set_enabled(on);
                    }
                    Op::Write(a, v) => prop_assert_eq!(lazy.write(a, v), eager.write(a, v)),
                    Op::Read(a) => prop_assert_eq!(lazy.read(a), eager.read(a)),
                    Op::Load(bytes) => {
                        lazy.load(&bytes);
                        eager.load(&bytes);
                    }
                }
                prop_assert!(inv(&lazy));
                prop_assert_eq!(view(&lazy), view(&eager));
                prop_assert_eq!(lazy.enabled, eager.enabled);
                prop_assert_eq!(lazy.touched, eager.touched);
                prop_assert_eq!(lazy.dirty, eager.dirty);
                prop_assert_eq!(lazy.worth_saving(), eager.worth_saving());
            }
        }
    }
}
