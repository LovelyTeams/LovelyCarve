//! Detect a disk image's platform using filesystem type gates and marker files.
//!
//! Choose rules by filesystem type and check them in two stages.
//!
//! - **Strict matching.** Select a marker list by filesystem type. All markers must exist to
//!   identify a system partition.
//! - **Platform checks.** Try macOS, Windows, Linux, and Android in that order and stop on the
//!   first match. Each check has its own gates and marker paths. Most accept any marker. Android
//!   has separate rules described in [`go_detect`].
//!
//! [`partition_ftype`] maps [`PartitionKind`] to the codes used here. Filesystems outside the
//! gates, such as FAT, exFAT, ISO, and SquashFS, return `None` and reach only the ungated Linux and
//! Android checks. Use NTFS's code for unlocked BitLocker volumes. Unlocked LUKS and FileVault
//! volumes use the plaintext type from the session partition view.

use serde::{Deserialize, Serialize};

use crate::core::analysis::identify::os_detect::OsFingerprint;
use crate::core::evidence::image::PartitionKind;

use super::EvidencePlatform;

/// TSK `TSK_FS_TYPE_NTFS`. One gate for Windows strict matching and platform checks.
pub const FTYPE_NTFS: u64 = 0x1;
/// TSK `TSK_FS_TYPE_EXT2`. One gate for strict Linux matching.
pub const FTYPE_EXT2: u64 = 0x80;
/// TSK `TSK_FS_TYPE_EXT3`. One gate for strict Linux matching.
pub const FTYPE_EXT3: u64 = 0x100;
/// TSK `TSK_FS_TYPE_HFS` (HFS+/HFSX). One gate for strict macOS matching and platform checks.
pub const FTYPE_HFS: u64 = 0x1000;
/// TSK `TSK_FS_TYPE_EXT4`. One gate for strict Linux matching.
pub const FTYPE_EXT4: u64 = 0x2000;
/// TSK `TSK_FS_TYPE_HFS_LEGACY`. Used only in macOS platform checks.
pub const FTYPE_HFS_LEGACY: u64 = 0x8000;
/// Combined `HFS | HFS_LEGACY` mask for macOS platform checks.
pub const FTYPE_HFS_ANY: u64 = 0x9000;
/// Linux extension code. Map XFS here to use the Linux marker table.
pub const FTYPE_LINUX_EXT_A: u64 = 0x10000;
/// APFS extension code for strict macOS matching and platform checks.
pub const FTYPE_APFS: u64 = 0x100000;
/// Linux extension code. Map Btrfs here to use the Linux marker table.
pub const FTYPE_LINUX_EXT_B: u64 = 0x200000;
/// Direct Windows code. ReFS maps here without marker-file checks.
pub const FTYPE_WINDOWS_DIRECT: u64 = 0x4000000;

/// Four marker files, all required for strict Windows matching.
pub const NATIVE_WINDOWS_MARKERS: [&str; 4] =
    ["/$MFT", "/Windows/System32", "/Users", "/Program Files"];
/// Eight marker files, all required for strict macOS matching.
pub const NATIVE_MACOS_MARKERS: [&str; 8] = [
    "/bin",
    "/sbin",
    "/etc",
    "/var",
    "/usr",
    "/Applications",
    "/System/Library/CoreServices/SystemVersion.plist",
    "/private/var/db/dslocal/nodes/Default/users",
];
/// Six marker files, all required for strict Linux matching.
pub const NATIVE_LINUX_MARKERS: [&str; 6] =
    ["/boot", "/bin", "/etc/issue", "/home", "/usr", "/var"];

/// Marker paths for the macOS platform check. Any match suffices.
pub const GO_MACOS_MARKERS: [&str; 2] = [
    "/System/Library/CoreServices/SystemVersion.plist",
    "/private/var/db/dslocal/nodes/Default/users",
];
/// Marker paths for the Windows platform check. Try them only for NTFS and accept any match.
pub const GO_WINDOWS_MARKERS: [&str; 4] =
    ["Windows", "WINDOWS", "Program Files", "Program Files (x86)"];
