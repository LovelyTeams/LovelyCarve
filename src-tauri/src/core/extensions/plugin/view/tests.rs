use std::path::Path;

use super::*;
use crate::core::{
    analysis::identify::systems::{self, SystemMount},
    filesystem::{
        fs_all,
        tree::fs_tree,
        volumes::exfat::test_support::{damaged_volume, evidence},
    },
};

/// A tar evidence: a Linux root file system with relative, absolute and
/// looping links, and a separate home directory tree.
fn tar_evidence(directory: &Path) -> Arc<EvidenceSession> {
    let path = directory.join("evidence.tar");
    let file = std::fs::File::create(&path).expect("tar file");
    let mut builder = tar::Builder::new(file);
    let mut add_file = |name: &str, content: &[u8]| {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder
            .append_data(&mut header, name, content)
            .expect("tar entry");
    };
    add_file("rootfs/etc/passwd", b"root:x:0:0:root:/root:/bin/bash\n");
    add_file("rootfs/usr/lib/os-release", b"ID=kali\n");
    add_file("home/kali/.bash_history", b"id\n");
    add_file("home/kali/notes.txt", b"notes\n");
    let mut add_link = |name: &str, target: &str| {
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o777);
        header.set_entry_type(tar::EntryType::Symlink);
        builder
            .append_link(&mut header, name, target)
            .expect("tar link");
    };
    add_link("rootfs/etc/os-release", "../usr/lib/os-release");
    add_link("rootfs/etc/absolute", "/usr/lib/os-release");
    add_link("rootfs/etc/loop", "loop");
    add_link("rootfs/home", "/srv/home");
    builder.finish().expect("finish tar");
    drop(builder);
    Arc::new(EvidenceSession::open(&path).expect("open tar evidence"))
}

fn child(image: &Arc<EvidenceSession>, parent: &str, name: &str) -> String {
    fs_tree::children_for_image(image, parent)
        .expect("children")
        .into_iter()
        .find(|node| node.name == name)
        .unwrap_or_else(|| panic!("{name} below {parent}"))
        .id
}

fn system_view(image: &Arc<EvidenceSession>) -> HostView {
    let source = fs_all::directory_root(image, "root").expect("tar root");
    let rootfs = child(image, &source, "rootfs");
    let home = child(image, &source, "home");
    let mount = |path: &str, node: &str, node_path: &str, source: &'static str| SystemMount {
        path: path.to_owned(),
        root: "root".to_owned(),
        node: node.to_owned(),
        node_path: node_path.to_owned(),
        source,
        listed: true,
    };
    let system = DetectedSystem {
        id: "linux@root/rootfs".to_owned(),
        family: "linux".to_owned(),
        product: "Kali".to_owned(),
        version: None,
        label: "Kali · root/rootfs".to_owned(),
        root: "root".to_owned(),
        mounts: vec![
            mount("", &rootfs, "rootfs", "root"),
            mount("srv/home", &home, "home", "fstab"),
        ],
    };
    HostView::system("view-1".to_owned(), &system, Arc::clone(image))
}

fn located(view: &HostView, path: &str) -> (String, String, String) {
    let resolved = view.resolve(path).expect("resolve").expect("found");
    let Located::Node {
        root, root_path, ..
    } = resolved.located
    else {
        panic!("{path} is virtual");
    };
    (resolved.view_path, root, root_path)
}

#[test]
fn system_views_follow_links_across_mounts_and_stay_inside() {
    let directory = tempfile::tempdir().expect("evidence");
    let image = tar_evidence(directory.path());
    let view = system_view(&image);

    assert_eq!(
        located(&view, "etc/passwd"),
        (
            "etc/passwd".to_owned(),
            "root".to_owned(),
            "rootfs/etc/passwd".to_owned()
        )
    );
    // Relative and absolute links land on the same file.
    for link in ["etc/os-release", "etc/absolute", "/etc/./os-release"] {
        assert_eq!(
            located(&view, link),
            (
                "usr/lib/os-release".to_owned(),
                "root".to_owned(),
                "rootfs/usr/lib/os-release".to_owned()
            ),
            "{link}"
        );
    }
    // A link into another mount.
    assert_eq!(
        located(&view, "home/kali/.bash_history"),
        (
            "srv/home/kali/.bash_history".to_owned(),
            "root".to_owned(),
            "home/kali/.bash_history".to_owned()
        )
    );
    // Loops end; `..` outside a link target is refused.
    assert!(view.resolve("etc/loop").is_ok());
    assert!(matches!(
        view.resolve("../etc/passwd"),
        Err(PluginError::Rpc { code, .. }) if code == "VIEW_PATH_INVALID"
    ));
    assert!(view.resolve("etc/missing").expect("resolve").is_none());
    assert_eq!(
        view.stat("ETC/PASSWD").expect("stat").map(|node| node.size),
        Some(32)
    );

    // `srv` exists only as the parent of a mount.
    let root = view.list("", 0, 512).expect("list root");
    let names: Vec<&str> = root.nodes.iter().map(|node| node.name.as_str()).collect();
    assert!(
        names.contains(&"etc") && names.contains(&"srv"),
        "{names:?}"
    );
    let srv = view.list("srv", 0, 512).expect("list srv");
    assert_eq!(
        srv.nodes
            .iter()
            .map(|node| node.name.as_str())
            .collect::<Vec<_>>(),
        vec!["home"]
    );
    let page = view.list("srv/home/kali", 1, 1).expect("page");
    assert_eq!((page.total, page.nodes.len()), (2, 1));
    assert!(view.list("etc/passwd", 0, 10).is_err());
}

