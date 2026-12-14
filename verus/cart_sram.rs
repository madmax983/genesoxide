//! Verus specification and proof of cartridge SRAM with a lazily allocated
//! header-less buffer.
//!
//! This file mirrors `crates/genesoxide-core/src/cart_sram.rs` (same fields,
//! same code; the header is cut down to the fields `from_header` reads, and
//! the buffer is built and copied with loops where the runtime uses `vec!` and
//! `copy_from_slice`). It proves:
//!
//! * the invariant [`CartSram::inv`]: an enabled SRAM always has its buffer, a
//!   header SRAM is never empty, and a header-less buffer, once allocated, is
//!   exactly the 32 KB default;
//! * every operation preserves it, and no index is ever out of bounds;
//! * lazy allocation is invisible: each operation, seen through
//!   [`CartSram::view`] (the buffer an eager core would have allocated at
//!   load, 32 KB of zeros for a header-less cart), behaves exactly like the
//!   same operation on that eager buffer. In particular a read returns what
//!   the eager buffer holds, so not allocating until the game enables or
//!   writes its SRAM never changes what the 68000 sees.
//!
//! The runtime module's unit and property tests (`cart_sram::tests`) check
//! the same properties against the production code, including a proptest of
//! random operation sequences against an eagerly allocated twin. Keep the two
//! in step: change these specs first, then the runtime code.
//!
//! Run with: `verus verus/cart_sram.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

/// Default header-less SRAM window (Genesis Plus GX convention).
pub const DEFAULT_SRAM_START: u32 = 0x20_0000;
pub const DEFAULT_SRAM_END: u32 = 0x20_FFFF;
/// Default header-less SRAM size (32KB).
pub const DEFAULT_SRAM_SIZE: usize = 0x8000;

/// Which byte lanes of the window the SRAM backs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SramLayout {
    Both,
    EvenOnly,
    OddOnly,
}

/// The header fields `from_header` reads (`rom::RomHeader` in the runtime).
pub struct HeaderSram {
    pub has_sram: bool,
    pub sram_start: u32,
    pub sram_end: u32,
    pub sram_layout: SramLayout,
}

pub struct CartSram {
    pub data: Vec<u8>,
    pub enabled: bool,
    pub has_battery: bool,
    pub header_declared: bool,
    pub touched: bool,
    pub start: u32,
    pub end: u32,
    pub layout: SramLayout,
    pub dirty: bool,
}

/// `n` zero bytes.
pub open spec fn zeros(n: nat) -> Seq<u8> {
    Seq::new(n, |_i: int| 0u8)
}

/// The backing index for `addr` in a buffer of `len` bytes, as `index_of`
/// computes it, or -1 when the address is outside the window, on an unbacked
/// lane, or past the buffer.
pub open spec fn spec_index(start: u32, end: u32, layout: SramLayout, addr: u32, len: nat) -> int {
    if addr < start || addr > end {
        -1
    } else {
        let off = (addr - start) as u32;
        let idx: int = match layout {
            SramLayout::Both => off as int,
            SramLayout::EvenOnly => if addr & 1 != 0 { -1 } else { (off >> 1u32) as int },
            SramLayout::OddOnly => if addr & 1 == 0 { -1 } else { (off >> 1u32) as int },
        };
        if 0 <= idx < len { idx } else { -1 }
    }
}

/// `n` zero bytes, built on the heap (`vec![0; n]` in the runtime).
fn zeroed(n: usize) -> (r: Vec<u8>)
    ensures
        r@ == zeros(n as nat),
{
    let mut v: Vec<u8> = Vec::new();
    let mut i: usize = 0;
    while i < n
        invariant
            i <= n,
            v@ == zeros(i as nat),
        decreases n - i,
    {
        v.push(0);
        i = i + 1;
        assert(v@ =~= zeros(i as nat));
    }
    v
}

impl CartSram {
    /// Every reachable SRAM state satisfies this.
    pub open spec fn inv(&self) -> bool {
        &&& self.enabled ==> self.data@.len() > 0
        &&& self.header_declared ==> self.data@.len() > 0
        &&& (!self.header_declared && self.data@.len() > 0) ==> self.data@.len()
            == DEFAULT_SRAM_SIZE
    }

    /// The buffer an eager core would hold: an unallocated header-less
    /// buffer reads as the 32 KB of zeros it would have been allocated as.
    pub open spec fn view(&self) -> Seq<u8> {
        if self.data@.len() == 0 && !self.header_declared {
            zeros(DEFAULT_SRAM_SIZE as nat)
        } else {
            self.data@
        }
    }

    /// The index `addr` maps to in the eager buffer.
    pub open spec fn view_index(&self, addr: u32) -> int {
        spec_index(self.start, self.end, self.layout, addr, self.view().len())
    }

    /// Everything but the buffer and the flags an operation may change.
    pub open spec fn same_window(&self, other: &Self) -> bool {
        &&& self.has_battery == other.has_battery
        &&& self.header_declared == other.header_declared
        &&& self.start == other.start
        &&& self.end == other.end
        &&& self.layout == other.layout
    }

