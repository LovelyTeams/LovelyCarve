use super::*;

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn ewf_segment_names_follow_the_host_extension_order() {
    let siblings = names(&[
        "case.E03",
        "case.e02",
        "case.EAA",
        "case.E99",
        "case.E01",
        "other.E02",
        "case.Ex02",
        "case.E0A",
        "case.txt",
    ]);
    assert_eq!(
        ewf_segment_names("case.E01", &siblings),
        names(&["case.E01", "case.e02", "case.E03", "case.E99", "case.EAA"])
    );
    // EWF2 sets keep their own four-character extensions.
    assert_eq!(
        ewf_segment_names("case.Ex01", &names(&["case.Ex02", "case.E02", "case.EX03"])),
        names(&["case.Ex01", "case.Ex02", "case.EX03"])
    );
    // The selected file opens even when its directory does not list it, and a
    // signature-only name opens alone.
    assert_eq!(ewf_segment_names("case.E01", &[]), names(&["case.E01"]));
    assert_eq!(
        ewf_segment_names("evidence.bin", &siblings),
        names(&["evidence.bin"])
    );
}

#[test]
fn later_ewf_segments_name_their_first_segment() {
    assert_eq!(ewf_segment_name("Disk.E01"), EwfSegmentName::First);
    assert_eq!(ewf_segment_name("disk.lx01"), EwfSegmentName::First);
    assert_eq!(
        ewf_segment_name("Disk.E02"),
        EwfSegmentName::Later {
            first: "Disk.E01".into()
        }
    );
    assert_eq!(
        ewf_segment_name("Disk.Ex1A"),
        EwfSegmentName::Other,
        "mixed counters are not segments"
    );
    assert_eq!(
        ewf_segment_name("Disk.Ex02"),
        EwfSegmentName::Later {
            first: "Disk.Ex01".into()
        }
    );
    assert_eq!(ewf_segment_name("Disk.raw"), EwfSegmentName::Other);
}

#[test]
fn split_raw_families_must_start_at_their_first_member() {
    let siblings = names(&["disk.001", "disk.002", "DISK.003", "disk.dd", "notes.txt"]);
    assert_eq!(
        split_raw_names("disk.001", &siblings).expect("family"),
        Some(names(&["disk.001", "disk.002", "DISK.003"]))
    );
    let later = split_raw_names("disk.002", &siblings).expect_err("later member");
    assert!(format!("{later:#}").contains("disk.001"), "{later:#}");

    let zero_based = names(&["img.000", "img.001"]);
    assert_eq!(
        split_raw_names("img.000", &zero_based).expect("zero-based family"),
        Some(names(&["img.000", "img.001"]))
    );

    let hole = names(&["disk.001", "disk.003"]);
    assert!(split_raw_names("disk.001", &hole).is_err());

    // Plain RAW names and lone alphabetic suffixes are no families.
    assert_eq!(split_raw_names("disk.dd", &siblings).expect("plain"), None);
    assert_eq!(
        split_raw_names("image.ab", &names(&["image.ab"])).expect("alphabetic"),
        None
    );
    assert_eq!(
        split_raw_names("partaa", &names(&["partaa", "partab"])).expect("split(1) family"),
        Some(names(&["partaa", "partab"]))
    );
}
