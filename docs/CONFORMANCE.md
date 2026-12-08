# SDK conformance (FND-04)

`wire-conformance` is a scripted fake kernel. It starts a plugin built with
an SDK, plays scenarios at it over a Unix socket and reports what the plugin
did. It checks the behaviour every SDK must share: disconnects, bursts,
fragments, events during requests, slow handlers, the confirmation gate and
frame MACs. Byte-level framing is covered separately by
`testdata/golden_frames.json`.

An SDK counts as supported when its conformance plugin passes every
scenario in its CI.

## Running

```sh
cargo install vynkor-wire --features conformance --bin wire-conformance
wire-conformance --list
wire-conformance -- <plugin command> [args...]
wire-conformance --only burst --only mac -- python examples/conformance_plugin.py
```

Each scenario starts the plugin afresh with `VYN_SOCKET_PATH` set to the
harness's socket (`VYN_JWT_SECRET` only in `mac`). The last lines of the
plugin's output are printed under a failure. Exit status: 0 when all
selected scenarios pass, 1 when one fails, 2 on a usage error.

The SDKs' plugins: `vynkor-sdk` `examples/conformance_plugin.rs`,
`vynkor-sdk-python` `examples/conformance_plugin.py`, `vynkor-sdk-cpp`
`examples/conformance_plugin.cpp`.

## The plugin contract

Build the plugin on the SDK's concurrent handler and register as
**`conformance-echo`** with protocol `1.x`. Declare:

| Action | Params | Answer |
|--------|--------|--------|
| `echo` | anything | the params, byte for byte |
| `slow` | `{"ms": N}` | after N ms: `{"slept": N}` |
| `event_count` | `{}` | `{"count": <events received so far>}` |
| `request_conformance`, `confirm_conformance` | | the SDK's confirmation gate for op `conformance`, confirm allowlist `["conformance-confirmer"]`, executor returns the stored params unchanged |

In `on_init`, subscribe to `conformance.tick`. Count every delivered event.
Exit non-zero when the kernel connection is lost and 0 on `PluginShutdown`,
the way a real plugin's `main` must.

## Scenarios

| Name | Passes when |
|------|-------------|
| `register` | the first message is `PluginRegister` with id `conformance-echo`, protocol `1.x` and all the actions above |
| `burst` | 1000 `echo` requests written back to back are all answered once, each with its own params (any order) |
| `disconnect` | with a 10 s `slow` in flight, the harness closes the socket; the plugin exits **non-zero within 2 s**, without waiting for the handler |
| `shutdown` | `PluginShutdown` makes the plugin exit **0** within 3 s |
| `large` | a 900 KiB request sent as 32 KiB `FLAG_FRAGMENTED` frames 5 ms apart, then the same request as one zstd-compressed frame, are both echoed intact |
| `events` | after the plugin's `Subscribe`, 500 `conformance.tick` events interleaved with 500 `echo` requests: every request answered, then `event_count` reaches exactly 500 |
| `slow-handler` | a 1.5 s `slow` request followed by 20 `echo` requests: all echoes answered before `slow`, and within its 1.5 s |
| `confirmation` | `request_conformance` returns a `pending_id`; `confirm_conformance` from `intruder` fails with an error containing `permission denied` and does not consume it; from `conformance-confirmer` it returns the stored params; a second confirm fails |
| `mac` | with `VYN_JWT_SECRET` set and a session nonce in the ack, 100 echoes round-trip and every plugin frame carries a valid HMAC tag |

Every scenario that leaves the plugin running ends with one more `echo`, so a
plugin that survived but stopped answering fails too.

## Differences from the first design

FOUNDATION.md listed six scenarios. Three changed after checking the
protocol and the SDKs:

- **Fragments:** a reassembled message is capped at 1 MiB
  (`MAX_PAYLOAD_SIZE`, docs/FRAMING.md), so `large` uses 900 KiB, not 4 MiB.
- **Order:** concurrent handlers answer in completion order, so `burst`
  checks that every request is answered once with the right data, not the
  order of the answers.
- **Timeouts:** "request timeout, late response dropped" is caller-side
  behaviour. The concurrent handlers of the three SDKs have no outgoing call
  from inside a handler, so it is not testable the same way in all of them.
  `slow-handler` checks the provider side instead: a slow action does not
  hold up the others.
- **Confirmation status:** all three gates answer an unauthorised confirm
  with `ACTION_ERROR` and a `permission denied: …` message, not
  `ACTION_PERMISSION_DENY`. The scenario pins that shared behaviour.
