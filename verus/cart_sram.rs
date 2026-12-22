//! Verus specification and proof of the cartridge backup RAM.
//!
//! This file mirrors `CartSram` in
//! `crates/genesoxide-core/src/cartridge/sram.rs` (the fields and methods that
//! touch the contents; `write` grows the buffer with a loop where the runtime
//! uses `resize`). It proves:
//!
//! * addressing: every address on a lane the RAM drives has an offset inside
//!   the buffer's largest size, so nothing indexes out of bounds and the buffer
//!   never outgrows one 64 KB page of addresses; within that page two
//!   addresses of one lane never share a byte;
//! * a short buffer is invisible: seen through [`CartSram::view`] (a full-size
//!   RAM, erased where nothing was written) a read returns the byte there and a
//!   write changes exactly that byte, however much is allocated. So a write is
//!   read back and disturbs no other address, and a cartridge that never uses
//!   its RAM can go without a buffer.
//!
//! The runtime module's unit and property tests check the same properties
//! against the production code. Keep the two in step: change these specs
//! first, then the runtime code.
//!
//! Run with: `verus verus/cart_sram.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

/// Largest backup RAM: one 64 KB page of addresses.
pub const WINDOW: u32 = 0x1_0000;

/// The buffer grows in steps of this many bytes.
pub const GROWTH: usize = 0x2000;

/// Which byte lanes the RAM drives.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SramLayout {
    Both,
    EvenOnly,
    OddOnly,
}

pub struct CartSram {
    pub data: Vec<u8>,
    pub start: u32,
    pub layout: SramLayout,
    pub fill: u8,
    pub touched: bool,
    pub dirty: bool,
}

/// True if the RAM drives the lane of `addr`.
pub open spec fn drives(layout: SramLayout, addr: u32) -> bool {
    match layout {
        SramLayout::Both => true,
        SramLayout::EvenOnly => addr & 1 == 0,
        SramLayout::OddOnly => addr & 1 == 1,
    }
}

/// Bytes in a RAM that fills the window.
pub open spec fn spec_capacity(layout: SramLayout) -> nat {
    match layout {
        SramLayout::Both => 0x1_0000,
        _ => 0x8000,
    }
}

/// Buffer offset of `addr`: A0-A15 relative to the start, one byte per word
/// on a single-lane RAM.
pub open spec fn spec_offset(start: u32, layout: SramLayout, addr: u32) -> u32 {
    match layout {
        SramLayout::Both => sub(addr, start) & 0xFFFFu32,
        _ => (sub(addr, start & !1u32) & 0xFFFFu32) >> 1u32,
    }
}

/// The bit-vector `sub` is the runtime's `wrapping_sub`.
proof fn lemma_wrapping_sub(a: u32, b: u32)
    ensures
        sub(a, b) as int == if a < b {
            a - b + 0x1_0000_0000
        } else {
            a - b
        },
{
    assert(a >= b ==> sub(a, b) == a - b) by (bit_vector);
    assert(a < b ==> sub(a, b) as u64 == a as u64 + 0x1_0000_0000u64 - b as u64) by (bit_vector);
}

/// Every offset fits the largest buffer.
pub proof fn lemma_offset_in_capacity(start: u32, layout: SramLayout, addr: u32)
    ensures
        (spec_offset(start, layout, addr) as nat) < spec_capacity(layout),
{
    assert(sub(addr, start) & 0xFFFFu32 < 0x1_0000u32) by (bit_vector);
    assert((sub(addr, start & !1u32) & 0xFFFFu32) >> 1u32 < 0x8000u32) by (bit_vector);
}

/// Two driven addresses share a byte only if they are equal modulo 64 KB.
pub proof fn lemma_offsets_are_distinct(start: u32, layout: SramLayout, a: u32, b: u32)
    requires
        drives(layout, a),
        drives(layout, b),
        spec_offset(start, layout, a) == spec_offset(start, layout, b),
    ensures
        a & 0xFFFFu32 == b & 0xFFFFu32,
{
    match layout {
        SramLayout::Both => {
            assert(sub(a, start) & 0xFFFFu32 == sub(b, start) & 0xFFFFu32 ==> a & 0xFFFFu32 == b
                & 0xFFFFu32) by (bit_vector);
        },
        _ => {
            assert((sub(a, start & !1u32) & 0xFFFFu32) >> 1u32 == (sub(b, start & !1u32)
                & 0xFFFFu32) >> 1u32 && a & 1 == b & 1 ==> a & 0xFFFFu32 == b & 0xFFFFu32)
                by (bit_vector);
        },
    }
}

impl CartSram {
    /// The buffer never outgrows the window.
    pub open spec fn inv(&self) -> bool {
        self.data@.len() <= spec_capacity(self.layout)
    }

    /// Contents of the whole RAM: erased where the buffer does not reach.
    pub open spec fn view(&self) -> Seq<u8> {
        Seq::new(
            spec_capacity(self.layout),
            |i: int|
                if i < self.data@.len() {
                    self.data@[i]
                } else {
                    self.fill
                },
        )
    }

    pub open spec fn offset(&self, addr: u32) -> int {
        spec_offset(self.start, self.layout, addr) as int
    }

    fn capacity(&self) -> (r: usize)
        ensures
            r as nat == spec_capacity(self.layout),
    {
        match self.layout {
            SramLayout::Both => WINDOW as usize,
            SramLayout::EvenOnly | SramLayout::OddOnly => WINDOW as usize / 2,
        }
    }

