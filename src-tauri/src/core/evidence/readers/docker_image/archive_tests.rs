//! Whole-archive composition: mixed layer encodings, whiteouts, hardlinks,
//! sparse layers and a layer large enough to leave the heap.

use super::*;
use flate2::{write::GzEncoder, Compression as GzipLevel};
use sha2::{Digest, Sha256};
use std::io::Write;

enum Member<'a> {
    Dir(&'a str),
    File(&'a str, &'a [u8]),
    Hardlink(&'a str, &'a str),
}

fn layer_tar(members: &[Member<'_>]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for member in members {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_mtime(1_700_000_000);
        match member {
            Member::Dir(path) => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(0o755);
                header.set_size(0);
                builder
                    .append_data(&mut header, path, std::io::empty())
                    .unwrap();
            }
            Member::File(path, data) => {
                header.set_size(data.len() as u64);
                builder.append_data(&mut header, path, *data).unwrap();
            }
            Member::Hardlink(path, target) => {
                header.set_entry_type(tar::EntryType::Link);
                header.set_size(0);
                builder.append_link(&mut header, path, target).unwrap();
            }
        }
    }
    builder.into_inner().unwrap()
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), GzipLevel::fast());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// An OCI image-layout archive holding `layers` as (media type, blob).
fn oci_archive(layers: &[(&str, Vec<u8>)]) -> tempfile::NamedTempFile {
    let config = br#"{"architecture":"amd64","os":"linux"}"#.to_vec();
    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": digest(&config),
            "size": config.len(),
        },
        "layers": layers.iter().map(|(media_type, blob)| serde_json::json!({
            "mediaType": media_type,
            "digest": digest(blob),
            "size": blob.len(),
        })).collect::<Vec<_>>(),
    })
    .to_string()
    .into_bytes();
    let index = serde_json::json!({
        "schemaVersion": 2,
        "manifests": [{
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "digest": digest(&manifest),
            "size": manifest.len(),
            "annotations": {"org.opencontainers.image.ref.name": "fixture/compose:test"},
        }],
    })
    .to_string()
    .into_bytes();
    let mut blobs = vec![config, manifest];
    blobs.extend(layers.iter().map(|(_, blob)| blob.clone()));
    let mut members = vec![("index.json".to_string(), index)];
    for blob in blobs {
        let name = format!("blobs/sha256/{}", &digest(&blob)["sha256:".len()..]);
        members.push((name, blob));
    }
    let mut builder = tar::Builder::new(Vec::new());
    for (name, data) in &members {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        builder.append_data(&mut header, name, &data[..]).unwrap();
    }
    let mut file = tempfile::Builder::new().suffix(".tar").tempfile().unwrap();
    file.write_all(&builder.into_inner().unwrap()).unwrap();
    file.flush().unwrap();
    file
}

fn names(image: &DockerImage, path: &str) -> Vec<String> {
    image
        .children(path)
        .into_iter()
        .map(|entry| entry.path.clone())
        .collect()
}

#[test]
fn layers_of_every_encoding_merge_into_one_tree() {
    let base = layer_tar(&[
        Member::Dir("etc"),
        Member::File("etc/passwd", b"root:x:0:0\n"),
        Member::File("etc/os-release", b"ID=fixture\n"),
        Member::Dir("opt"),
        Member::Dir("opt/app"),
        Member::File("opt/app/data.bin", b"lower data"),
        Member::File("opt/app-2", b"sibling"),
        Member::Dir("var"),
        Member::Dir("var/cache"),
        Member::File("var/cache/old.txt", b"old"),
    ]);
    let middle = layer_tar(&[
        Member::File("etc/.wh.passwd", b""),
        Member::File("var/cache/.wh..wh..opq", b""),
        Member::File("var/cache/new.txt", b"new"),
        Member::Hardlink("etc/os-release-link", "etc/os-release"),
        Member::File("opt/app", b"a file over a directory"),
    ]);
    // Written by a builder that leaves out parent directory entries.
    let sparse = layer_tar(&[Member::File("srv/www/index.html", b"<html></html>")]);
    let archive = oci_archive(&[
        ("application/vnd.oci.image.layer.v1.tar+gzip", gzip(&base)),
        (
            "application/vnd.oci.image.layer.v1.tar+zstd",
            zstd::stream::encode_all(&middle[..], 3).unwrap(),
        ),
        ("application/vnd.oci.image.layer.v1.tar", sparse),
    ]);
    let image = DockerImage::open(archive.path()).unwrap();

    assert_eq!(image.repo_tags(), ["fixture/compose:test"]);
    assert_eq!(names(&image, ""), ["etc", "opt", "srv", "var"]);
    assert_eq!(
        names(&image, "/etc"),
        ["etc/os-release", "etc/os-release-link"]
    );
    assert_eq!(names(&image, "opt"), ["opt/app", "opt/app-2"]);
    assert_eq!(image.lookup("opt/app").unwrap().kind, EntryKind::File);
    assert!(image.lookup("opt/app/data.bin").is_none());
    assert_eq!(names(&image, "var/cache"), ["var/cache/new.txt"]);
    assert_eq!(names(&image, "srv"), ["srv/www"]);
    assert_eq!(image.lookup("srv/www").unwrap().kind, EntryKind::Dir);
    assert_eq!(
        image.read("srv/www/index.html", usize::MAX).unwrap(),
        b"<html></html>"
    );

    let link = image.lookup("etc/os-release-link").unwrap();
    assert_eq!(link.size, b"ID=fixture\n".len() as u64);
    assert_eq!(
        image.read("etc/os-release-link", usize::MAX).unwrap(),
        b"ID=fixture\n"
    );
    assert_eq!(image.read_range("opt/app", 2, 4).unwrap(), b"file");
    assert_eq!(image.read_range("opt/app", 20, 100).unwrap(), b"ory");
    assert!(image.read_range("opt/app", 1 << 40, 4).unwrap().is_empty());
    assert!(image.read_range("var", 0, 4).is_err());
}

#[test]
fn large_compressed_layer_is_read_back_from_its_mapped_file() {
    let length = layer_data::IN_MEMORY_LIMIT + 4096;
    let data = (0..length)
        .map(|index| (index % 239) as u8)
        .collect::<Vec<_>>();
    let base = layer_tar(&[Member::Dir("data"), Member::File("data/big.bin", &data)]);
    let upper = layer_tar(&[Member::File("data/small.txt", b"small")]);
    let archive = oci_archive(&[
        ("application/vnd.oci.image.layer.v1.tar+gzip", gzip(&base)),
        ("application/vnd.oci.image.layer.v1.tar+gzip", gzip(&upper)),
    ]);
    let image = DockerImage::open(archive.path()).unwrap();

    assert!(matches!(
        image.layers()[0].bytes,
        LayerBytes::Spilled { .. }
    ));
    assert!(matches!(image.layers()[1].bytes, LayerBytes::Decoded(_)));
    assert_eq!(image.layers()[0].uncompressed_size, base.len() as u64);
    assert_eq!(image.read("data/big.bin", usize::MAX).unwrap(), data);
    let offset = length - 10_000;
    assert_eq!(
        image
            .read_range("data/big.bin", offset as u64, 20_000)
            .unwrap(),
        &data[offset..]
    );
    let mut streamed = 0usize;
    image
        .stream("data/big.bin", 1 << 20, |chunk| {
            assert_eq!(chunk, &data[streamed..streamed + chunk.len()]);
            streamed += chunk.len();
            Ok(())
        })
        .unwrap();
    assert_eq!(streamed, length);
    assert_eq!(names(&image, "data"), ["data/big.bin", "data/small.txt"]);
}
