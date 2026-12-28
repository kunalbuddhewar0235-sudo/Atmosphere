# Atomic Rust-only Android application cutover

## Rule

This branch is the single integration workspace for the all-at-once Android
application migration. It must produce one final cutover PR; it must not be
split into intermediate language-migration PRs. The existing implementation
is retained untouched as a rollback baseline until the new Rust application
is complete and validated.

Pinned compiler: **Rust 1.101.0**.

## Starting point

- Parent branch: `rust/phase-3.40-single-dso-title-session`
- Current verified parent commit: `efbbf7b835d910368c5c10d7498db79f5f0e7bb1`
- Current upstream integration PR: #477
- The parent contains a shared Rust NativeActivity/JNI DSO, guest title-session
  plumbing, and the corrected libnx KickoffPB counted-fence regression test,
  but it is not an atomic Rust-only application cutover.

## Verified baseline gaps

The parent tree still contains:

- A Kotlin `MainActivity.kt` of approximately 6,600 lines. It owns the current
  launcher, custom views, SAF pickers, persisted URI permissions, diagnostics,
  lifecycle orchestration, and controller/touch forwarding.
- A Kotlin `NativeVulkanProbe.kt` wrapper exposing a large JNI surface.
- Additional Kotlin runtime/presentation helpers.
- An active `app/src/main/cpp` CMake target containing the application Vulkan,
  package, guest runtime, shader and JNI implementation sources.
- CMake/Dynarmic/Boost dependencies in the active Android native build.
- A manifest where Kotlin `MainActivity`, not NativeActivity, is the
  `MAIN/LAUNCHER` component.

The Rust core already contains substantial equivalents for package parsing,
NCA/CNMT, guest memory, title sessions, Horizon IPC/SVC, NvDrv, Maxwell state,
shader IR/SPIR-V, Vulkan resources and guest scheduling. That does not make
the old Android launcher or native build graph dispensable yet.

## Rust implementation added on the atomic branch

The following platform paths are now implemented in Rust on the cutover branch:

- `android_package_intent.rs` reads a provider `content://` URI delivered to
  NativeActivity, opens it with Android `ContentResolver`, detaches an owned
  file descriptor, and inspects NSP/PFS0 or XCI on a dedicated Rust worker.
  Package parsing is performed through the safe `inspect_owned_file(File)`
  API; the package is not copied into a whole-file vector and no URI/path or
  key material is written to logs.
- `android_hid.rs` forwards Android keyboard/gamepad/D-pad and multi-touch
  events to the active Rust title HID state. The NativeActivity event loop
  clears window-relative touches on focus/window loss and resets per-device
  hat-axis transition state when the title session changes.
- The NativeActivity manifest accepts the standard octet-stream and Nintendo
  NSP/XCI content MIME types. The Kotlin `MainActivity` remains the installed
  launcher while the atomic cutover is incomplete.

These changes are bounded ingress/input building blocks, not the completed
application migration. They do **not** yet provide the Rust-rendered library
UI, persisted SAF Games/Updates/DLC tree picker, authenticated key import,
title launch controls, or replacement of the active CMake/C++ application
build. No game launch or physical package-provider verification is claimed.

## Atomic cutover acceptance

The final change is blocked until all of the following are true in the same
branch head:

1. Rust NativeActivity is the only shipped `MAIN/LAUNCHER` entry point.
2. Rust owns a functional rendered launcher/game-library UI and all visible
   app state; no Kotlin or Java implementation is packaged.
3. Rust owns document selection, persisted SAF access, file-descriptor
   lifetimes, package/key ingress, cancellation and background parsing.
4. Rust owns controller, keyboard, D-pad, pointer and multi-touch forwarding.
5. Rust calls the guest runtime directly in-process. No Java JNI wrappers,
   application JNI exports, cross-language FFI adapters or duplicate DSO
   runtime/session registries remain.
6. The active Android build no longer invokes CMake, the NDK C/C++ compiler,
   Dynarmic's C++ build, or Boost. The pinned Rust toolchain builds and packages
   the application.
7. The existing Vulkan/guest GPU submission and fence-retirement path remains
   connected to presentation, and 16:9/native-resolution behavior is preserved.
8. The complete host suite, strict formatting/Clippy, Rust 1.101.0 Android
   ARM64 build, APK inspection and physical Nothing Phone 3a launch checks pass.
9. Only after all gates pass may the final manifest/build cutover disable the
   legacy application. The legacy rollback snapshot must remain unmodified.

## Gate

Run:

```sh
python3 scripts/check_atomic_rust_app_cutover.py
```

The gate is intentionally expected to fail on the starting commit. It must be
made a required CI check only as part of the final atomic cutover, when the
Rust replacement has reached feature/build parity.

