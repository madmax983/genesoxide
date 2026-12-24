# VDP Shadow / Highlight Mode

Register 0x0C bit 3 turns shadow/highlight on. The rules live in
`crates/genesoxide-core/src/vdp_layers.rs` (`merge_sh`) and are proved in
`verus/vdp_layers.rs`. They follow the priority tables of Genesis Plus GX. When
the mode is off, `merge` runs instead and operator sprites are ordinary colours.

## Which pixel is shown

Sprites are resolved among themselves first: the first opaque sprite pixel in
link order wins, operators included. That one pixel is then compared with the
plane pixel: it is shown unless the plane pixel has priority and it has none. So
an operator behind a high-priority plane does nothing, and an operator in front
of another sprite hides that sprite and acts on the *plane* under it.

## How bright it is

"Lit" means that a tile of plane A (or the window) or plane B has its priority
bit set at this pixel. A transparent part of the tile counts too.

| Pixel shown | Lit | Not lit |
|---|---|---|
| Plane or backdrop | normal | shadow |
| Sprite with priority | normal | normal |
| Sprite without priority | normal | shadow |
| Sprite colour 14 of palettes 0-2 | normal | normal |
| Highlight operator (palette 3, colour 14): the plane under it | highlight | normal |
| Shadow operator (palette 3, colour 15): the plane under it | shadow | shadow |

The blanked left column (register 0 bit 5) and lines with the display off show
the backdrop at normal intensity.

## Intensity to colour

The pixel word carries the intensity (`vdp_color.rs`, ADR 0016). From the
normal 8-bit channel value `c`, shadow is `c / 2` and highlight `128 + c / 2`.

## References

- Charles MacDonald, *Sega Genesis VDP documentation* (`vdp.txt`).
- Plutiedev, *Shadow & Highlight* (https://plutiedev.com/shadow-highlight).
- *Sega Genesis Software Manual*, VDP register 0x0C.
