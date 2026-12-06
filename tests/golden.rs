//! Golden frames: `testdata/golden_frames.json` holds wire bytes plus the
//! decode every SDK must produce from them. This test owns the file — it
//! rebuilds every vector from code and fails if the committed file differs;
//! `VYNKOR_BLESS=1 cargo test --test golden` rewrites it. vynkor-sdk-cpp and
//! vynkor-sdk-python vendor a byte-identical copy (scripts/sync-proto.sh) and
//! run the same vectors through their own codecs.
//!
//! zstd output is encoder-specific, so compressed vectors are the one
//! exception: their stored wire bytes are kept as long as they still decode
//! to the expected plaintext, and only regenerated when missing.

use std::io::Cursor;
use std::path::PathBuf;

use prost::Message;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use vynkor_wire::framing::{
    parse_frag_header, read_frame, serialize_header, target_as_str, write_frame_raw, Frame,
    FLAG_COMPRESSED, FLAG_FRAGMENTED, FLAG_MAC_PRESENT, FLAG_RAW_BINARY, MAX_PAYLOAD_SIZE,
};
use vynkor_wire::mac::{compute_tag, derive_session_key, verify_tag};
use vynkor_wire::proto::vynkor::{
    envelope::Payload, ActionRequest, ActionResponse, ActionStatus, DeviceOs, Envelope, ErrorCode,
    ErrorMessage, Ping, PluginRegister, PluginRegisterAck,
};
use vynkor_wire::WireError;

const MAGIC: u16 = 0x5652;
const FORMAT_VERSION: u64 = 1;

const MAC_SECRET: &[u8] = b"golden-jwt-secret";
const MAC_NONCE: [u8; 16] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
];
const MAC_PLUGIN_ID: &str = "weather";

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/golden_frames.json")
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    assert!(s.len() % 2 == 0, "odd hex length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("bad hex"))
        .collect()
}

fn sha256_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

fn target_bytes(target: &str) -> [u8; 32] {
    let mut t = [0u8; 32];
    let b = target.as_bytes();
    t[..b.len().min(32)].copy_from_slice(&b[..b.len().min(32)]);
    t
}

fn plain_frame(target: &str, flags: u16, payload: &[u8]) -> Frame {
    Frame {
        magic: MAGIC,
        flags,
        length: payload.len() as u32,
        target: target_bytes(target),
        crc32: crc32fast::hash(payload),
        payload: payload.into(),
        mac: None,
    }
}

/// Encode through the crate's own writer: MAC (if any) over the plaintext
/// header + payload, then compression when the payload qualifies.
fn encode(target: &str, flags: u16, payload: &[u8], key: Option<&[u8; 32]>) -> Vec<u8> {
    let mut frame = plain_frame(target, flags | key.map_or(0, |_| FLAG_MAC_PRESENT), payload);
    if let Some(key) = key {
        frame.mac = Some(compute_tag(key, &serialize_header(&frame), payload));
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let mut out = Vec::new();
    rt.block_on(write_frame_raw(&mut out, &frame)).unwrap();
    out
}

fn decode(wire: &[u8]) -> Result<Frame, WireError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(read_frame(&mut Cursor::new(wire)))
}

fn session_key() -> [u8; 32] {
    derive_session_key(MAC_SECRET, &MAC_NONCE, MAC_PLUGIN_ID)
}

fn payload_expect(payload: &[u8]) -> Value {
    if payload.len() <= 256 {
        json!({ "payload_hex": hex(payload) })
    } else {
        json!({ "payload_len": payload.len(), "payload_sha256": sha256_hex(payload) })
    }
}