## Launcher UI implementation slice

Commit `032bf0313d30066ecf20d09c3e0115bf9adf601e` adds the first Rust-owned
launcher screen to `peanuts-graphics-core`:

- egui 0.33 with pinned `egui-ash-renderer` 0.11.0 is rendered inside the
  existing Android Vulkan swapchain render pass.
- Library, Updates, DLC and Settings navigation is owned by Rust.
- Android touch pointer events and navigation keys feed egui when no title
  session owns input; active title input continues through the Rust HID path.
- The UI content is constrained to a centered 16:9 viewport.
- Renderer resources are destroyed before swapchain/render-pass replacement.
  Managed texture frees are delayed until the previous frame fence is signaled.

This is an initial visible UI layer, not the final launcher cutover. Updates and
DLC pages remain informational placeholders. SAF folder grants, package
installation, authenticated title launch, persistent library metadata, and the
atomic removal of Kotlin/Java/CMake remain outstanding. The NativeActivity
still uses the existing application packaging path as a rollback-compatible
integration stage.

The initial full runtime workflow was started on the UI source commit while
the dependency lock refresh was running. Its result must be evaluated against
the exact commit SHA it tested; the lock-refresh bot commit itself is not proof
of a successful host or ARM64 build.


## Rust SAF tree-grant and package-library backend

The next backend slice is committed in android_saf.rs:

- Distinct Games, Updates and DLC tree roles are stored using Android
  SharedPreferences keys; no provider URI is written to logs.
- An incoming tree URI is accepted only when Android marks it as a tree URI
  and its launch flags include a readable, persistable grant. The implementation
  calls takePersistableUriPermission before saving URI metadata.
- Startup restoration cross-checks each saved URI against
  ContentResolver.getPersistedUriPermissions(); revoked or stale entries are
  removed rather than silently reused.
- Directory enumeration uses DocumentsContract and ContentResolver.query,
  caps provider traversal at 4,096 immediate children, and returns only NSP/XCI
  candidates with bounded names and opaque document IDs.
- A selected package document is opened through
  DocumentsContract.buildDocumentUriUsingTree and
  ContentResolver.openFileDescriptor; detachFd transfers an owned Rust
  descriptor to the existing bounded package parser. No path conversion or
  whole-package byte-vector copy is used.
- Host tests cover role separation, extension filtering, grant-flag validation,
  name bounds and document-ID bounds.

**Picker-return integration remains intentionally blocked.** Android's platform
NativeActivity implementation does not override onActivityResult, and the NDK
ANativeActivityCallbacks table does not include an activity-result callback.
Therefore, a Rust startActivityForResult(ACTION_OPEN_DOCUMENT_TREE) call would
launch the picker but give the Rust event loop no supported way to obtain the
returned URI. The manifest currently accepts a directory tree URI shared
directly by a compatible provider as launch data; it does not claim to provide
a complete in-app folder picker. The remaining picker bridge requires a
supported Activity result callback owner, which must be resolved without
reintroducing an application Kotlin/Java implementation into the final cutover.


## SAF library snapshot in the Rust launcher

The Rust NativeActivity startup worker now restores the Games/Updates/DLC
folder grants, enumerates bounded NSP/XCI candidates off the Vulkan/UI thread,
and sends an immutable shared snapshot to egui. The three tabs display their
own connected/read-only states, package names and provider-reported sizes.
Provider errors stay scoped to the corresponding folder. Enumeration is
bounded to 1,024 immediate children per folder and the snapshot is shared by
`Arc` so swapchain/UI recreation does not duplicate the provider listing.

This exposes the SAF library listing in the rendered Rust UI. It does not add a
working in-app folder picker: Android platform NativeActivity has no
`onActivityResult` override/native callback, so a returned
`ACTION_OPEN_DOCUMENT_TREE` URI cannot be consumed by the NDK event loop.
The Rust code persists only tree URIs already delivered as launch data with a
persistable read grant. Package rows are currently metadata listings; the UI
does not claim package installation, update/DLC mounting or authenticated game
launch.


## SAF library package-row inspection

The launcher package rows now dispatch a bounded file inspection action.
Selecting an NSP/XCI row transfers only its validated opaque document ID and
role to a Rust worker. The worker revalidates the persisted provider grant,
opens the document through ContentResolver, detaches the provider-owned file
descriptor, and passes it directly to the existing positional-read package
parser. Logs contain only the folder role and structural package metadata;
document IDs, content URIs and filesystem paths are not logged. This is
structural inspection only, not NCA decryption, installation, rights handling,
update/DLC mounting or authenticated title launch.
