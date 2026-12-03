use super::*;

fn hit(seq: u64, node: &str, preview: Option<&'static str>) -> HitFields<'static> {
    let node: &'static str = Box::leak(node.to_owned().into_boxed_str());
    HitFields {
        seq,
        node_id: node,
        volume_key: "part:2",
        file_path: "part:2:/Windows/x.dat",
        file_name: "x.dat",
        file_size: 4096,
        source_kind: "file",
        md5: "",
        sha256: "",
        file_offset: seq * 10,
        match_len: 8,
        match_count: 3,
        encoding: if seq.is_multiple_of(2) {
            "UTF-8"
        } else {
            "GBK"
        },
        pattern: "password",
        pattern_kind: "keyword",
        context: "line one\nline two password",
        preview,
    }
}

#[test]
fn hits_read_back_with_shared_sources() {
    let mut builder = ChunkBuilder::new(b"m".to_vec());
    builder.push(&hit(0, "n-1", None)).unwrap();
    builder.push(&hit(3, "n-1", Some("custom"))).unwrap();
    builder.push(&hit(4, "n-2", Some(""))).unwrap();
    assert!(
        builder.push(&hit(4, "n-2", None)).is_err(),
        "sequence must ascend"
    );
    let chunk = builder.finish().unwrap().into_chunk().unwrap();
    chunk.verify().unwrap();
    assert_eq!(chunk.row_count(), 3);
    assert_eq!(chunk.meta(), b"m");
    let sources = chunk.sources().unwrap();
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].node_id, "n-1");
    assert_eq!(chunk.source_of(1).unwrap(), 0);
    assert_eq!(chunk.source_of(2).unwrap(), 1);
    assert_eq!(chunk.preview(0).unwrap(), None);
    assert_eq!(chunk.preview(1).unwrap(), Some("custom"));
    assert_eq!(chunk.preview(2).unwrap(), Some(""));
    let second = chunk.hit(1).unwrap();
    assert_eq!(
        (second.seq, second.encoding.as_str(), second.file_offset),
        (3, "GBK", 30)
    );
    assert_eq!(chunk.first_after(0), 1);
    assert_eq!(chunk.first_after(3), 2);
    assert_eq!(chunk.first_after(u64::MAX), 3);
    assert_eq!(
        chunk.patterns().unwrap(),
        [("password".to_owned(), "keyword".to_owned())]
    );

    // Copying every row into a new chunk reproduces the chunk.
    let mut copy = ChunkBuilder::new(b"m".to_vec());
    let mut reader = chunk.view().reader();
    for row in 0..chunk.row_count() {
        copy.push(&reader.fields(row).unwrap()).unwrap();
    }
    let copied = copy.finish().unwrap().into_chunk().unwrap();
    for row in 0..chunk.row_count() {
        assert_eq!(copied.hit(row).unwrap(), chunk.hit(row).unwrap());
    }
    assert_eq!(copied.sources().unwrap(), chunk.sources().unwrap());
}

#[test]
fn a_scan_covers_every_row_in_order() {
    let mut builder = ChunkBuilder::new(Vec::new());
    for seq in 0..400 {
        let context: &'static str = Box::leak(format!("context {seq}").into_boxed_str());
        builder
            .push(&HitFields {
                context,
                ..hit(seq, "n-1", None)
            })
            .unwrap();
    }
    let chunk = builder.finish().unwrap().into_chunk().unwrap();
    chunk.verify().unwrap();
    let parts = chunk
        .view()
        .scan(30..400, |reader, rows| {
            rows.map(|row| reader.context(row).map(str::to_owned))
                .collect::<Result<Vec<_>, crate::ColumnError>>()
        })
        .unwrap();
    assert!(parts.len() > 1, "the rows were scanned in several ranges");
    let contexts: Vec<String> = parts.concat();
    let expected: Vec<String> = (30..400).map(|seq| format!("context {seq}")).collect();
    assert_eq!(contexts, expected);
}
