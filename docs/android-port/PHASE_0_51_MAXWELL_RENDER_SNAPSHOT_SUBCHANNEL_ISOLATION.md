# Phase 0.51 — render-state snapshot subchannel isolation

## Regression

Add a deterministic B197 regression for render-state isolation across subchannels. The test emits draws on subchannel 0 and subchannel 1, then updates subchannel 0 again. Each draw must retain the target-width value observed at its own trigger.

## Assertions

- Draw 1 captures subchannel 0 target width 1920.
- Draw 2 captures subchannel 1 target width 1280.
- Draw 3 captures the later subchannel 0 target width 1600.
- Earlier snapshots remain unchanged after later writes.

This exercises the existing Maxwell B-state apply path with its render-state sidecar. It does not infer render-target formats/layouts, create Vulkan attachments, translate shaders, resolve guest GPU mappings, or submit Switch GPU work.
