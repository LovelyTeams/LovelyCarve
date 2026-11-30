use super::*;

fn node(id: &str, name: &str, kind: NodeKind) -> FsNode {
    FsNode {
        id: id.into(),
        name: name.into(),
        parent_id: None,
        kind,
        size: 0,
        deleted: false,
        inode: None,
        timestamps: Default::default(),
        link_target: None,
        has_snapshot: false,
    }
}

fn link(id: &str, name: &str, target: Option<&str>) -> FsNode {
    FsNode {
        link_target: target.map(str::to_owned),
        ..node(id, name, NodeKind::Symlink)
    }
}

fn entries(pairs: &[(&str, &str)]) -> Location {
    pairs
        .iter()
        .map(|(name, id)| ((*name).to_owned(), (*id).to_owned()))
        .collect()
}

/// A volume `part:0` named `vol` beside a second volume `part:1`.
fn tree(parent: &str) -> Vec<FsNode> {
    match parent {
        "" => vec![
            node("part:0", "vol", NodeKind::Dir),
            node("part:1", "other", NodeKind::Dir),
        ],
        "part:0" => vec![
            node("etc", "etc", NodeKind::Dir),
            node("usr", "usr", NodeKind::Dir),
            link("bin-link", "bin", Some("usr/bin")),
            link("lib-link", "lib", Some("/usr/lib")),
            link("escape", "escape", Some("../../../../etc")),
            link("loop-a", "loop-a", Some("loop-b")),
            link("loop-b", "loop-b", Some("loop-a")),
            link("dangling", "dangling", None),
            link("drive", "drive", Some(r"C:\Users")),
            node("File.txt", "File.txt", NodeKind::File),
            node("case-a", "Twin", NodeKind::File),
            node("case-b", "TWIN", NodeKind::File),
            node("slash", "a/b", NodeKind::File),
        ],
        "etc" => vec![link("localtime", "localtime", Some("/usr/share/zoneinfo"))],
        "usr" => vec![
            node("usr-lib", "lib", NodeKind::Dir),
            node("usr-bin", "bin", NodeKind::Dir),
        ],
        "usr-bin" => vec![node("bash", "bash", NodeKind::File)],
        _ => Vec::new(),
    }
}

fn drive(mut resolution: PathResolution, case: CaseRule) -> Result<Resolved, PathError> {
    while let Some(mut lookup) = resolution.next_lookup() {
        for entry in tree(lookup.parent()) {
            lookup.offer(entry);
        }
        let rule = if lookup.needs_case_rule() {
            case
        } else {
            CaseRule::Sensitive
        };
        resolution.enter(lookup, rule)?;
    }
    Ok(resolution.finish())
}

fn components(path: &str) -> Vec<String> {
    path.split('/').map(str::to_owned).collect()
}

fn below_volume(path: &str, last_link: LastLink) -> Result<Resolved, PathError> {
    drive(
        PathResolution::below(
            &entries(&[("vol", "part:0")]),
            &components(path),
            last_link,
            1,
        ),
        CaseRule::Sensitive,
    )
}

#[test]
fn a_floor_keeps_dot_dot_inside_the_volume() {
    let volume = ("vol", "part:0");
    for path in ["etc", "../../etc", "/etc", "usr/../etc/."] {
        assert_eq!(
            below_volume(path, LastLink::Follow).unwrap().location,
            entries(&[volume, ("etc", "etc")]),
            "{path}"
        );
    }
    // Without a floor `..` reaches the evidence root and its other volumes.
    assert_eq!(
        drive(
            PathResolution::new(&entries(&[volume]), "../other", LastLink::Follow),
            CaseRule::Sensitive,
        )
        .unwrap()
        .location,
        entries(&[("other", "part:1")])
    );
    assert_eq!(
        below_volume("..", LastLink::Follow).unwrap().location,
        entries(&[volume])
    );
    // A component is one name, even when the name holds a `/`.
    let slash = drive(
        PathResolution::below(&entries(&[volume]), &["a/b".into()], LastLink::Keep, 1),
        CaseRule::Sensitive,
    )
    .unwrap();
    assert_eq!(slash.location, entries(&[volume, ("a/b", "slash")]));
}

#[test]
fn links_resolve_within_their_volume_and_the_last_one_only_when_asked() {
    let volume = ("vol", "part:0");
    let bash = entries(&[volume, ("usr", "usr"), ("bin", "usr-bin"), ("bash", "bash")]);
    for path in ["bin/bash", "lib/../bin/bash", "escape/../usr/bin/bash"] {
        let resolved = below_volume(path, LastLink::Follow).unwrap();
        assert_eq!(resolved.location, bash, "{path}");
        assert_eq!(resolved.node.map(|node| node.id), Some("bash".into()));
    }
    let kept = below_volume("bin", LastLink::Keep).unwrap();
    assert_eq!(kept.location, entries(&[volume, ("bin", "bin-link")]));
    assert_eq!(kept.node.map(|node| node.kind), Some(NodeKind::Symlink));
    assert_eq!(
        below_volume("bin", LastLink::Follow).unwrap().location,
        entries(&[volume, ("usr", "usr"), ("bin", "usr-bin")])
    );
}