/// Marker paths for the ungated Linux check. Any match suffices.
pub const GO_LINUX_MARKERS: [&str; 2] = ["etc/issue", "boot/vmlinuz"];
/// Shortcut marker for Android. Its presence alone identifies Android.
pub const GO_ANDROID_SHORTCUT_MARKER: &str = "data/com.android.camera";
/// When the Android shortcut is absent, require every directory in this group.
pub const GO_ANDROID_DIR_MARKERS: [&str; 5] = ["system", "data", "misc", "app", "local"];

/// Probe result for one marker path, shown individually by the frontend.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MarkerCheck {
    pub path: String,
    pub present: bool,
}

/// Map the partition type to the code used for platform detection. `None` means no filesystem gate
/// applies.
pub fn partition_ftype(kind: PartitionKind) -> Option<u64> {
    match kind {
        // Skip locked BitLocker volumes. Browse unlocked volumes as NTFS.
        PartitionKind::Ntfs | PartitionKind::Bitlocker => Some(FTYPE_NTFS),
        PartitionKind::Refs => Some(FTYPE_WINDOWS_DIRECT),
        PartitionKind::HfsPlus | PartitionKind::HfsX => Some(FTYPE_HFS),
        PartitionKind::ApfsContainer => Some(FTYPE_APFS),
        PartitionKind::Ext4 => Some(FTYPE_EXT4),
        PartitionKind::Xfs => Some(FTYPE_LINUX_EXT_A),
        PartitionKind::Btrfs => Some(FTYPE_LINUX_EXT_B),
        PartitionKind::Ufs => Some(FTYPE_EXT2),
        PartitionKind::Fat12
        | PartitionKind::Fat16
        | PartitionKind::Fat32
        | PartitionKind::ExFat
        | PartitionKind::Cdfs
        | PartitionKind::Squashfs
        | PartitionKind::Cramfs
        | PartitionKind::Ubifs
        | PartitionKind::Jffs2
        | PartitionKind::Yaffs2
        | PartitionKind::Yaffs1
        | PartitionKind::Erofs
        | PartitionKind::F2fs
        | PartitionKind::Qnx4
        | PartitionKind::Qnx6
        | PartitionKind::QnxEtfs
        | PartitionKind::QnxEfs
        | PartitionKind::Udf
        | PartitionKind::Hfs
        | PartitionKind::Mfs
        | PartitionKind::Littlefs
        | PartitionKind::Spiffs
        | PartitionKind::Hammer
        | PartitionKind::Hammer2
        | PartitionKind::Jfs
        | PartitionKind::Reiserfs
        | PartitionKind::Reiser4
        | PartitionKind::Amiga
        | PartitionKind::Befs
        | PartitionKind::Gfs1
        | PartitionKind::Gfs2
        | PartitionKind::Ocfs1
        | PartitionKind::Ocfs2
        | PartitionKind::Nilfs2
        | PartitionKind::Bcachefs
        | PartitionKind::Vmfs
        | PartitionKind::Hpfs
        | PartitionKind::Vxfs
        | PartitionKind::AixJfs
        | PartitionKind::UnixwareBfs
        | PartitionKind::Xdvdfs
        | PartitionKind::Fatx
        | PartitionKind::Minix
        | PartitionKind::Minifs
        | PartitionKind::Romfs
        | PartitionKind::Ubi
        | PartitionKind::BiosBoot
        | PartitionKind::Filevault
        | PartitionKind::Luks
        | PartitionKind::Lvm
        | PartitionKind::Apm
        | PartitionKind::Bsd
        | PartitionKind::Swap
        | PartitionKind::Extended
        | PartitionKind::Mdadm
        | PartitionKind::Zfs
        | PartitionKind::Unknown => None,
    }
}

/// Map a filesystem type code to a strict-match platform and marker list, or return `None` if it
/// has no rule.
pub fn native_table(ftype: u64) -> Option<(EvidencePlatform, &'static [&'static str])> {
    match ftype {
        FTYPE_NTFS => Some((EvidencePlatform::Windows, &NATIVE_WINDOWS_MARKERS)),
        FTYPE_HFS | FTYPE_APFS => Some((EvidencePlatform::MacOs, &NATIVE_MACOS_MARKERS)),
        FTYPE_EXT2 | FTYPE_EXT3 | FTYPE_EXT4 | FTYPE_LINUX_EXT_A | FTYPE_LINUX_EXT_B => {
            Some((EvidencePlatform::Linux, &NATIVE_LINUX_MARKERS))
        }
        _ => None,
    }
}

