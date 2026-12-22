# Gameplay input ingress groundwork

## Implemented

- Each authenticated NSP title session owns a bounded Rust input state.
- Android gamepad and D-pad key events are translated into the Switch `NpadButton` bit positions (sticks 4–5, shoulders/triggers 6–9, plus/minus 10–11, D-pad 12–15, face buttons 0–3).
- Android joystick axes are normalized to signed 16-bit stick values; trigger axes are normalized to 0..32767.
- Multi-touch pointer updates are normalized against the input surface and retained as up to 16 active contacts.
- Host input devices are isolated by Android device ID, limited to eight active devices, and removed when Android reports a disconnect.
- Kotlin forwards key/gamepad, joystick, and SurfaceView touch updates through JNI and the C ABI into the Rust title session. Key and generic-motion events still continue through Android's normal dispatch path.
- Rust exposes a per-title input snapshot for the next HID service adapter.

## Deliberate boundary

This is host input ingress, not yet the Switch hid / hid:sys implementation. It does not allocate the guest-visible 0x40000 HID shared-memory region, write the Switch ring-LIFO structures, implement HID HIPC/TIPC commands or event handles, or expose input to a guest title. No claim of in-game controller support or touch gameplay is made yet.

The current MainActivity remains the launcher and the authenticated title loop remains CPU-slice-only. The parallel Rust NativeActivity is still a non-launcher shell and still has no game-frame submission path. This change connects the Android-to-Rust input leg, not a playable title.

## Next runtime integration

1. Implement process-owned Horizon HID service objects and their HIPC/TIPC command dispatch.
2. Build the exact Switch shared-memory layout/ring buffers and publish Rust input snapshots with correct sampling counters and synchronization.
3. Connect HID event handles and guest polling/SVC paths.
4. Connect authenticated title scheduling, GPU command processing, shader translation and Vulkan frame submission before claiming gameplay.

No new test cases are added. CI remains a production build/package/symbol verification pipeline; successful CI does not prove device input or gameplay.
