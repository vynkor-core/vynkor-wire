# vynkor-wire

The protocol of [Vynkor](https://vynkor.win): message frames, their signatures, the default
socket path and the generated Protobuf types. The kernel and the Rust SDK are built on this
crate; the Python and C++ SDKs carry a copy of its `.proto` and pass the same tests.

[![crates.io](https://img.shields.io/crates/v/vynkor-wire.svg)](https://crates.io/crates/vynkor-wire)
[![docs.rs](https://img.shields.io/badge/docs.rs-vynkor--wire-blue)](https://docs.rs/vynkor-wire)
[![CI](https://github.com/vynkor-core/vynkor-wire/actions/workflows/ci.yml/badge.svg?branch=develop)](https://github.com/vynkor-core/vynkor-wire/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20or%20Apache--2.0-blue)](#license)

> Writing a plugin? Take an SDK: [Rust](https://github.com/vynkor-core/vynkor-sdk), [Python](https://github.com/vynkor-core/vynkor-sdk-python) or
> [C++](https://github.com/vynkor-core/vynkor-sdk-cpp). This crate is for the kernel, for SDKs and for a new language.

[Frame format](https://github.com/vynkor-core/vynkor/blob/develop/docs/FRAMING.md) ·
[Compatibility](https://github.com/vynkor-core/vynkor/blob/develop/docs/COMPATIBILITY.md) ·
[Changelog](CHANGELOG.md) ·
[Conformance tests](docs/CONFORMANCE.md)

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

- The `vynkor` kernel.
- `vynm`, for plugin manifests.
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

What each version added is in [CHANGELOG.md](CHANGELOG.md). Permission numbers stay contiguous:
an old installer stops looking after a gap.

Crate version tracks the wire protocol. Additive changes (new enum values,
new optional fields) bump the **patch**; breaking wire changes bump the **minor**. Both the proto header and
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

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