/// Require every marker path to exist. Return the matched platform and results for each path, or
/// `(None, [])` if the type has no strict rule.
pub fn native_detect(
    ftype: u64,
    fs: &dyn OsFingerprint,
) -> (Option<EvidencePlatform>, Vec<MarkerCheck>) {
    let Some((platform, markers)) = native_table(ftype) else {
        return (None, Vec::new());
    };
    let checks = probe_all(markers, fs);
    let all_present = checks.iter().all(|check| check.present);
    (all_present.then_some(platform), checks)
}

/// Try macOS, Windows, Linux, and Android in order and stop on the first match. Return the platform
/// and markers actually probed. With no filesystem type code, run only the ungated Linux and
/// Android checks.
pub fn go_detect(
    ftype: Option<u64>,
    fs: &dyn OsFingerprint,
) -> (Option<EvidencePlatform>, Vec<MarkerCheck>) {
    let mut checks = Vec::new();
    if go_macos(ftype, fs, &mut checks) {
        return (Some(EvidencePlatform::MacOs), checks);
    }
    if go_windows(ftype, fs, &mut checks) {
        return (Some(EvidencePlatform::Windows), checks);
    }
    if go_linux(fs, &mut checks) {
        return (Some(EvidencePlatform::Linux), checks);
    }
    if go_android(fs, &mut checks) {
        return (Some(EvidencePlatform::Android), checks);
    }
    (None, checks)
}

/// macOS accepts HFS, HFS_LEGACY, HFS_ANY, or APFS with either of two marker paths.
fn go_macos(ftype: Option<u64>, fs: &dyn OsFingerprint, checks: &mut Vec<MarkerCheck>) -> bool {
    if !matches!(
        ftype,
        Some(FTYPE_HFS | FTYPE_HFS_LEGACY | FTYPE_HFS_ANY | FTYPE_APFS)
    ) {
        return false;
    }
    probe_any(&GO_MACOS_MARKERS, fs, checks)
}

/// Windows accepts type `0x4000000` directly. For NTFS, require any one of four markers. Other
/// types fail.
fn go_windows(ftype: Option<u64>, fs: &dyn OsFingerprint, checks: &mut Vec<MarkerCheck>) -> bool {
    match ftype {
        Some(FTYPE_WINDOWS_DIRECT) => true,
        Some(FTYPE_NTFS) => probe_any(&GO_WINDOWS_MARKERS, fs, checks),
        Some(_) | None => false,
    }
}

/// Linux has no filesystem gate and accepts either `etc/issue` or `boot/vmlinuz`.
fn go_linux(fs: &dyn OsFingerprint, checks: &mut Vec<MarkerCheck>) -> bool {
    probe_any(&GO_LINUX_MARKERS, fs, checks)
}

/// Android accepts `data/com.android.camera` directly. Otherwise require all of `system`, `data`,
/// `misc`, `app`, and `local`.
fn go_android(fs: &dyn OsFingerprint, checks: &mut Vec<MarkerCheck>) -> bool {
    let shortcut = exists(fs, GO_ANDROID_SHORTCUT_MARKER);
    checks.push(MarkerCheck {
        path: GO_ANDROID_SHORTCUT_MARKER.to_owned(),
        present: shortcut,
    });
    if shortcut {
        return true;
    }
    for marker in GO_ANDROID_DIR_MARKERS {
        let present = exists(fs, marker);
        checks.push(MarkerCheck {
            path: marker.to_owned(),
            present,
        });
        if !present {
            return false;
        }
    }
    true
}

/// Probe every marker in an AND rule so the frontend can show each missing path.
fn probe_all(markers: &[&str], fs: &dyn OsFingerprint) -> Vec<MarkerCheck> {
    markers
        .iter()
        .map(|marker| MarkerCheck {
            path: (*marker).to_owned(),
            present: exists(fs, marker),
        })
        .collect()
}

