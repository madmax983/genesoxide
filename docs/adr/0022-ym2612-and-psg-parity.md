# ADR 0022: YM2612 and PSG parity with Genesis Plus GX

- Status: Accepted
- Date: 2026-12-22
- Builds on: ADR 0019 (which CPU reaches which address)

## Context

The parity audit covered the sound chips only as far as their bus addresses.
Reading `ym2612.c`, `psg.c` and `sound.c` of Genesis Plus GX (GPGX, commit
`6f6d34f4`) next to ours showed differences that software and ears both notice:

- The core keeps two copies of each chip: one on the CPUs' bus, and one that
  replays the timed writes and makes the sound. The timers ran only in the
  second, so a CPU always read status 0. Drivers that pace themselves by a
  timer flag never saw one.
- The Z80 /RESET line did not reset the YM2612, so held notes kept sounding
  when a game restarted its sound driver.
- PSG tones were one clock per half-period too long: flat everywhere, and about
  10% flat at period 10. Noise ran at twice its rate. A period of 0 gave a
  constant level, not the shortest period, and samples played through the volume
  registers were inaudible.
- The YM2612's LFO tremolo was upside down, and absent while the LFO was
  stopped, where the chip attenuates fully. Several envelope rules, channel 3's
  special mode and CSM differed too.

## Decision

### What the CPUs see (`ym2612_timer.rs`, `verus/ym2612_timer.rs`)

1. **The bus-side chip keeps its own sample clock.** It is caught up on each
   data write, and a status read computes the flags for the moment of the read.
   The timers are a closed form of "count down once per sample", proved equal to
   the stepped counter, so how often they are caught up cannot be observed.
2. **Status bit 7 (busy)** is set for 32 internal clocks after a data write.
   Only port 0 returns the status; ports 1-3 read 0.
3. **The chip answers at every address in 0x4000-0x5FFF**, repeating every 4
   bytes. A 68000 word write delivers its high byte only.
4. **There is one address latch.** The last address write picks the bank, and
   either data port writes there. The frequency latch is likewise shared by all
   six channels.
5. **Both edges of the Z80 /RESET line reset the YM2612**, as does the console's
   reset. The reset is an entry in the timed write trace, so the chip that makes
   sound is reset at the same tick.

```mermaid
flowchart LR
    CPU[68000 / Z80] -->|writes, /RESET| BUS[bus-side YM2612 and PSG<br/>registers, timers, busy]
    BUS -->|status| CPU
    BUS -->|timed trace, one frame| SND[sounding YM2612 and PSG<br/>phases, envelopes, LFO]
    SND --> MIX[filters, mix, DC block]
    BUS & SND -->|registers + generators| SNAP[snapshot]
```

### FM synthesis (`ym2612.rs`)

6. **Envelopes:** sustain level 0 skips the decay, raising the attack rate to
   its maximum during an attack freezes it, and SSG-EG is checked every sample and
   runs at four times the rate in release too.
7. **LFO:** a stopped LFO rests where tremolo attenuates most. Pitch
   modulation works on the 12-bit frequency and, in channel 3's special mode, on
   each operator's own frequency.
8. **Operators run in the order 1, 3, 2, 4**, so in algorithms 0-3 and 5 one
   modulation path arrives a sample late.
9. **Output:** each carrier is cut to 9 bits, the channel saturates, and a
   negative sample carries the DAC's ladder offset. The offset is measured from an
   idle channel, so silence is exactly 0.
10. **CSM** keys channel 3 for one sample when timer A expires.

### PSG (`psg.rs`)

11. A half-period is exactly N clocks (0 counts as 1), and noise shifts once per
    full period of its divider.
12. Channels are unipolar: they switch between 0 and their level. Volume writes
    are therefore audible under a constant tone, which is how games play samples.
    A 13.7 Hz high-pass at the output, the corner of GPGX's resampler, removes the
    offset this and the DAC leave.
13. Channel 1's volume is latched at power-on.

### Snapshots

14. A snapshot takes registers and timers from the bus-side chips and running
    notes from the sounding ones, so notes continue after a load, a rewind or a
    change of audio settings. The new fields have `#[serde(default)]`: the
    save-state format stays at 2 and older files load.

## Verification

- `verus/ym2612_timer.rs`: the closed-form timers equal the stepped ones, runs
  can be split anywhere, and the busy window has the stated length.
- `ymfm_reference.rs` drives ours and the vendored ymfm with 60 random register
  streams per area and requires every sample to be equal: notes and envelopes,
  tremolo with the LFO stopped, channel 3 mode and DAC, and feedback. Where ours
  follows GPGX and ymfm does not, the streams leave the case out, and comments
  there name each one. In a one-off run with the delay of rule 8 removed, all
  eight algorithms matched exactly, so that delay is the only difference in them.
- SSG-EG, running tremolo and vibrato are compared with ymfm by correlation.
- `api/tests/sound_chips.rs` covers the bus, reset, snapshot and DC rules.
- The comparison with GPGX itself is by reading its source. Its code was not run
  against ours.

## Consequences

- PSG music and effects change pitch and noise colour in every game.
- The `scene` workload costs 0.7% more host instructions per frame (14.88M to
  14.99M) and still allocates nothing. Its picture checksums are unchanged.
- The GHZ tuning scores in `docs/genesis-audio-fidelity-log.md` were measured on
  the old chips, so they need a new baseline before they are used again.

## Known differences left in place

- The level of the PSG against the FM is as it was tuned. By calculation it is
  about 1.6 dB lower than in GPGX, before the filters.
- Vibrato depth uses the chip's shift formula (Nuked-OPN2, ymfm). It differs from
  GPGX's table by one least significant bit in 384 of 8192 entries.
- GPGX drops the ladder offset's constant part in its own high-pass. We never add
  it.
- GPGX steps timer B once per rendered block, and we step it every sample.
- Other chip types (YM3438, the integrated PSG variant) are not selectable.
