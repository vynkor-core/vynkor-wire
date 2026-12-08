//! The kernel's `known_permissions()` probe walks `PermissionType` codes and
//! stops after 4 consecutive misses, so the enum must stay contiguous past
//! the one reserved hole (7, the retired `PERMISSION_AI`). A gap would make
//! the kernel silently reject every plugin declaring a later permission.

use vynkor_wire::proto::vynkor::PermissionType;

#[test]
fn permission_codes_are_contiguous_through_the_newest() {
    let mut last = 0;
    for code in 1..=64 {
        if PermissionType::try_from(code).is_ok() {
            assert!(code - last <= 2, "gap before {code} (previous {last})");
            last = code;
        }
    }
    assert_eq!(last, 24, "newest permission code");
    assert!(PermissionType::try_from(7).is_err(), "7 stays reserved");
}

#[test]
fn v1_8_permissions_keep_their_names() {
    for (code, name) in [
        (20, "PERMISSION_WIFI"),
        (21, "PERMISSION_BLUETOOTH"),
        (22, "PERMISSION_INPUT"),
        (23, "PERMISSION_CAMERA"),
        (24, "PERMISSION_HOTKEY"),
    ] {
        let p = PermissionType::try_from(code).unwrap();
        assert_eq!(p.as_str_name(), name);
        assert_eq!(PermissionType::from_str_name(name), Some(p));
    }
    assert_eq!(vynkor_wire::PROTOCOL_VERSION, "1.10");
}