/// For OR rules, return at the first existing marker and skip later probes.
fn probe_any(markers: &[&str], fs: &dyn OsFingerprint, checks: &mut Vec<MarkerCheck>) -> bool {
    for marker in markers {
        let present = exists(fs, marker);
        checks.push(MarkerCheck {
            path: (*marker).to_owned(),
            present,
        });
        if present {
            return true;
        }
    }
    false
}

/// Files and directories can both be markers. Treat probe errors as missing and log them at debug
/// level.
fn exists(fs: &dyn OsFingerprint, path: &str) -> bool {
    match fs.exists(path) {
        Ok(present) => present,
        Err(err) => {
            tracing::debug!("autodetect: probe {path}: {err}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::analysis::identify::autodetect::test_support::MockFs;

    #[test]
    fn partition_ftype_maps_every_gated_kind() {
        assert_eq!(partition_ftype(PartitionKind::Ntfs), Some(FTYPE_NTFS));
        // An unlocked BitLocker volume is NTFS and uses Windows rules for strict matching and
        // platform checks.
        assert_eq!(partition_ftype(PartitionKind::Bitlocker), Some(FTYPE_NTFS));
        assert_eq!(
            partition_ftype(PartitionKind::Refs),
            Some(FTYPE_WINDOWS_DIRECT)
        );
        assert_eq!(partition_ftype(PartitionKind::HfsPlus), Some(FTYPE_HFS));
        assert_eq!(partition_ftype(PartitionKind::HfsX), Some(FTYPE_HFS));
        assert_eq!(
            partition_ftype(PartitionKind::ApfsContainer),
            Some(FTYPE_APFS)
        );
        assert_eq!(partition_ftype(PartitionKind::Ext4), Some(FTYPE_EXT4));
        assert_eq!(partition_ftype(PartitionKind::Xfs), Some(FTYPE_LINUX_EXT_A));
        assert_eq!(
            partition_ftype(PartitionKind::Btrfs),
            Some(FTYPE_LINUX_EXT_B)
        );
        assert_eq!(partition_ftype(PartitionKind::Ufs), Some(FTYPE_EXT2));
        assert_eq!(partition_ftype(PartitionKind::Fat32), None);
        assert_eq!(partition_ftype(PartitionKind::Lvm), None);
    }

    #[test]
    fn native_table_follows_reference_switch() {
        assert_eq!(
            native_table(FTYPE_NTFS).map(|(platform, _)| platform),
            Some(EvidencePlatform::Windows)
        );
        for ftype in [FTYPE_HFS, FTYPE_APFS] {
            assert_eq!(
                native_table(ftype).map(|(platform, _)| platform),
                Some(EvidencePlatform::MacOs)
            );
        }
        for ftype in [
            FTYPE_EXT2,
            FTYPE_EXT3,
            FTYPE_EXT4,
            FTYPE_LINUX_EXT_A,
            FTYPE_LINUX_EXT_B,
        ] {
            assert_eq!(
                native_table(ftype).map(|(platform, _)| platform),
                Some(EvidencePlatform::Linux)
            );
        }
        // Use `0x4000000` and HFS_LEGACY only for platform checks.
        assert_eq!(native_table(FTYPE_WINDOWS_DIRECT), None);
        assert_eq!(native_table(FTYPE_HFS_LEGACY), None);
    }

    #[test]
    fn native_detect_requires_every_marker() {
        let full =
            MockFs::new().with_dirs(&["/$MFT", "/Windows/System32", "/Users", "/Program Files"]);
        let (platform, checks) = native_detect(FTYPE_NTFS, &full);
        assert_eq!(platform, Some(EvidencePlatform::Windows));
        assert_eq!(checks.len(), 4);
        assert!(checks.iter().all(|check| check.present));

        let partial = MockFs::new().with_dirs(&["/$MFT", "/Windows/System32", "/Users"]);
        let (platform, checks) = native_detect(FTYPE_NTFS, &partial);
        assert_eq!(platform, None);
        assert_eq!(
            checks,
            vec![
                MarkerCheck {
                    path: "/$MFT".into(),
                    present: true
                },
                MarkerCheck {
                    path: "/Windows/System32".into(),
                    present: true
                },
                MarkerCheck {
                    path: "/Users".into(),
                    present: true
                },
                MarkerCheck {
                    path: "/Program Files".into(),
                    present: false
                },
            ]
        );
    }

    #[test]
    fn native_detect_skips_ungated_ftype() {
        let fs = MockFs::new().with_dirs(&["/boot", "/bin", "/etc/issue", "/home", "/usr", "/var"]);
        assert_eq!(native_detect(FTYPE_WINDOWS_DIRECT, &fs), (None, Vec::new()));
        assert_eq!(
            native_detect(FTYPE_EXT4, &fs).0,
            Some(EvidencePlatform::Linux)
        );
    }

    #[test]
    fn go_macos_needs_gate_and_any_marker() {
        let fs = MockFs::new().with_files(&["/System/Library/CoreServices/SystemVersion.plist"]);
        assert_eq!(
            go_detect(Some(FTYPE_APFS), &fs).0,
            Some(EvidencePlatform::MacOs)
        );
        assert_eq!(
            go_detect(Some(FTYPE_HFS_ANY), &fs).0,
            Some(EvidencePlatform::MacOs)
        );
        // The same markers on NTFS cannot match macOS because the gate fails, or Windows because no
        // Windows markers exist.
        assert_eq!(go_detect(Some(FTYPE_NTFS), &fs).0, None);
    }

    #[test]
    fn go_windows_direct_ftype_skips_markers() {
        let empty = MockFs::new();
        let (platform, checks) = go_detect(Some(FTYPE_WINDOWS_DIRECT), &empty);
        assert_eq!(platform, Some(EvidencePlatform::Windows));
        assert!(checks.is_empty());

        let ntfs = MockFs::new().with_dirs(&["/Program Files (x86)"]);
        let (platform, checks) = go_detect(Some(FTYPE_NTFS), &ntfs);
        assert_eq!(platform, Some(EvidencePlatform::Windows));
        // The first three probes fail and the fourth matches, ending the OR check.
        assert_eq!(checks.len(), 4);
        assert!(checks[3].present);
    }

    #[test]
    fn go_linux_has_no_gate() {
        let fs = MockFs::new().with_files(&["/boot/vmlinuz"]);
        assert_eq!(go_detect(None, &fs).0, Some(EvidencePlatform::Linux));
        assert_eq!(
            go_detect(Some(FTYPE_NTFS), &fs).0,
            Some(EvidencePlatform::Linux)
        );
    }

    #[test]
    fn go_android_shortcut_or_all_dirs() {
        let camera = MockFs::new().with_dirs(&["/data/com.android.camera"]);
        assert_eq!(go_detect(None, &camera).0, Some(EvidencePlatform::Android));

        let all_dirs = MockFs::new().with_dirs(&["/system", "/data", "/misc", "/app", "/local"]);
        assert_eq!(
            go_detect(None, &all_dirs).0,
            Some(EvidencePlatform::Android)
        );

        let missing_local = MockFs::new().with_dirs(&["/system", "/data", "/misc", "/app"]);
        let (platform, checks) = go_detect(None, &missing_local);
        assert_eq!(platform, None);
        // The test probes the shortcut and all five directories. The last directory is absent.
        let android_checks: Vec<&MarkerCheck> = checks
            .iter()
            .filter(|check| !GO_LINUX_MARKERS.contains(&check.path.as_str()))
            .collect();
        assert_eq!(android_checks.len(), 6);
        assert!(!android_checks[5].present);
    }

    #[test]
    fn go_mapper_prefers_macos_over_linux_on_apfs() {
        // When APFS contains both macOS and Linux markers, prefer macOS.
        let fs = MockFs::new().with_files(&[
            "/System/Library/CoreServices/SystemVersion.plist",
            "/etc/issue",
        ]);
        assert_eq!(
            go_detect(Some(FTYPE_APFS), &fs).0,
            Some(EvidencePlatform::MacOs)
        );
    }
}
