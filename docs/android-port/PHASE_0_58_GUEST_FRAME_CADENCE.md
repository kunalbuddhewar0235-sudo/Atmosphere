# Phase 0.58 — Guest-owned frame cadence accumulator

## Goal

Preserve a game's rational target frame rate independently of Android's
display refresh. The host display is a presentation clock; it must not rewrite
the guest simulation/render cadence.

## Implementation

`GuestFrameCadenceAccumulator` accepts:
- guest FPS numerator and denominator (for example, 30000/1001);
- measured host refresh in milli-Hz (for example, 59940 or 120000).

The caller invokes `onHostVsync()` once per observed host refresh. The
accumulator returns the number of guest frame deadlines that elapsed in that
interval. Fractional ratios are carried forward rather than rounded, avoiding
long-term drift. If more than one guest deadline elapses during one host
refresh, the caller must keep the newest completed frame for display while
leaving guest simulation accounting to the guest scheduler.

## Tests

Host-native tests cover:
- 30 FPS on 120 Hz (four refreshes per guest frame);
- 60 FPS on 120 Hz (two refreshes per guest frame);
- 60 FPS on 60 Hz;
- 50 FPS on 60 Hz (fractional cadence);
- 30000/1001 FPS on 120 Hz;
- 60 FPS on 59.94 Hz;
- invalid profiles and reset/unconfigured behavior.

## Explicit limitations

This is a tested timing primitive, not a connected game scheduler. The current
runtime still lacks an authoritative Horizon/NVN guest frame producer, guest
CPU execution, and live game render-target/cadence discovery. Do not feed it
Android benchmark frame intervals and label them guest frames. Do not use it
to synthesize guest frames, alter guest clocks, force FPS unlocks, or change
native resolution. Integration is blocked until the guest execution owner
supplies verified frame-boundary events and the title's actual cadence.

## Next integration gate

Identify the authoritative guest frame boundary and title cadence source,
then wire this accumulator to that guest scheduler and the actual Vulkan
presentation owner. Keep guest simulation, GPU completion, and Android
presentation as separately measured events.
