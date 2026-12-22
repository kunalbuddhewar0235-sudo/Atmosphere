# Gameplay input ingress groundwork

## Implemented

- Each authenticated NSP title session owns a bounded Rust input state.
- Android gamepad and D-pad key events are translated into the Switch `NpadButton` bit positions (sticks 4–5, shoulders/triggers 6–9, plus/minus 10–11, D-pad 12–15, face buttons 0–3).
- Android joystick axes are normalized to signed 16-bit stick values; trigger axes are normalized to 0..32767.
- Multi-touch pointer updates are normalized against the input surface and retained as up to 16 active contacts.
- Host input sources are isolated by Android device ID, limited to eight active devices, and removed when Android reports a disconnect. At this stage the host sources aggregate into one active guest Npad slot; independent Player1–Player8 assignment is not yet implemented.
- Kotlin forwards key/gamepad, joystick, and SurfaceView touch updates through JNI and the C ABI into the Rust title session. Key and generic-motion events still continue through Android's normal dispatch path.
- Rust publishes input into the Switch 0x40000 HID shared-memory layout: TouchScreen at 0x400, Npad[0] FullKey at 0x9A28 and SystemExt at 0xAE08. Only the current ring entry and index/count fields are copied into each guest mapping.
- The sm: named-port lookup, synchronous HIPC/CMIF session messages, CMIF domain conversion and child-object routing are connected for a bounded SM/HID service subset. HIPC pointer-buffer decoding is bounded and used by Npad-ID selection.
- hid / hid:sys lookup, applet-resource creation, GetSharedMemoryHandle, ActivateTouchScreen, Npad activation/style commands, Npad-ID selection, per-Npad update-event handles and touchscreen-resolution commands are handled.
- MapSharedMemory (0x13) and UnmapSharedMemory (0x14) map the process-owned HID shared-memory object into guest GuestMemory.
- Input snapshots are consumed on the guest scheduler path; touch Start/End markers are retired after publication.

## Deliberate boundary

This is a bounded first guest-visible HID/IPC implementation, not the complete Switch IPC/HID subsystem. It supports synchronous HIPC/CMIF request/control messages, one-level CMIF domain objects, the SM sm: lookup path, common HID applet-resource commands, and the standard shared-memory mapping SVCs. It does not implement TIPC, domain input-object transfer, send/receive/exchange buffers, asynchronous IPC, ReplyAndReceive, the complete HID/HID:sys command catalogue, HID event families beyond basic Npad style-update events, six-axis motion, battery data or keyboard/mouse rings. Unsupported commands fail closed.

The current MainActivity remains the launcher and the authenticated title loop remains CPU-slice-only. The parallel Rust NativeActivity is still a non-launcher shell and still has no game-frame submission path. This change connects the Android-to-Rust input leg, not a playable title.

## Next runtime integration

1. Complete the broader Horizon service registry, TIPC, descriptor/user-buffer and async IPC paths.
2. Add HID event handles, full Npad/HID:sys commands, six-axis sensors and keyboard/mouse shared-memory rings.
3. Connect title launch through complete NPDM/NSO/relocation and Horizon process semantics.
4. Complete Maxwell/NVN shader translation, Vulkan command submission, swapchain presentation and audio before claiming gameplay.

No new test cases are added. CI remains a production build/package/symbol verification pipeline; successful CI does not prove device input or gameplay.