/// The domains of an iOS backup that hold the user's home: their directories
/// merge, and each file keeps its own place in the backup.
#[test]
fn mounts_of_one_path_merge() {
    let backup = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/vendor/ios-backup/tests/data/plain-backup"
    );
    let image = Arc::new(EvidenceSession::open(backup).expect("open backup"));
    let system = systems::discover(&image).remove(0);
    let view = HostView::system("view-6".to_owned(), &system, Arc::clone(&image));
    assert_eq!(
        find(&view, "**/*"),
        vec![
            "__backup/Info.plist",
            "__backup/Manifest.db",
            "__backup/Manifest.plist",
            "__backup/Status.plist",
            "private/var/mobile/Containers/Data/Application/com.example.app/Documents/exact.bin",
            "private/var/mobile/Library/Preferences/com.apple.example.plist",
            "private/var/mobile/Library/SMS/sms.db",
            "private/var/mobile/Media/DCIM/100APPLE/IMG_0001.JPG",
        ]
    );
    assert_eq!(
        located(&view, "private/var/mobile/Media/DCIM").2,
        "CameraRollDomain/Media/DCIM"
    );
    let home = view.list("private/var/mobile", 0, 512).expect("home");
    let names: Vec<&str> = home.nodes.iter().map(|node| node.name.as_str()).collect();
    assert_eq!(names, vec!["Media", "Library", "Containers"]);
}

#[test]
fn finds_walk_mounts_and_page_by_cursor() {
    let directory = tempfile::tempdir().expect("evidence");
    let image = tar_evidence(directory.path());
    let view = system_view(&image);
    let mut scan =
        FindScan::new(&["**/.bash_history".to_owned(), "etc/passwd".to_owned()]).expect("scan");
    let mut paths = Vec::new();
    while !scan.is_complete() {
        paths.extend(view.find_page(&mut scan).expect("page"));
    }
    paths.sort();
    assert_eq!(paths, vec!["etc/passwd", "srv/home/kali/.bash_history"]);
    assert!(FindScan::new(&[]).is_err());
    assert!(FindScan::new(&["../x".to_owned()]).is_err());
}

#[test]
fn evidence_views_show_every_volume_as_a_directory() {
    let directory = tempfile::tempdir().expect("evidence");
    let image = tar_evidence(directory.path());
    let view = HostView::evidence("view-2".to_owned(), "evidence.tar".to_owned(), image);
    assert_eq!(view.info().mounts.len(), 1);
    assert_eq!(view.info().mounts[0].path, "root");
    let root = view.list("", 0, 512).expect("root");
    assert_eq!(
        root.nodes
            .iter()
            .map(|node| node.name.as_str())
            .collect::<Vec<_>>(),
        vec!["root"]
    );
    let mut scan = FindScan::new(&["*/rootfs/etc/passwd".to_owned()]).expect("scan");
    let mut paths = Vec::new();
    while !scan.is_complete() {
        paths.extend(view.find_page(&mut scan).expect("page"));
    }
    assert_eq!(paths, vec!["root/rootfs/etc/passwd"]);
    let file = view
        .locate_file("root/rootfs/etc/passwd")
        .expect("open")
        .expect("file");
    assert_eq!(
        (
            file.view_path.as_str(),
            file.root.as_str(),
            file.root_path.as_str(),
            file.node.size
        ),
        ("root/rootfs/etc/passwd", "root", "rootfs/etc/passwd", 32)
    );
    assert_eq!(
        view.read("root/rootfs/etc/passwd", 0, 4).expect("read"),
        b"root".to_vec()
    );
    assert!(matches!(
        view.locate_file("root/rootfs/etc"),
        Err(PluginError::Rpc { code, .. }) if code == "VIEW_NOT_A_FILE"
    ));
}