/// One decodable frame vector. `expect.flags` is the in-memory flags after
/// decode (FLAG_COMPRESSED stripped); `mac_valid` is the result of verifying
/// the tag with `mac_vectors[0].session_key_hex` over the plaintext header.
fn ok_vector(
    name: &str,
    about: &str,
    wire: Vec<u8>,
    target: &str,
    flags: u16,
    payload: &[u8],
    mac_valid: Option<bool>,
) -> Value {
    let mut expect = json!({ "ok": true, "flags": flags, "target": target });
    let obj = expect.as_object_mut().unwrap();
    for (k, v) in payload_expect(payload).as_object().unwrap() {
        obj.insert(k.clone(), v.clone());
    }
    if let Some(valid) = mac_valid {
        obj.insert("mac_valid".into(), json!(valid));
    }
    if flags & FLAG_FRAGMENTED != 0 {
        let fh = parse_frag_header(payload).expect("fragment header");
        obj.insert(
            "fragment".into(),
            json!({
                "fragment_id": fh.fragment_id,
                "sequence": fh.sequence,
                "total": fh.total,
                "stream_id": fh.stream_id,
                "chunk_hex": hex(&payload[10..]),
            }),
        );
    }
    json!({ "name": name, "about": about, "wire_hex": hex(&wire), "expect": expect })
}

fn err_vector(name: &str, about: &str, wire: Vec<u8>, error: &str) -> Value {
    json!({ "name": name, "about": about, "wire_hex": hex(&wire), "expect": { "ok": false, "error": error } })
}

fn envelope(id: &str, sender: &str, payload: Payload) -> Envelope {
    Envelope {
        message_id: id.into(),
        timestamp: 1_700_000_000_000,
        sender_id: sender.into(),
        payload: Some(payload),
    }
}

/// Protobuf vectors: `bytes_hex` is the Envelope encoding, `json` its
/// canonical proto3 JSON (lowerCamelCase, 64-bit ints as strings, bytes as
/// base64, enums by name, defaults omitted). Fields are set in ascending
/// field-number order with no unknowns or maps, so every conforming encoder
/// must produce exactly `bytes_hex` again.
fn proto_vectors() -> Vec<(&'static str, Envelope, Value)> {
    vec![
        (
            "ping",
            envelope(
                "m-1",
                "kernel",
                Payload::Ping(Ping {
                    timestamp: 1_700_000_000_000,
                }),
            ),
            json!({"messageId": "m-1", "timestamp": "1700000000000", "senderId": "kernel",
                   "ping": {"timestamp": "1700000000000"}}),
        ),
        (
            "action_request",
            envelope(
                "m-2",
                "phone",
                Payload::ActionRequest(ActionRequest {
                    action_id: "a-1".into(),
                    action: "get_weather".into(),
                    params_json: br#"{"city":"Tashkent"}"#.to_vec(),
                    timeout_ms: 5000,
                    streaming: true,
                    caller_plugin_id: "phone".into(),
                    target_plugin: String::new(),
                }),
            ),
            json!({"messageId": "m-2", "timestamp": "1700000000000", "senderId": "phone",
                   "actionRequest": {"actionId": "a-1", "action": "get_weather",
                                     "paramsJson": "eyJjaXR5IjoiVGFzaGtlbnQifQ==",
                                     "timeoutMs": 5000, "streaming": true,
                                     "callerPluginId": "phone"}}),
        ),
        (
            "action_response_quota",
            envelope(
                "m-3",
                "ai",
                Payload::ActionResponse(ActionResponse {
                    action_id: "a-1".into(),
                    status: ActionStatus::ActionQuotaExceeded as i32,
                    data_json: Vec::new(),
                    error: "quota exceeded".into(),
                }),
            ),
            json!({"messageId": "m-3", "timestamp": "1700000000000", "senderId": "ai",
                   "actionResponse": {"actionId": "a-1", "status": "ACTION_QUOTA_EXCEEDED",
                                      "error": "quota exceeded"}}),
        ),
        (
            "plugin_register",
            envelope(
                "m-4",
                "weather",
                Payload::PluginRegister(PluginRegister {
                    plugin_id: "weather".into(),
                    version: "1.0.0".into(),
                    os: DeviceOs::Linux as i32,
                    arch: "x86_64".into(),
                    capabilities: vec!["stream".into(), "mac".into()],
                    protocol_version: "1.7".into(),
                    user_id: "default".into(),
                    ..Default::default()
                }),
            ),
            json!({"messageId": "m-4", "timestamp": "1700000000000", "senderId": "weather",
                   "pluginRegister": {"pluginId": "weather", "version": "1.0.0",
                                      "os": "DEVICE_OS_LINUX", "arch": "x86_64",
                                      "capabilities": ["stream", "mac"],
                                      "protocolVersion": "1.7", "userId": "default"}}),
        ),
        (
            "plugin_register_ack",
            envelope(
                "m-5",
                "kernel",
                Payload::PluginRegisterAck(PluginRegisterAck {
                    accepted: true,
                    reject_reason: String::new(),
                    granted_permissions: vec!["network".into(), "storage".into()],
                    session_nonce: MAC_NONCE.to_vec(),
                }),
            ),
            json!({"messageId": "m-5", "timestamp": "1700000000000", "senderId": "kernel",
                   "pluginRegisterAck": {"accepted": true,
                                         "grantedPermissions": ["network", "storage"],
                                         "sessionNonce": "AAECAwQFBgcICQoLDA0ODw=="}}),
        ),
        (
            "error_mac_invalid",
            envelope(
                "m-6",
                "kernel",
                Payload::Error(ErrorMessage {
                    code: ErrorCode::ErrMacInvalid as i32,
                    message: "frame MAC verification failed".into(),
                    details: String::new(),
                }),
            ),
            json!({"messageId": "m-6", "timestamp": "1700000000000", "senderId": "kernel",
                   "error": {"code": "ERR_MAC_INVALID",
                             "message": "frame MAC verification failed"}}),
        ),
    ]
}

