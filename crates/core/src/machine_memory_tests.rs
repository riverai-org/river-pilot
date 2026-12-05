use crate::machine_memory::{describe, physical, share};

#[test]
fn the_share_is_a_quarter_of_what_this_machine_holds() {
    let physical = physical().expect("the test machine says how much memory it has");
    assert!(physical >= 512 * 1024 * 1024, "{physical}");
    assert_eq!(share() as u64, physical / 4);
    assert!(
        share() > 64 * 1024 * 1024,
        "more than the 64 MiB the iOS app used to allow"
    );
}

#[test]
fn sizes_read_exactly_with_their_mib_or_gib() {
    const GIB: usize = 1024 * 1024 * 1024;
    assert_eq!(describe(3 * GIB), "3221225472 bytes (3.0 GiB)");
    assert_eq!(describe(50 * 1024 * 1024), "52428800 bytes (50.0 MiB)");
    assert_eq!(describe(1), "1 bytes (0.0 MiB)");
    // A size one byte past a limit never reads as the limit.
    assert_ne!(describe(2 * GIB + 1), describe(2 * GIB));
    assert!(describe(2 * GIB + 1).starts_with("2147483649 bytes"));
}