/// Every path of `view` matching `pattern`.
fn find(view: &HostView, pattern: &str) -> Vec<String> {
    let mut scan = FindScan::new(&[pattern.to_owned()]).expect("scan");
    let mut paths = Vec::new();
    while !scan.is_complete() {
        paths.extend(view.find_page(&mut scan).expect("page"));
    }
    paths.sort();
    paths
}

#[test]
fn live_directories_that_cannot_be_listed_are_kept_once() {
    let (_directory, image) = evidence(&damaged_volume());
    let view = || HostView::evidence("view-3".to_owned(), String::new(), Arc::clone(&image));
    let broken = child(&image, "part:0", "broken");
    let reported = fs_tree::children_for_image(&image, &broken).expect_err("unreadable");
    let error = format!("{reported:#}");

    let damaged = view();
    assert_eq!(
        find(&damaged, "**/*.txt"),
        vec!["part:0/fine/inner.txt", "part:0/kept.txt"]
    );
    assert_eq!(
        damaged.take_unlisted(),
        vec![UnlistedDirectory {
            path: "part:0/broken".to_owned(),
            node_id: Some(broken.clone()),
            error: error.clone(),
        }]
    );
    // Whoever goes there is told why. It is no news to the run.
    for (path, failed) in [
        ("part:0/broken", damaged.list("part:0/broken", 0, 1).err()),
        ("part:0/BROKEN", damaged.stat("part:0/BROKEN/a.txt").err()),
    ] {
        let Some(PluginError::Rpc { code, message }) = failed else {
            panic!("{path}: {failed:?}");
        };
        assert_eq!(code, "VIEW_LIST_FAILED");
        assert_eq!(message, format!("{path}: {error}"));
    }
    assert_eq!(damaged.take_unlisted(), vec![]);

    // What is left of a deleted directory, or below one, is no gap.
    let root = fs_tree::children_for_image(&image, "part:0").expect("root");
    let below = root.iter().filter(|node| node.id == broken).cloned();
    let seen = |deleted: &str, entries: Vec<FsNode>| {
        let view = view();
        let mut root = root.clone();
        for node in root.iter_mut().filter(|node| node.name == deleted) {
            node.deleted = true;
        }
        let fine = child(&image, "part:0", "fine");
        let mut directories = view.directories.lock();
        directories.insert("part:0".to_owned(), Arc::new(root));
        directories.insert(fine, Arc::new(entries));
        drop(directories);
        view
    };
    for (view, path) in [
        (seen("broken", Vec::new()), "part:0/broken"),
        (seen("fine", below.collect()), "part:0/fine/broken"),
    ] {
        assert!(view.list(path, 0, 10).is_err(), "{path}");
        assert_eq!(view.take_unlisted(), vec![], "{path}");
    }
}

#[test]
fn names_hold_whatever_the_file_system_allows() {
    // ext2 allows a backslash.
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/vendor/vmdk/tests/data/dfvfs_ext2.vmdk"
    );
    let mut disk = std::fs::read(fixture).expect("fixture");
    let name = b"a_directory";
    while let Some(at) = disk.windows(name.len()).position(|bytes| bytes == name) {
        disk[at + 1] = b'\\';
    }
    let directory = tempfile::tempdir().expect("evidence");
    let path = directory.path().join("disk.vmdk");
    std::fs::write(&path, disk).expect("disk");
    let image = Arc::new(EvidenceSession::open(&path).expect("open disk"));
    let view = HostView::evidence("view-4".to_owned(), String::new(), Arc::clone(&image));
    assert_eq!(
        find(&view, "**/another_file"),
        vec!["part:0/a\\directory/another_file"]
    );
    assert!(view
        .locate_file("part:0/a\\directory/another_file")
        .expect("locate")
        .is_some());

    // No path can tell a slash in a name, which a damaged volume can hold, from
    // a separator. Every HFS+ volume has a directory with NULs in its name, for
    // hard links: no gap.
    let mut root = fs_tree::children_for_image(&image, "part:0").expect("root");
    for node in &mut root {
        match node.name.as_str() {
            "a\\directory" => node.name = "a/directory".to_owned(),
            "lost+found" => node.name = "\0\0\0\0HFS+ Private Data".to_owned(),
            _ => {}
        }
    }
    let view = HostView::evidence("view-5".to_owned(), String::new(), image);
    view.directories
        .lock()
        .insert("part:0".to_owned(), Arc::new(root));
    assert!(find(&view, "**/another_file").is_empty());
    let unlisted = view.take_unlisted();
    assert_eq!(unlisted.len(), 1, "{unlisted:?}");
    assert_eq!(
        (unlisted[0].path.as_str(), &unlisted[0].node_id),
        ("part:0/a/directory", &None)
    );
}
