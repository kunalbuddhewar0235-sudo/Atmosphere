# Phase 0.50 — Native guest resolution and frame-cadence contract

## Scope

This phase introduces a host-testable contract that keeps guest rendering mode
separate from Android presentation mode. It is a design/validation boundary,
not an NVN implementation and not evidence that Switch games can currently run.

## Ownership

- Guest profile owns render-target width/height, target frame cadence, dynamic
  resolution state, and handheld/docked selection.
- Android host profile owns swapchain extent and active display refresh rate.
- Host surface dimensions and refresh rate must not rewrite guest dimensions
  or guest frame cadence.

## Frame cadence

The contract expresses display refreshes per guest frame as a reduced rational
number. At 120 Hz, 30 FPS is 4/1 and 60 FPS is 2/1. A 50 FPS target is 12/5;
it must not be rounded to 60 or 120 FPS. A later frame scheduler must use a
phase accumulator / presentation timing policy to realize fractional ratios.

## Explicit non-goals

- No guessed Switch docked/handheld mode selection.
- No invented NVN render-target formats, viewport/scissor state, or dynamic
  resolution rules.
- No forced upscaling, frame generation, FPS unlock, or guest clock changes.
- No claim of native game execution or performance.
- No swapchain/render-target implementation in this phase.

## Next evidence required

Before wiring this contract into a real renderer, capture verified NVN evidence
for render-target dimensions/formats, viewport/scissor, guest GPU timestamps,
and game mode transitions. Keep guest render-target allocation distinct from
the Android swapchain and add recreation tests when those structures exist.
