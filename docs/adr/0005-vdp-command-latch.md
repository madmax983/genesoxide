# ADR 0005: VDP control-port command latch follows Genesis Plus GX

- **Status:** Accepted (2026-12-09)
- **Context:** parity audit finding F30 (`docs/parity-audit-2026-07.md`);
  the "VDP command parser" Verus spec listed as aspirational in `CLAUDE.md`

## Context

The VDP control port takes a command as two 16-bit words. The first carries
CD1-CD0 and A13-A0, the second CD5-CD2 and A15-A14. A first word whose top
bits are `10` is a register write instead.

The old parser kept the first word in `ControlState::PendingSecond(word)` and
applied nothing until the second arrived. Writing a Verus spec for it meant
stating what the hardware does, and the hardware (as Genesis Plus GX models
it in `vdp_68k_ctrl_w` and `vdp_68k_ctrl_r`) differs:

- The first word updates the code register's CD1-CD0 and the address's
  A13-A0 at once. A15-A14 come from a separate latch, set by the last second
  word. A first word followed by a data-port access, with no second word,
  therefore takes effect.
- A register write updates CD1-CD0 and A13-A0 as well, so after it the code
  register's CD1-CD0 are `10` and the data port addresses nothing until a
  new command is written.
- A status read clears the pending flag, as data-port accesses do.

The data port's address decode also differed from GPGX's (`vdp_bus_w`,
`vdp_68k_data_r_m5`): VRAM writes at an odd address or at `0xFFFF` were
written unaligned or dropped, CRAM and VSRAM addresses past `0x7F` were
dropped instead of wrapping, and reads decoded only CD3-CD0.

## Decision

1. **One latch type.** `vdp_command::CommandLatch` holds the pending flag,
   the code register (CD5-CD0), the address register and the A15-A14 latch.
   `CommandLatch::write` takes a control word plus the two register bits it
   needs (DMA enable, register 23) and returns what happened: a register
   write for the VDP to apply, a first word, or a second word with the DMA
   it starts. The VDP keeps no other command state; the access type is
   derived from the code register when the data port is used.
2. **GPGX semantics.** The transitions above, the DMA trigger (CD5 set and
   DMA enabled on a second word; kind from register 23 bits 7-6), the target
   decode (writes on CD3-CD0, reads on CD4-CD0, including the undocumented
   8-bit VRAM read `01100`) and the address wrap (VRAM word at `addr &
   0xFFFE` with A0 swapping a write's bytes; CRAM and VSRAM at A6-A1; VSRAM
   reads past entry 39 return entry 0) all follow GPGX. 68000-to-VDP DMA
   writes through the same decode.
3. **Proof and tests.** The latch and decode functions are pure.
   `verus/vdp_command.rs` mirrors them and proves the latch invariants in
   every reachable state, the exact effect of each word, that a two-word
   command sets the documented code and address whatever came before, that
   only a second word starts a DMA, that CD5 never changes the target, that
   every decoded address is in bounds, and that save states replay exactly.
   `vdp_command.rs` has unit tests and proptests of the same properties, and
   `vdp::tests` covers the VDP-level fixes.
4. **Save states keep their format.** `VdpSnapshot` keeps `control_state`,
   `address`, `control_code` and `access_type`, and gains an optional
   `addr_latch`. A pending latch is saved as `PendingSecond(word)` where
   `word` is the first word that rebuilds it (`pending_first_word`), and
   restore replays the word. Replaying is exact for new save states (proved)
   and applies the unapplied first word that old save states stored. A
   missing `addr_latch` is taken from the saved address. The saved
   `access_type` is no longer read.

## Consequences

- Software that writes a register between setting a command and using the
  data port now loses those data writes, as on hardware.
- Not modelled: Mode 4, where the pending flag is never set (the core
  emulates Mode 5 only); the FIFO data that fills the unused bits of CRAM,
  VSRAM and 8-bit VRAM reads (the FIFO model keeps no data, so they read 0);
  the 68000-DMA "second word cached until DMA ends" quirk. DMA engine
  details outside the parser (68000 DMA length 0 meaning `0x10000`, VRAM fill
  writing `addr ^ 1`) are separate work.
