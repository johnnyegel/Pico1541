use heapless::String;
use pico1541_common::DriveLocation;

#[test]
fn test_drive_location_variants_and_helpers() {
    let root = DriveLocation::default();
    assert_eq!(root, DriveLocation::Root);
    assert_eq!(root.clone(), DriveLocation::Root);
    assert!(root.is_root());
    assert_eq!(root.path(), "/");
    assert!(!root.use_internal());

    let vdir = DriveLocation::VirtualDirectory {
        path: String::try_from("/files").unwrap(),
        use_internal: true,
    };
    assert!(!vdir.is_root());
    assert_eq!(vdir.path(), "/files");
    assert!(vdir.use_internal());
    assert_ne!(vdir, root);

    let img = DriveLocation::DiskImage {
        path: String::try_from("/GAMES/TEST.D64").unwrap(),
        use_internal: false,
    };
    assert!(!img.is_root());
    assert_eq!(img.path(), "/GAMES/TEST.D64");
    assert!(!img.use_internal());
    assert_ne!(img, vdir);
}

#[test]
fn test_drive_location_serialization_roundtrip() {
    let cases = [
        DriveLocation::Root,
        DriveLocation::VirtualDirectory {
            path: String::try_from("/").unwrap(),
            use_internal: false,
        },
        DriveLocation::VirtualDirectory {
            path: String::try_from("/files/demos").unwrap(),
            use_internal: true,
        },
        DriveLocation::DiskImage {
            path: String::try_from("/GAMES/ELITE.D64").unwrap(),
            use_internal: false,
        },
        DriveLocation::DiskImage {
            path: String::try_from("/files/test.g64").unwrap(),
            use_internal: true,
        },
    ];

    for case in cases {
        let bytes = case.to_bytes();
        let decoded = DriveLocation::from_bytes(&bytes).expect("roundtrip should decode");
        assert_eq!(decoded, case);
    }
}

#[test]
fn test_drive_location_deserialization_invalid() {
    // Too short
    assert_eq!(DriveLocation::from_bytes(&[]), None);
    assert_eq!(DriveLocation::from_bytes(&[1, 0, 0]), None);
    // Unknown version
    assert_eq!(DriveLocation::from_bytes(&[99, 0, 0, 0]), None);
    // Unknown kind
    assert_eq!(DriveLocation::from_bytes(&[1, 9, 0, 0]), None);
    // Non-root with empty path
    assert_eq!(DriveLocation::from_bytes(&[1, 1, 0, 0]), None);
    assert_eq!(DriveLocation::from_bytes(&[1, 2, 0, 0]), None);
    // Truncated path
    assert_eq!(DriveLocation::from_bytes(&[1, 1, 0, 5, b'/', b'a']), None);
    // Invalid UTF-8
    assert_eq!(DriveLocation::from_bytes(&[1, 1, 0, 2, 0xFF, 0xFE]), None);
}
