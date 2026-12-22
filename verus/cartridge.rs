//! Verus specification and proof of the cartridge's bank arithmetic.
//!
//! This file mirrors `rom_index`, `mirror_page` and `bank_page` in
//! `crates/genesoxide-core/src/cartridge/mod.rs`. It proves:
//!
//! * a ROM offset is its bank times 64 KB plus A0-A15, so two banks never
//!   overlap and the odd byte of a word stays in its bank;
//! * a mirrored page is the page modulo the ROM's (power-of-two) page count:
//!   always inside the ROM, the identity where the ROM covers the page, and
//!   repeating beyond;
//! * a 512 KB bank window shows eight consecutive pages, the selected bank's
//!   pages modulo the ROM's size, whatever value the game writes.
//!
//! The runtime tests (`cartridge::tests`) check the same properties against
//! the production code. Keep the two in step: change these specs first, then
//! the runtime code.
//!
//! Run with: `verus verus/cartridge.rs` (CI job `verus`).

use vstd::prelude::*;

verus! {

/// ROM sizes in 64 KB pages: powers of two, up to the 10 MB bus limit rounded
/// up.
pub open spec fn valid_pages(pages: usize) -> bool {
    ||| pages == 1
    ||| pages == 2
    ||| pages == 4
    ||| pages == 8
    ||| pages == 16
    ||| pages == 32
    ||| pages == 64
    ||| pages == 128
    ||| pages == 256
}

pub fn rom_index(bank: u8, addr: u32) -> (r: usize)
    ensures
        r == bank as int * 0x1_0000 + (addr & 0xFFFF) as int,
        r < 0x100_0000,
        addr & 1 == 0 ==> (addr & 0xFFFF) + 1 <= 0xFFFF,
{
    assert(((bank as usize) << 16) | ((addr as usize) & 0xFFFF) == (bank as usize) * 0x1_0000 + (
    (addr as usize) & 0xFFFF)) by (bit_vector);
    assert((addr as usize) & 0xFFFF == (addr & 0xFFFF) as usize) by (bit_vector);
    assert(addr & 0xFFFF <= 0xFFFF) by (bit_vector);
    assert(addr & 1 == 0 ==> addr & 0xFFFF <= 0xFFFE) by (bit_vector);
    ((bank as usize) << 16) | (addr as usize & 0xFFFF)
}

proof fn lemma_mask_is_mod(page: usize, pages: usize)
    requires
        valid_pages(pages),
    ensures
        page & (pages - 1) as usize == page % pages,
{
    assert(page & 0usize == page % 1usize) by (bit_vector);
    assert(page & 1usize == page % 2usize) by (bit_vector);
    assert(page & 3usize == page % 4usize) by (bit_vector);
    assert(page & 7usize == page % 8usize) by (bit_vector);
    assert(page & 15usize == page % 16usize) by (bit_vector);
    assert(page & 31usize == page % 32usize) by (bit_vector);
    assert(page & 63usize == page % 64usize) by (bit_vector);
    assert(page & 127usize == page % 128usize) by (bit_vector);
    assert(page & 255usize == page % 256usize) by (bit_vector);
}

pub fn mirror_page(page: usize, pages: usize) -> (r: u8)
    requires
        valid_pages(pages),
    ensures
        r as int == page as int % pages as int,
        page < pages ==> r as int == page as int,
{
    proof {
        lemma_mask_is_mod(page, pages);
    }
    (page & (pages - 1)) as u8
}

pub fn bank_page(page: usize, value: u8, pages: usize) -> (r: u8)
    requires
        valid_pages(pages),
    ensures
        r as int == (value as int * 8 + page as int % 8) % pages as int,
{
    assert(((value as usize) << 3) | (page & 7) == (value as usize) * 8 + page % 8) by (bit_vector);
    mirror_page(((value as usize) << 3) | (page & 7), pages)
}

fn main() {
}

} // verus!
