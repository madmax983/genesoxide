# ADR 0006: Interlace field state is taken at the frame boundary, as in Genesis Plus GX

- **Status:** Accepted (2026-12-09)
- **Context:** parity audit finding F7 (`docs/parity-audit-2026-07.md`).
  PR #18 (July 2026) added both interlace modes; this ADR records the
  remaining differences from Genesis Plus GX and how they were closed.

## Context

Register 0x0C bits 2-1 (LSM1-LSM0) select progressive scan (`00`, and the
prohibited `10`), interlace mode 1 (`01`) or interlace mode 2 (`11`, double
vertical resolution). PR #18 rendered mode 2 at 448/480 lines and reported
the field in status bit 4, but several details differed from GPGX
(`system_frame_gen`, `vdp_hvc_r`, `parse_satb_m5*` in `core/`):

- **Field flag.** The `odd_frame` bit toggled every frame, interlaced or not,
  and status bit 4 and the V counter read register 0x0C live. GPGX takes the
  interlace mode at the start of each frame, toggles the field only while
  interlaced, starts an interlaced sequence on an even field
  (`odd_frame = interlaced`, then toggled) and clears the flag when interlace
  turns off.
- **V counter.** PR #18 put the field flag in bit 0 of mode 2's V byte and
  left mode 1 unchanged. GPGX uses the 9-bit internal counter: mode 2 shifts
  it left one bit, then in both modes bit 0 is replaced by bit 8. The field
  flag never reaches the counter.
- **Sprite Y.** The Y field was masked to 10 bits in every mode and the
  screen-top subtraction wrapped, so a sprite partly above the top edge was
  not drawn at all. GPGX uses 9 bits (offset 0x80) normally, 10 bits (offset
  0x100) in mode 2, and compares in raw coordinates, so such a sprite shows
  its lower rows.

## Decision

1. **A field-state type.** `vdp_interlace::FieldState` holds the mode taken
   at the last frame boundary and the current field. `Vdp::end_frame` calls
   `start_frame(reg 0x0C)`; status bit 4, the HV counter and rendering all
   read the latched state, so a mid-frame LSM write takes effect at the next
   frame, as in GPGX. The state is saved (`VdpSnapshot::interlace`, optional;
   old save states decode register 0x0C).
2. **Re-read both LSM bits every frame.** GPGX only re-reads LSM1 when LSM0
   changes, so a direct switch between modes 1 and 2 is missed until
   interlace is turned off and on. That is an artefact of its
   change-detection, not hardware behaviour, so it is not copied: each frame
   boundary takes both bits. The field keeps alternating across such a
   switch.
3. **Keep the both-fields weave for output.** In mode 2 the frontend still
   gets both fields of each frame woven into one 448/480-line buffer (PR
   #18's contract). GPGX instead draws one field per frame (optionally into
   alternate lines of a double-height bitmap, keeping the other field from
   the previous frame). Both fields come from the same VRAM here, which
   avoids combing and flicker; software that changes VRAM between fields to
   show different pictures would look different, and none is known. The
   latched field still drives status bit 4, which is what software can
   observe.
4. **Pure geometry functions, proved.** Pattern-row addressing
   (`pattern_row_address`) and sprite-row selection (`sprite_row`) moved
   into `vdp_interlace` with the field state. `verus/vdp_interlace.rs`
   mirrors the module and proves the field invariant (odd only while
   interlaced), the frame-boundary transitions, the V counter shapes, the
   pattern address bounds and flip, and the sprite row condition. Unit
   tests and proptests check the same properties on the runtime code.

## Consequences

- Progressive-scan goldens are unchanged. The sprite fix only affects
  sprites partly above the screen top (now drawn, as on hardware) and
  sprites with Y bit 9 set outside mode 2 (now ignore that bit).
- Not modelled: the extra half line of an interlaced frame (GPGX does not
  model it either), and the PAL V30 V counter wrap (the counter still uses
  the V28 jump in PAL; separate from interlace).