fn compressible_payload() -> Vec<u8> {
    b"vynkor-golden-frame "
        .iter()
        .copied()
        .cycle()
        .take(70_000)
        .collect()
}

/// Reuse a stored compressed vector's wire bytes if they still decode to
/// `payload`; otherwise encode fresh.
fn compressed_wire(
    existing: Option<&Value>,
    name: &str,
    fresh: impl Fn() -> Vec<u8>,
    payload: &[u8],
) -> Vec<u8> {
    let stored = existing
        .and_then(|v| v["frames"].as_array())
        .and_then(|fs| fs.iter().find(|f| f["name"] == name))
        .and_then(|f| f["wire_hex"].as_str())
        .map(unhex);
    match stored {
        Some(w) if decode(&w).map(|f| &*f.payload == payload).unwrap_or(false) => w,
        _ => fresh(),
    }
}

fn build(existing: Option<&Value>) -> Value {
    let key = session_key();
    let ping = envelope(
        "m-1",
        "kernel",
        Payload::Ping(Ping {
            timestamp: 1_700_000_000_000,
        }),
    )
    .encode_to_vec();

    let mut frames = vec![
        ok_vector(
            "plain",
            "Ping envelope to the kernel, no flags.",
            encode("kernel", 0, &ping, None),
            "kernel",
            0,
            &ping,
            None,
        ),
        ok_vector(
            "empty_payload",
            "Zero-length payload; CRC32 of nothing is 0.",
            encode("weather", 0, &[], None),
            "weather",
            0,
            &[],
            None,
        ),
        ok_vector(
            "target_full_32",
            "Target fills all 32 bytes, so there is no NUL terminator.",
            encode("abcdefghijklmnopqrstuvwxyz012345", 0, b"x", None),
            "abcdefghijklmnopqrstuvwxyz012345",
            0,
            b"x",
            None,
        ),
        ok_vector(
            "raw_binary",
            "FLAG_RAW_BINARY: payload is opaque bytes, not protobuf.",
            encode("mic", FLAG_RAW_BINARY, &(0u8..16).collect::<Vec<_>>(), None),
            "mic",
            FLAG_RAW_BINARY,
            &(0u8..16).collect::<Vec<_>>(),
            None,
        ),
    ];

    let frag: Vec<u8> = [
        &7u16.to_be_bytes()[..],
        &1u16.to_be_bytes(),
        &3u16.to_be_bytes(),
        &42u32.to_be_bytes(),
        b"chunk",
    ]
    .concat();
    frames.push(ok_vector("fragmented", "FLAG_FRAGMENTED: 10-byte fragment header (id, seq, total, stream_id; big-endian) then the chunk.",
        encode("stt", FLAG_FRAGMENTED, &frag, None), "stt", FLAG_FRAGMENTED, &frag, None));

    frames.push(ok_vector(
        "mac",
        "FLAG_MAC_PRESENT: 32-byte HMAC-SHA256 tag over header || payload follows the payload.",
        encode("kernel", 0, &ping, Some(&key)),
        "kernel",
        FLAG_MAC_PRESENT,
        &ping,
        Some(true),
    ));

    let mut tampered = encode("kernel", 0, &ping, Some(&key));
    *tampered.last_mut().unwrap() ^= 0x01;
    frames.push(ok_vector(
        "mac_tampered",
        "Same as `mac` with the last tag bit flipped: framing decodes, MAC verification must fail.",
        tampered,
        "kernel",
        FLAG_MAC_PRESENT,
        &ping,
        Some(false),
    ));

    let big = compressible_payload();
    let wire = compressed_wire(
        existing,
        "compressed",
        || encode("library", 0, &big, None),
        &big,
    );
    frames.push(ok_vector("compressed", "FLAG_COMPRESSED on the wire: CRC32 covers the zstd bytes; decode yields plaintext with the flag cleared.",
        wire, "library", 0, &big, None));

    let wire = compressed_wire(
        existing,
        "compressed_mac",
        || encode("library", 0, &big, Some(&key)),
        &big,
    );
    frames.push(ok_vector("compressed_mac", "Compressed and MAC'd: the tag covers the plaintext header (FLAG_MAC_PRESENT, plaintext length and CRC32) and the plaintext payload.",
        wire, "library", FLAG_MAC_PRESENT, &big, Some(true)));

    let mut bad_magic = encode("kernel", 0, b"x", None);
    bad_magic[0] = 0x00;
    frames.push(err_vector(
        "bad_magic",
        "First two bytes are not 0x5652.",
        bad_magic,
        "magic_mismatch",
    ));

    let mut bad_crc = encode("kernel", 0, b"hello", None);
    *bad_crc.last_mut().unwrap() ^= 0xff;
    frames.push(err_vector(
        "crc_mismatch",
        "Payload byte changed after the CRC32 was computed.",
        bad_crc,
        "crc_mismatch",
    ));

    let mut too_large = serialize_header(&plain_frame("kernel", 0, &[])).to_vec();
    too_large[4..8].copy_from_slice(&((MAX_PAYLOAD_SIZE as u32) + 1).to_be_bytes());
    frames.push(err_vector(
        "payload_too_large",
        "Header declares MAX_PAYLOAD_SIZE + 1 bytes; reject before reading the payload.",
        too_large,
        "payload_too_large",
    ));

    let header = serialize_header(&plain_frame("kernel", FLAG_MAC_PRESENT, &ping));
    let mac_vectors = vec![json!({
        "jwt_secret_hex": hex(MAC_SECRET),
        "session_nonce_hex": hex(&MAC_NONCE),
        "plugin_id": MAC_PLUGIN_ID,
        "session_key_hex": hex(&key),
        "header_hex": hex(&header),
        "payload_hex": hex(&ping),
        "tag_hex": hex(&compute_tag(&key, &header, &ping)),
    })];

    let protos: Vec<Value> = proto_vectors()
        .into_iter()
        .map(|(name, env, js)| json!({ "name": name, "message": "vynkor.Envelope", "bytes_hex": hex(&env.encode_to_vec()), "json": js }))
        .collect();

    json!({
        "format_version": FORMAT_VERSION,
        "about": "Generated by vynkor-wire tests/golden.rs (VYNKOR_BLESS=1 cargo test --test golden). Do not edit by hand; SDK copies must stay byte-identical.",
        "mac_vectors": mac_vectors,
        "frames": frames,
        "protobuf": protos,
    })
}