    fn offset_of(&self, addr: u32) -> (r: u32)
        ensures
            r == spec_offset(self.start, self.layout, addr),
            (r as nat) < spec_capacity(self.layout),
    {
        proof {
            lemma_offset_in_capacity(self.start, self.layout, addr);
            lemma_wrapping_sub(addr, self.start);
            lemma_wrapping_sub(addr, self.start & !1u32);
            assert(WINDOW - 1 == 0xFFFF);
        }
        match self.layout {
            SramLayout::Both => addr.wrapping_sub(self.start) & (WINDOW - 1),
            SramLayout::EvenOnly | SramLayout::OddOnly => {
                (addr.wrapping_sub(self.start & !1) & (WINDOW - 1)) >> 1
            },
        }
    }

    fn index_of(&self, addr: u32) -> (r: Option<usize>)
        ensures
            r is Some <==> drives(self.layout, addr),
            r matches Some(i) ==> i as int == self.offset(addr) && (i as nat) < spec_capacity(
                self.layout,
            ),
    {
        let driven = match self.layout {
            SramLayout::Both => true,
            SramLayout::EvenOnly => addr & 1 == 0,
            SramLayout::OddOnly => addr & 1 == 1,
        };
        if driven {
            Some(self.offset_of(addr) as usize)
        } else {
            None
        }
    }

    pub fn read(&self, addr: u32) -> (r: u8)
        requires
            self.inv(),
        ensures
            drives(self.layout, addr) ==> r == self.view()[self.offset(addr)],
            !drives(self.layout, addr) ==> r == 0xFF,
    {
        match self.index_of(addr) {
            Some(i) => if i < self.data.len() {
                self.data[i]
            } else {
                self.fill
            },
            None => 0xFF,
        }
    }

    pub fn write(&mut self, addr: u32, val: u8)
        requires
            old(self).inv(),
        ensures
            final(self).inv(),
            final(self).start == old(self).start,
            final(self).layout == old(self).layout,
            final(self).fill == old(self).fill,
            drives(old(self).layout, addr) ==> final(self).view() == old(self).view().update(
                old(self).offset(addr),
                val,
            ) && final(self).touched && final(self).dirty,
            !drives(old(self).layout, addr) ==> *final(self) == *old(self),
    {
        let i = match self.index_of(addr) {
            Some(i) => i,
            None => return ,
        };
        if i >= self.data.len() {
            let len = (i / GROWTH + 1) * GROWTH;
            self.grow(len);
        }
        self.data.set(i, val);
        self.touched = true;
        self.dirty = true;
        assert(self.view() =~= old(self).view().update(old(self).offset(addr), val));
    }

    /// `data.resize(len, fill)` in the runtime.
    fn grow(&mut self, len: usize)
        requires
            old(self).data@.len() <= len <= spec_capacity(old(self).layout),
        ensures
            final(self).data@.len() == len,
            final(self).view() == old(self).view(),
            final(self).start == old(self).start,
            final(self).layout == old(self).layout,
            final(self).fill == old(self).fill,
    {
        while self.data.len() < len
            invariant
                self.data@.len() <= len <= spec_capacity(self.layout),
                self.view() == old(self).view(),
                self.start == old(self).start,
                self.layout == old(self).layout,
                self.fill == old(self).fill,
            decreases len - self.data@.len(),
        {
            let fill = self.fill;
            self.data.push(fill);
            assert(self.view() =~= old(self).view());
        }
    }

    pub fn load(&mut self, bytes: &[u8])
        requires
            old(self).inv(),
        ensures
            final(self).inv(),
            !final(self).dirty,
            // The file's bytes replace the start; the rest stays.
            forall|i: int|
                0 <= i < final(self).view().len() ==> #[trigger] final(self).view()[i] == if i
                    < bytes@.len() {
                    bytes@[i]
                } else {
                    old(self).view()[i]
                },
    {
        let capacity = self.capacity();
        let n = if bytes.len() < capacity {
            bytes.len()
        } else {
            capacity
        };
        if n > self.data.len() {
            self.grow(n);
        }
        let ghost before = self.view();
        let mut i: usize = 0;
        while i < n
            invariant
                i <= n <= self.data@.len(),
                n <= bytes@.len(),
                self.inv(),
                self.layout == old(self).layout,
                before.len() == spec_capacity(self.layout),
                forall|j: int|
                    0 <= j < self.view().len() ==> #[trigger] self.view()[j] == if j < i {
                        bytes@[j]
                    } else {
                        before[j]
                    },
            decreases n - i,
        {
            let ghost previous = self.view();
            self.data.set(i, bytes[i]);
            assert(self.view() =~= previous.update(i as int, bytes@[i as int]));
            i = i + 1;
        }
        self.dirty = false;
    }
}

/// A write is read back, and no other address of the page changes.
pub fn write_then_read(ram: &mut CartSram, addr: u32, val: u8, other: u32)
    requires
        old(ram).inv(),
        drives(old(ram).layout, addr),
        addr & 0xFFFFu32 != other & 0xFFFFu32,
{
    let before = ram.read(other);
    ram.write(addr, val);
    proof {
        lemma_offset_in_capacity(ram.start, ram.layout, addr);
        lemma_offset_in_capacity(ram.start, ram.layout, other);
        if drives(ram.layout, other) && ram.offset(addr) == ram.offset(other) {
            lemma_offsets_are_distinct(ram.start, ram.layout, addr, other);
        }
    }
    let written = ram.read(addr);
    let after = ram.read(other);
    assert(written == val);
    assert(after == before);
}

fn main() {
}

} // verus!