    pub fn empty() -> (r: Self)
        ensures
            r.inv(),
            !r.enabled,
            !r.header_declared,
            r.data@.len() == 0,
    {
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

    pub fn from_header(header: Option<&HeaderSram>) -> (r: Self)
        requires
            // A header window is at most 4 MB wide (the cartridge space).
            header matches Some(h) ==> h.sram_end - h.sram_start < 0x40_0000,
        ensures
            r.inv(),
            // Header-less: disabled and not allocated, eagerly 32 KB of zeros.
            !r.header_declared ==> !r.enabled && r.data@.len() == 0 && r.view()
                == zeros(DEFAULT_SRAM_SIZE as nat),
            r.header_declared ==> r.enabled && r.view() == r.data@,
    {
        match header {
            Some(h) if h.has_sram && h.sram_end >= h.sram_start => {
                let span = (h.sram_end - h.sram_start) as usize;
                let byte_count = match h.sram_layout {
                    SramLayout::Both => span + 1,
                    SramLayout::EvenOnly | SramLayout::OddOnly => span / 2 + 1,
                };
                let n = if byte_count > 1 { byte_count } else { 1 };
                Self {
                    data: zeroed(n),
                    enabled: true,
                    has_battery: true,
                    header_declared: true,
                    touched: false,
                    start: h.sram_start,
                    end: h.sram_end,
                    layout: h.sram_layout,
                    dirty: false,
                }
            },
            _ => Self {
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

    fn index_of(&self, addr: u32) -> (r: Option<usize>)
        ensures
            r matches Some(i) ==> i < self.data@.len() && i as int == spec_index(
                self.start,
                self.end,
                self.layout,
                addr,
                self.data@.len(),
            ),
            r is None ==> spec_index(self.start, self.end, self.layout, addr, self.data@.len())
                == -1,
    {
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
            },
            SramLayout::OddOnly => {
                if addr & 1 == 0 {
                    return None;
                }
                (off >> 1) as usize
            },
        };
        if idx < self.data.len() {
            Some(idx)
        } else {
            None
        }
    }

    pub fn ensure_backing(&mut self)
        requires
            old(self).inv(),
        ensures
            final(self).inv(),
            final(self).same_window(old(self)),
            final(self).enabled == old(self).enabled,
            final(self).touched == old(self).touched,
            final(self).dirty == old(self).dirty,
            final(self).view() == old(self).view(),
            // Afterwards the buffer is the eager buffer.
            final(self).data@ == final(self).view(),
            final(self).data@.len() > 0,
    {
        if self.data.len() == 0 && !self.header_declared {
            self.data = zeroed(DEFAULT_SRAM_SIZE);
        }
    }

    pub fn set_enabled(&mut self, on: bool)
        requires
            old(self).inv(),
        ensures
            final(self).inv(),
            final(self).same_window(old(self)),
            final(self).enabled == on,
            final(self).touched == old(self).touched,
            final(self).dirty == old(self).dirty,
            final(self).view() == old(self).view(),
    {
        if on {
            self.ensure_backing();
        }
        self.enabled = on;
    }

    pub fn read(&self, addr: u32) -> (r: Option<u8>)
        requires
            self.inv(),
        ensures
            // Exactly the eager read.
            !self.enabled ==> r is None,
            self.enabled && self.view_index(addr) == -1 ==> r is None,
            self.enabled && self.view_index(addr) != -1 ==> r == Some(
                self.view()[self.view_index(addr)],
            ),
    {
        if !self.enabled {
            return None;
        }
        match self.index_of(addr) {
            Some(i) => Some(self.data[i]),
            None => None,
        }
    }

    pub fn write(&mut self, addr: u32, val: u8) -> (r: bool)
        requires
            old(self).inv(),
        ensures
            final(self).inv(),
            final(self).same_window(old(self)),
            // The eager buffer takes exactly this write, or is unchanged.
            r ==> old(self).view_index(addr) != -1 && final(self).view() == old(self).view().update(
                old(self).view_index(addr),
                val,
            ) && final(self).enabled && final(self).dirty,
            !r ==> final(self).view() == old(self).view(),
            // A banked-out header SRAM ignores the write entirely.
            old(self).header_declared && !old(self).enabled ==> !r && final(self).enabled
                == old(self).enabled,
    {
        if addr < self.start || addr > self.end {
            return false;
        }
        if !self.enabled {
            if self.header_declared {
                return false;
            }
            self.set_enabled(true);
        }
        if !self.header_declared {
            self.touched = true;
        }
        match self.index_of(addr) {
            Some(i) => {
                self.data.set(i, val);
                self.dirty = true;
                true
            },
            None => false,
        }
    }

    pub fn load(&mut self, bytes: &[u8])
        requires
            old(self).inv(),
        ensures
            final(self).inv(),
            final(self).same_window(old(self)),
            final(self).enabled == old(self).enabled,
            !final(self).dirty,
            // The eager buffer takes the save's prefix and keeps the rest.
            final(self).view().len() == old(self).view().len(),
            forall|i: int|
                0 <= i < final(self).view().len() ==> #[trigger] final(self).view()[i] == if i
                    < bytes@.len() {
                    bytes@[i]
                } else {
                    old(self).view()[i]
                },
    {
        if bytes.len() != 0 {
            self.ensure_backing();
        }
        let n = if bytes.len() < self.data.len() {
            bytes.len()
        } else {
            self.data.len()
        };
        let ghost before = self.view();
        let mut i: usize = 0;
        while i < n
            invariant
                self.inv(),
                self.same_window(old(self)),
                self.enabled == old(self).enabled,
                n <= self.data@.len(),
                n <= bytes@.len(),
                bytes@.len() > 0 ==> self.data@ == self.view(),
                self.view().len() == before.len(),
                before == old(self).view(),
                0 <= i <= n,
                forall|j: int|
                    0 <= j < self.view().len() ==> #[trigger] self.view()[j] == if j < i {
                        bytes@[j]
                    } else {
                        before[j]
                    },
            decreases n - i,
        {
            self.data.set(i, bytes[i]);
            i = i + 1;
        }
        self.dirty = false;
    }

    pub fn worth_saving(&self) -> (r: bool)
        ensures
            r == (self.has_battery || self.touched),
    {
        self.has_battery || self.touched
    }
}

fn main() {
}

} // verus!
