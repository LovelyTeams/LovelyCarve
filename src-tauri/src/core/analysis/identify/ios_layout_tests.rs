use std::path::{Path, PathBuf};

use super::*;
use crate::core::analysis::identify::systems;

const SYSTEM_VERSION: &str = "System/Library/CoreServices/SystemVersion.plist";

fn version_plist(product: &str, version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
<key>ProductName</key><string>{product}</string>
<key>ProductVersion</key><string>{version}</string></dict></plist>"#
    )
}

/// The systems of a folder holding `files` (path, content).
fn systems_of(files: &[(&str, &str)]) -> Vec<(String, String, Vec<(String, String)>)> {
    let directory = tempfile::tempdir().expect("evidence");
    for (path, content) in files {
        let path = directory.path().join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directories");
        std::fs::write(path, content).expect("file");
    }
    described(directory.path())
}

/// `(id, label, [(mount path, path in the volume)])` of every system.
fn described(evidence: &Path) -> Vec<(String, String, Vec<(String, String)>)> {
    let image = Arc::new(EvidenceSession::open(evidence).expect("open evidence"));
    systems::discover(&image)
        .into_iter()
        .map(|system| {
            let mounts = system
                .mounts
                .into_iter()
                .map(|mount| (mount.path, mount.node_path))
                .collect();
            (system.id, system.label, mounts)
        })
        .collect()
}

fn system(
    id: &str,
    label: &str,
    mounts: &[(&str, &str)],
) -> (String, String, Vec<(String, String)>) {
    let mounts = mounts
        .iter()
        .map(|(path, place)| ((*path).to_owned(), (*place).to_owned()))
        .collect();
    (id.to_owned(), label.to_owned(), mounts)
}

#[test]
fn ios_systems_see_their_data_wherever_the_extraction_keeps_it() {
    let version = version_plist("iPhone OS", "17.3");
    let build = version_plist("iPhone OS", "16.3");
    // One tree with both volumes: nothing to mount.
    assert_eq!(
        systems_of(&[
            (SYSTEM_VERSION, &version),
            ("private/var/mobile/Library/SMS/sms.db", ""),
        ]),
        vec![system("ios@root", "iPhone OS 17.3 · root", &[("", "")])]
    );
    // The data volume in a directory beside the system volume's.
    assert_eq!(
        systems_of(&[
            (&format!("filesystem1/{SYSTEM_VERSION}"), &version),
            ("filesystem2/mobile/Library/SMS/sms.db", ""),
            ("filesystem2/wireless/Library/x", ""),
            ("extra/KeychainDump/keychain.plist", ""),
        ]),
        vec![system(
            "ios@root/filesystem1",
            "iPhone OS 17.3 · root/filesystem1",
            &[
                ("", "filesystem1"),
                ("private/var", "filesystem2"),
                ("extra/KeychainDump", "extra/KeychainDump"),
            ]
        )]
    );
    // Data without a system volume, at its path and on its own.
    assert_eq!(
        systems_of(&[
            ("private/var/mobile/Library/SMS/sms.db", ""),
            (&format!("private/var/{BUILD_INFO}"), &build),
            ("usr/lib/x", ""),
        ]),
        vec![system("ios@root", "iPhone OS 16.3 · root", &[("", "")])]
    );
    assert_eq!(
        systems_of(&[
            ("data/mobile/Library/SMS/sms.db", ""),
            ("data/containers/Shared/x", ""),
        ]),
        vec![system(
            "ios@root/data",
            "iOS · root/data",
            &[("private/var", "data")]
        )]
    );
    // Some of the data only: what apps keep, or the user's home.
    assert_eq!(
        systems_of(&[(
            "filesystem1/private/var/mobile/Containers/Shared/AppGroup/ID/a.db",
            ""
        )]),
        vec![system(
            "ios@root/filesystem1",
            "iOS · root/filesystem1",
            &[("", "filesystem1")]
        )]
    );
    assert_eq!(
        systems_of(&[
            ("mobile/Library/SMS/sms.db", ""),
            ("mobile/Media/DCIM/100APPLE/IMG_0001.JPG", ""),
        ]),
        vec![system("ios@root", "iOS · root", &[("private/var", "")])]
    );
    // A folder that only happens to be called `mobile` is no iPhone.
    assert_eq!(systems_of(&[("mobile/Library/report.txt", "")]), vec![]);
}

#[test]
fn backups_show_their_domains_where_ios_has_them() {
    let backup =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vendor/ios-backup/tests/data/plain-backup");
    let mut systems = described(&backup);
    assert_eq!(systems.len(), 1);
    let (id, label, mounts) = systems.remove(0);
    assert_eq!(id, "ios@root");
    assert!(label.starts_with("iOS "), "{label}");
    assert_eq!(
        mounts,
        system(
            "",
            "",
            &[
                (
                    "private/var/mobile/Containers/Data/Application/com.example.app",
                    "AppDomain-com.example.app"
                ),
                ("private/var/mobile", "CameraRollDomain"),
                ("private/var/mobile", "HomeDomain"),
                ("__backup", "__backup"),
            ]
        )
        .2
    );
    let locked = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("vendor/ios-backup/tests/data/encrypted-backup");
    assert_eq!(described(&locked), vec![]);
}
