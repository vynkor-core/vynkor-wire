# vynkor-wire

[![crates.io](https://img.shields.io/crates/v/vynkor-wire.svg)](https://crates.io/crates/vynkor-wire)
[![docs.rs](https://img.shields.io/badge/docs.rs-vynkor--wire-blue)](https://docs.rs/vynkor-wire)
[![CI](https://github.com/vynkor-core/vynkor-wire/actions/workflows/ci.yml/badge.svg)](https://github.com/vynkor-core/vynkor-wire/actions/workflows/ci.yml)

Shared wire-protocol crate for [Vynkor](https://github.com/vynkor-core/vynkor):
frame framing, frame authentication, socket-path defaults, and the generated
Protobuf types. This is the protocol surface the Vynkor kernel and its SDKs
both build on, so a plugin author can depend on `vynkor-wire` alone instead
of pulling in the whole kernel crate.

## What's inside

- `framing` — frame read/write over an async stream (`write_frame`,
  `write_frame_raw`, `read_frame`, `read_frame_with_timeout`), fragmentation
  (`FragmentHeader`, `parse_frag_header`), and the wire constants
  (`MAX_PAYLOAD_SIZE`, `COMPRESS_THRESHOLD`, `FLAG_MAC_PRESENT`,
  `FLAG_COMPRESSED`, `FLAG_RAW_BINARY`, `FLAG_FRAGMENTED`).
- `mac` — HMAC-SHA256 frame authentication (`derive_session_key`,
  `compute_tag`, `verify_tag`).
- `socket` — default Unix socket path resolution (`default_socket_path`,
  `default_private_dir`), matching the kernel's `$XDG_RUNTIME_DIR` →
  `/run/user/<uid>` → `~/.local/state/vyn/run` fallback order.
- `proto::vynkor` — protobuf types generated from `proto/vynkor_protocol.proto`
  at build time via `prost-build`.
- `manifest` *(opt-in)* — plugin-manifest parsing/validation (`InstallManifest`,
  `validate_manifest`, `check_kernel_compatibility`), the single implementation
  shared by the kernel and vynm. Enable with `features = ["manifest"]`; off by
  default so SDK consumers compile neither serde nor serde_json nor semver.
- `WireError` — the protocol-level error type returned by `framing` and
  `mac` functions.

## Who uses this

- The `vynkor` kernel (path dependency, re-exports/wraps this crate's API
  so kernel call sites see no behavior change).
- `vynkor-sdk` (Rust), via the published crates.io version.

C++ and Python SDKs can't depend on a Cargo crate directly — they vendor a
copy of `proto/vynkor_protocol.proto` instead; see
[`vynkor-sdk-cpp`](https://github.com/vynkor-core/vynkor-sdk-cpp) and
[`vynkor-sdk-python`](https://github.com/vynkor-core/vynkor-sdk-python).

### Golden frames

`testdata/golden_frames.json` pins codec behavior, not just the `.proto`
text: wire bytes with their expected decode (flags, target, payload, MAC
validity, fragment header, error kind), an HKDF/HMAC vector, and protobuf
`Envelope` bytes with their canonical proto3 JSON. `tests/golden.rs`
generates it and fails when it is stale (`VYNKOR_BLESS=1 cargo test --test
golden` rewrites it). Both non-Rust SDKs vendor it byte-identical as
`tests/golden/golden_frames.json` and run every vector through their own
codec; `scripts/sync-proto.sh` copies it and the `proto-sync` workflow
checks for drift.

### Behaviour: `wire-conformance`

Golden frames check bytes; `wire-conformance` (feature `conformance`)
checks behaviour. It is a fake kernel that starts an SDK's conformance
plugin and runs nine scenarios at it: disconnect, shutdown, a 1000-request
burst, fragmented and compressed 900 KiB requests, events during requests,
a slow handler, the confirmation gate and frame MACs. Each SDK runs it in
CI. Contract and scenarios: [docs/CONFORMANCE.md](docs/CONFORMANCE.md).

```sh
cargo install vynkor-wire --features conformance --bin wire-conformance
wire-conformance -- python examples/conformance_plugin.py
```

## Protocol versioning

The wire protocol version lives in two places that must stay in sync:

- the `// v 1.x` header comment in `proto/vynkor_protocol.proto`, and
- `vynkor_wire::PROTOCOL_VERSION` (a `&str` exported from `src/lib.rs`).

**v1.6** (D-01, 2026-08-14) adds device identity + versioning + `user_id` +
the AI tool schema, one additive bump: `PluginRegister` gains `device_id`,
`os` (`DeviceOs`), `arch`, `os_version`, `capabilities[]`, `protocol_version`
(semver), `user_id`; `PluginManifest` gains `platforms[]` and `action_specs[]`
(`ActionSpec { name, description, params_schema, risk, requires_confirmation }`
+ `ActionRisk`); new `DeviceInfo { device_id, os, arch, os_version,
capabilities, last_seen, state }` + `DeviceState` for registry/discovery.
Shipped as **0.2.3** (patch — additive per the rule above), **published to
crates.io 2026-08-14**. The kernel continues to consume published 0.2.2 until
D-03 wires the fields up (then bumps the requirement to 0.2.3 — no
`[patch.crates-io]` override needed); vendored SDK copies re-synced
byte-identical.

**v1.4** adds five `PermissionType` values — 15 through 19:
`PERMISSION_SECRETS`, `PERMISSION_CLIPBOARD`, `PERMISSION_LAUNCH`,
`PERMISSION_SCREEN`, `PERMISSION_HOME` — covering the planned
`secrets`/`clipboard`/`launcher`/`screenshot`/`home` plugins. The values
stay contiguous because the kernel's `known_permissions()` probe
(`vynkor/src/marketplace/installer.rs`) walks enum codes and stops after 4
consecutive misses — a gap ≥4 silently rejects installs of any plugin
declaring a later value.

**v1.8** continues them contiguously at 20 through 24:
`PERMISSION_WIFI`, `PERMISSION_BLUETOOTH`, `PERMISSION_INPUT`,
`PERMISSION_CAMERA`, `PERMISSION_HOTKEY` — for the `wifi`, `bluetooth`,
`input` plugins, webcam capture and the hotkey plugin (which used
`PERMISSION_SYSTEM` until now). A kernel built against an older crate
does not know them, so plugins declaring them need a kernel that consumes
this release.

**v1.9** adds `ActionRequest.target_plugin`: route to exactly one
provider when several plugins declare the same action. Which plugin
serves an action normally comes from the kernel config
(`providers: { stt: speech }`); the names it groups are the
**interfaces** in `interfaces/*.json` (`stt@1`, `tts@1`), compiled into the
`manifest` feature's `interfaces` module and claimed by a plugin with
`"implements": ["stt@1"]`.

**v1.10** adds `Event.cursor` and `Subscribe.since` for cross-kernel
events: a host kernel streams a bridged device kernel its subscribed
events in store order, each with an opaque cursor, and resumes from the
device's `since` after a reconnect. Plugins never set or see either field.

**0.2.4** (V-01, 2026-08-21) ships the opt-in `manifest` module — no proto
change, header and `PROTOCOL_VERSION` untouched, **published to crates.io
2026-08-21**. The kernel keeps consuming 0.2.3 until V-02 switches
`loader.rs` to `vynkor_wire::manifest` (then bumps the requirement to 0.2.4 —
no `[patch.crates-io]` override needed).

Crate version tracks the wire protocol. Additive changes (new enum values,
new optional fields) bump the **patch** (`0.2.0 → 0.2.1`); breaking wire
changes bump the **minor** (`0.2.x → 0.3.0`). Both the proto header and
`PROTOCOL_VERSION` are bumped in the same commit as `Cargo.toml`.

### Releasing a new version

1. Bump `version` in `Cargo.toml`, `PROTOCOL_VERSION` in `src/lib.rs`, and
   the `// v 1.x` header in `proto/vynkor_protocol.proto` — one commit.
2. Re-sync the vendored proto copies in `vynkor-sdk-python/proto/` and
   `vynkor-sdk-cpp/proto/` (byte-identical), and regenerate the Python
   binding via the kernel's `scripts/gen_proto_python.py`. The kernel's
   `tests/unit/test_proto_sync.rs` (R8-05) guards all three copies and the
   `pb2` marker check. If framing or the proto changed, re-bless the golden
   frames and sync them too (`scripts/sync-proto.sh` does both copies).
3. `cargo publish` from this directory (requires a crates.io token in
   `~/.cargo/credentials.toml`).
4. Update dependents: `vynkor-sdk` (Rust) bumps its `vynkor-wire`
   requirement, and the `vynkor` kernel drops its `[patch.crates-io]`
   override once the new version is on crates.io.

## MSRV

Rust 1.85.0.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
