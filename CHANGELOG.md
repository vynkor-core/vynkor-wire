# Changelog

All notable changes to `vynkor-wire` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

## [Unreleased]

## [0.0.8] - 2026-12-08

### Added

- Protocol **1.10**: `Event.cursor` (field 5) and `Subscribe.since` (field 2) for cross-kernel event subscriptions (FND-10). A host kernel streams a bridged device kernel the events it subscribed to in store order, each stamped with an opaque `cursor`; after a reconnect the device sends the last cursor it applied as `since` and the host replays what it missed. Both fields are empty on ordinary plugin traffic; older peers ignore them.

### Changed

- **Breaking (Rust API):** `Event` and `Subscribe` have new fields; struct literals must add them (or use `..Default::default()`). Encoding of existing messages is unchanged; the golden frames are byte-identical.

## [0.0.7] - 2026-12-08

### Added

- `wire-conformance` binary behind the new `conformance` feature: a scripted fake kernel that runs nine behaviour scenarios against an SDK's conformance plugin (register, burst, disconnect, shutdown, large/fragmented, events during requests, slow handler, confirmation gate, frame MAC). Contract and scenarios: `docs/CONFORMANCE.md` (FND-04). Install with `cargo install vynkor-wire --features conformance --bin wire-conformance`. The library and the protocol are unchanged.

## [0.0.6] - 2026-12-06

### Added

- Protocol **1.9**: `ActionRequest.target_plugin` (field 7). Empty = route by action name as before; set = deliver to exactly that plugin or fail with `ACTION_NOT_FOUND`. Lets a caller pick one of several plugins that declare the same action (FND-01). Additive; an older kernel ignores it.
- `interfaces` module (`manifest` feature): a compiled-in catalog of named, versioned action sets from `interfaces/*.json` — `stt@1` and `tts@1` to start. `catalog()`, `lookup("stt@1")`, `interfaces_of(action)`, `check_implements(reference, declared)`.
- `InstallManifest` gains `implements` (interfaces the plugin claims; `validate_manifest` refuses an unknown interface or a missing action) and `uses` (optional dependencies, FND-02; parsed, not enforced).

### Changed

- **Breaking (Rust API):** `ActionRequest` has a new field; struct literals must add `target_plugin` (or use `..Default::default()`). Encoding of existing messages is unchanged; the golden frames are byte-identical.

## [0.0.5] - 2026-12-01

### Added

- Protocol **1.8**: `PermissionType` gains `PERMISSION_WIFI` (20), `PERMISSION_BLUETOOTH` (21), `PERMISSION_INPUT` (22), `PERMISSION_CAMERA` (23) and `PERMISSION_HOTKEY` (24), contiguous after 19 for the installer probe. `PROTOCOL_VERSION` is `"1.8"`. Additive; 1.5–1.7 peers are unaffected.
- Golden frames: `testdata/golden_frames.json` (wire bytes + expected decode, MAC vector, protobuf bytes + canonical JSON), generated and checked by `tests/golden.rs`. vynkor-sdk-cpp and vynkor-sdk-python vendor it and run the vectors in CI. Test-only; no API or wire change.

### Changed

- **Breaking (Rust API):** `prost` 0.13 → 0.14 and `prost-build` 0.13 → 0.14. Generated types now implement prost 0.14's `Message`; dependents must move to prost 0.14 together with this release.
- `zstd` 0.13 → 0.14, `nix` 0.31 → 0.32.

### Fixed

- `ActionResponseChunk` proto comment: a response stream ends with `SessionClose`, not with a second `ActionResponse` (comment-only; SDK vendored copies synced).

No framing or encoding change; protocol 1.8 only adds enum values.

## [0.0.4] - 2026-09-11

### Changed

- **F4**: Neutralized AI tool-calling framing in proto comments — `action_specs` described as "per-action capability descriptor" instead of "tool schema for the AI". No wire break, comment-only.
- **PERF-4**: CRC32 dedup in `write_frame_raw` — skip recompression when payload is unchanged (no compression, already compressed, or raw binary). Common path reuses `frame.crc32` from `build_frame`.

### Fixed

- Proto drift: SDK vendored copies (cpp, python) synced byte-identical.

## [0.0.3] - 2026-08-14

### Added

- Proto v1.6: device identity + versioning + `user_id` + tool schema (`ActionSpec`, `ActionRisk`, `DeviceInfo`, `DeviceState`).
- Manifest module (opt-in feature): `InstallManifest`, `validate_manifest`, `check_kernel_compatibility`.

## [0.0.2] - 2026-08-13

### Changed

- Proto v1.5: zero-value enum renumber — `ACTION_UNKNOWN = 0`, `COMMAND_UNKNOWN = 0`.
- Proto v1.4: five new `PermissionType` values (SECRETS, CLIPBOARD, LAUNCH, SCREEN, HOME).

## [0.0.1] - 2026-08-11

### Added

- Initial release: framing, MAC, socket defaults, protobuf types.