fn render(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap();
    s.push('\n');
    s
}

#[test]
fn golden_file_is_current() {
    let path = fixture_path();
    let existing: Option<Value> = std::fs::read_to_string(&path)
        .ok()
        .map(|s| serde_json::from_str(&s).expect("golden file is valid JSON"));
    let fresh = render(&build(existing.as_ref()));
    if std::env::var_os("VYNKOR_BLESS").is_some() {
        std::fs::write(&path, fresh).unwrap();
        return;
    }
    let on_disk = std::fs::read_to_string(&path)
        .expect("missing testdata/golden_frames.json; run with VYNKOR_BLESS=1");
    assert!(
        on_disk == fresh,
        "testdata/golden_frames.json is stale; run `VYNKOR_BLESS=1 cargo test --test golden` and sync the SDK copies"
    );
}

/// Decode side, driven by the file alone: the same checks the SDKs run.
#[test]
fn golden_frames_decode() {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(fixture_path()).unwrap()).unwrap();
    assert_eq!(v["format_version"], FORMAT_VERSION);

    let mv = &v["mac_vectors"][0];
    let key = derive_session_key(
        &unhex(mv["jwt_secret_hex"].as_str().unwrap()),
        &unhex(mv["session_nonce_hex"].as_str().unwrap()),
        mv["plugin_id"].as_str().unwrap(),
    );
    assert_eq!(hex(&key), mv["session_key_hex"]);
    let (h, p) = (
        unhex(mv["header_hex"].as_str().unwrap()),
        unhex(mv["payload_hex"].as_str().unwrap()),
    );
    assert_eq!(hex(&compute_tag(&key, &h, &p)), mv["tag_hex"]);

    for f in v["frames"].as_array().unwrap() {
        let name = f["name"].as_str().unwrap();
        let e = &f["expect"];
        let got = decode(&unhex(f["wire_hex"].as_str().unwrap()));
        if e["ok"] == false {
            let kind = match got {
                Err(WireError::FrameMagicMismatch) => "magic_mismatch",
                Err(WireError::FrameCrcMismatch) => "crc_mismatch",
                Err(WireError::PayloadTooLarge(_)) => "payload_too_large",
                other => panic!("{name}: expected error {}, got {other:?}", e["error"]),
            };
            assert_eq!(kind, e["error"], "{name}");
            continue;
        }
        let fr = got.unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(
            fr.flags as u64,
            e["flags"].as_u64().unwrap(),
            "{name}: flags"
        );
        assert_eq!(fr.flags & FLAG_COMPRESSED, 0, "{name}");
        assert_eq!(target_as_str(&fr).unwrap(), e["target"], "{name}: target");
        if let Some(ph) = e["payload_hex"].as_str() {
            assert_eq!(hex(&fr.payload), ph, "{name}: payload");
        } else {
            assert_eq!(
                fr.payload.len() as u64,
                e["payload_len"].as_u64().unwrap(),
                "{name}"
            );
            assert_eq!(sha256_hex(&fr.payload), e["payload_sha256"], "{name}");
        }
        if let Some(valid) = e["mac_valid"].as_bool() {
            let tag = fr.mac.expect("tag present");
            assert_eq!(
                verify_tag(&key, &serialize_header(&fr), &fr.payload, &tag),
                valid,
                "{name}: mac"
            );
        } else {
            assert!(fr.mac.is_none(), "{name}");
        }
        if let Some(fe) = e.get("fragment") {
            let fh = parse_frag_header(&fr.payload).unwrap();
            assert_eq!(fh.fragment_id as u64, fe["fragment_id"].as_u64().unwrap());
            assert_eq!(fh.sequence as u64, fe["sequence"].as_u64().unwrap());
            assert_eq!(fh.total as u64, fe["total"].as_u64().unwrap());
            assert_eq!(fh.stream_id as u64, fe["stream_id"].as_u64().unwrap());
            assert_eq!(hex(&fr.payload[10..]), fe["chunk_hex"]);
        }
    }

    for p in v["protobuf"].as_array().unwrap() {
        let bytes = unhex(p["bytes_hex"].as_str().unwrap());
        let env = Envelope::decode(&bytes[..]).unwrap();
        assert_eq!(env.encode_to_vec(), bytes, "{}: re-encode", p["name"]);
    }
}