#[test]
fn failures_name_the_directory_and_the_link_being_followed() {
    let volume = ("vol", "part:0");
    assert_eq!(
        below_volume("etc/localtime/UTC", LastLink::Follow).unwrap_err(),
        PathError::NotFound {
            parent: entries(&[volume, ("usr", "usr")]),
            name: "share".into(),
            following: Some(FollowedLink {
                location: entries(&[volume, ("etc", "etc"), ("localtime", "localtime")]),
                target: "/usr/share/zoneinfo".into(),
            }),
        }
    );
    assert_eq!(
        below_volume("loop-a", LastLink::Follow).unwrap_err(),
        PathError::TooManyLinks {
            path: "loop-a".into()
        }
    );
    assert_eq!(
        below_volume("dangling", LastLink::Follow).unwrap_err(),
        PathError::MissingTarget {
            link: entries(&[volume, ("dangling", "dangling")])
        }
    );
    assert_eq!(
        below_volume("drive/x", LastLink::Follow).unwrap_err(),
        PathError::WindowsTarget {
            link: entries(&[volume, ("drive", "drive")]),
            target: r"C:\Users".into(),
        }
    );
    // A link that is not followed needs no readable target.
    assert!(below_volume("dangling", LastLink::Keep).is_ok());
}

#[test]
fn folded_names_need_the_directory_case_rule_and_stay_unique() {
    let start = entries(&[("vol", "part:0")]);
    let resolve = |path: &str, case| {
        drive(
            PathResolution::below(&start, &components(path), LastLink::Follow, 1),
            case,
        )
    };
    assert_eq!(
        resolve("file.TXT", CaseRule::Insensitive)
            .unwrap()
            .node
            .map(|node| node.name),
        Some("File.txt".into())
    );
    assert!(matches!(
        resolve("file.TXT", CaseRule::Sensitive),
        Err(PathError::NotFound { .. })
    ));
    assert!(matches!(
        resolve("twin", CaseRule::Insensitive),
        Err(PathError::Ambiguous { folded: true, .. })
    ));
    assert_eq!(
        resolve("TWIN", CaseRule::Insensitive)
            .unwrap()
            .node
            .map(|node| node.id),
        Some("case-b".into())
    );
}

#[test]
fn root_ids_and_names_collide_into_ambiguity() {
    let mut lookup = PathResolution::new(&[], "/part:0", LastLink::Follow)
        .next_lookup()
        .unwrap();
    lookup.offer(node("part:0", "vol", NodeKind::Dir));
    lookup.offer(node("part:2", "part:0", NodeKind::Dir));
    let mut resolution = PathResolution::new(&[], "/part:0", LastLink::Follow);
    resolution.next_lookup();
    assert!(matches!(
        resolution.enter(lookup, CaseRule::Insensitive),
        Err(PathError::Ambiguous { folded: false, .. })
    ));
}

#[test]
fn folded_matches_follow_each_file_systems_case_rule() {
    let matches =
        |id: &str, name: &str, wanted: &str| folded_match(id, name, wanted, &wanted.to_lowercase());
    // NTFS, FAT, exFAT and HPFS ignore Unicode case.
    assert!(matches("ntfs:part:0:5", "Café.txt", "CAFÉ.TXT"));
    assert!(matches(
        "hpfs:part:0:/Read Me.txt",
        "Read Me.txt",
        "READ ME.TXT"
    ));
    // The Xbox file systems fold ASCII letters only.
    for id in ["fatx:part:0:/Cache", "xdvdfs:part:1:/Textures"] {
        assert!(matches(id, "Café", "CAFé"), "{id}");
        assert!(!matches(id, "Café", "CAFÉ"), "{id}");
    }
    // MFS compares names as the classic Mac OS does.
    assert!(matches("mfs:part:0:/Résumé", "Résumé", "RÉSUMÉ"));
    assert!(!matches("mfs:part:0:/Résumé", "Résumé", "Résumé ⟨v2⟩"));
}

#[test]
fn locked_partition_roots_answer_to_their_unlocked_address() {
    assert!(root_id_matches("unsupported:3", "part:3"));
    assert!(root_id_matches("unsupported:3", "unsupported:3"));
    assert!(root_id_matches("part:3", "part:3"));
    assert!(!root_id_matches("unsupported:3", "part:4"));
    assert!(!root_id_matches("part:3", "unsupported:3"));
    assert!(!root_id_matches("unsupported:3", "3"));
}
