//! Chunks answer as the former hit table did.
//!
//! Generated hits go into an in-memory table of the former schema (with its
//! lowercase copies) and, through [`HitWriter`], into several chunks; digest
//! batches update both. Random page queries then run as the former SQL (kept
//! here as the reference) and through [`page`] and [`export_rows`], and the
//! files still without an MD5 are listed both ways, before and after
//! [`finish`] merges the chunks; the answers must be equal.

use super::test_support::sample_meta;
use super::*;

struct Lcg(u64);

impl Lcg {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound.max(1)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

const CONTEXTS: [&str; 6] = [
    "user=admin password=Secret",
    "line one\r\nline two PASSWORD\nline three",
    "密码 is the Chinese word for password",
    "Äpfel und Birnen\npassword",
    "",
    "trailing\r",
];

fn hit(random: &mut Lcg, seq: u64) -> GlobalSearchHit {
    let node = random.below(12);
    let long = "x".repeat(200 + random.below(100) as usize);
    let context = match random.below(8) {
        6 => format!("{long}\npassword {long}"),
        7 => (0..30)
            .map(|line| format!("l{line}"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => random.pick(&CONTEXTS).to_string(),
    };
    let preview = match random.below(10) {
        // A preview the context does not give: kept as stored.
        0 => "custom preview PASSWORD".to_string(),
        _ => crate::core::search::global_search_scan::preview_of(&context),
    };
    GlobalSearchHit {
        hit_seq: seq,
        node_id: format!("ntfs:part:2:{node}"),
        volume_key: "part:2".to_string(),
        file_path: format!(
            "part:2:/{}/File{node}.TXT",
            random.pick(&["Windows", "Users/Ålice", "tmp"])
        ),
        file_name: format!("File{node}.TXT"),
        file_size: 4096 + node,
        file_offset: seq * 7,
        match_len: 8,
        encoding: random.pick(&["UTF-8", "GBK", "UTF-16LE"]).to_string(),
        pattern: random.pick(&["password", "Secret", "密码"]).to_string(),
        pattern_kind: random.pick(&["keyword", "regex"]).to_string(),
        match_count: 3,
        context_preview: preview,
        context_full: context,
        // One file's hits were written with an MD5, and one source is a region.
        md5: if node == 6 { "w6" } else { "" }.to_string(),
        sha256: String::new(),
        source_kind: if node == 10 { "unallocated" } else { "file" }.to_string(),
    }
}

/// The former table, holding `hits` and the digest `batches` as the former writers left them.
fn reference_table(
    search_id: &str,
    hits: &[GlobalSearchHit],
    batches: &[Vec<(String, String, String)>],
) -> Connection {
    let conn = Connection::open_in_memory().expect("memory db");
    conn.execute_batch(
        "CREATE TABLE global_search_hits (
            search_id TEXT NOT NULL, hit_seq INTEGER NOT NULL,
            node_id TEXT NOT NULL DEFAULT '', volume_key TEXT NOT NULL DEFAULT '',
            file_path TEXT NOT NULL DEFAULT '', file_path_low TEXT NOT NULL DEFAULT '',
            file_name TEXT NOT NULL DEFAULT '', file_name_low TEXT NOT NULL DEFAULT '',
            file_size INTEGER NOT NULL DEFAULT 0, file_offset INTEGER NOT NULL DEFAULT 0,
            match_len INTEGER NOT NULL DEFAULT 0, encoding TEXT NOT NULL DEFAULT '',
            pattern TEXT NOT NULL DEFAULT '', pattern_low TEXT NOT NULL DEFAULT '',
            pattern_kind TEXT NOT NULL DEFAULT 'keyword', match_count INTEGER NOT NULL DEFAULT 0,
            context_preview TEXT NOT NULL DEFAULT '', context_full TEXT NOT NULL DEFAULT '',
            context_low TEXT NOT NULL DEFAULT '', md5 TEXT NOT NULL DEFAULT '',
            sha256 TEXT NOT NULL DEFAULT '', source_kind TEXT NOT NULL DEFAULT 'file',
            PRIMARY KEY (search_id, hit_seq)
        );",
    )
    .expect("schema");
    for hit in hits {
        conn.execute(
            "INSERT INTO global_search_hits VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
            rusqlite::params![
                search_id,
                hit.hit_seq as i64,
                hit.node_id,
                hit.volume_key,
                hit.file_path,
                hit.file_path.to_lowercase(),
                hit.file_name,
                hit.file_name.to_lowercase(),
                hit.file_size as i64,
                hit.file_offset as i64,
                hit.match_len as i64,
                hit.encoding,
                hit.pattern,
                hit.pattern.to_lowercase(),
                hit.pattern_kind,
                hit.match_count as i64,
                hit.context_preview,
                hit.context_full,
                hit.context_preview.to_lowercase(),
                hit.md5,
                hit.sha256,
                hit.source_kind,
            ],
        )
        .expect("insert");
    }
    for (node, md5, sha256) in batches.iter().flatten() {
        conn.execute(
            "UPDATE global_search_hits
             SET md5 = CASE WHEN ?3 = '' THEN md5 ELSE ?3 END,
                 sha256 = CASE WHEN ?4 = '' THEN sha256 ELSE ?4 END
             WHERE search_id = ?1 AND node_id = ?2",
            rusqlite::params![search_id, node, md5, sha256],
        )
        .expect("hash");
    }
    conn
}

/// The files of the search without an MD5, as the former SQL listed them.
fn sql_unhashed(conn: &Connection, search_id: &str) -> Vec<String> {
    let mut statement = conn
        .prepare(
            "SELECT node_id FROM global_search_hits
             WHERE search_id = ?1 AND md5 = '' AND source_kind = 'file'
             GROUP BY node_id ORDER BY MIN(hit_seq)",
        )
        .expect("unhashed sql");
    statement
        .query_map([search_id], |row| row.get(0))
        .expect("unhashed")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows")
}

const HIT_COLUMNS: &str = "hit_seq, node_id, volume_key, file_path, file_name, file_size,
       file_offset, match_len, encoding, pattern, pattern_kind, match_count,
       context_preview, context_full, md5, sha256, source_kind";

fn sql_page(conn: &Connection, query: &GlobalSearchPageQuery) -> (u64, Vec<GlobalSearchHit>) {
    let mut clause = String::from("search_id = ?1");
    let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(query.search_id.clone())];
    if let Some(after_seq) = query.after_seq {
        clause.push_str(&format!(" AND hit_seq > ?{}", binds.len() + 1));
        binds.push(Box::new(after_seq as i64));
    }
    if let Some(keyword) = query
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|keyword| !keyword.is_empty())
    {
        let index = binds.len() + 1;
        clause.push_str(&format!(
            " AND (context_low LIKE ?{index} ESCAPE '\\' OR file_name_low LIKE ?{index} ESCAPE '\\'
                   OR file_path_low LIKE ?{index} ESCAPE '\\' OR pattern_low LIKE ?{index} ESCAPE '\\')"
        ));
        let escaped = keyword
            .to_lowercase()
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        binds.push(Box::new(format!("%{escaped}%")));
    }
    let partition = match query.distinct {
        GlobalSearchDistinct::Md5 => "CASE WHEN md5 = '' THEN node_id ELSE 'md5:' || md5 END",
        GlobalSearchDistinct::Sha256 => {
            "CASE WHEN sha256 = '' THEN node_id ELSE 'sha:' || sha256 END"
        }
        GlobalSearchDistinct::None | GlobalSearchDistinct::File => "node_id",
    };
    let source = if query.distinct == GlobalSearchDistinct::None {
        format!("SELECT {HIT_COLUMNS} FROM global_search_hits WHERE {clause}")
    } else {
        format!(
            "SELECT {HIT_COLUMNS} FROM (SELECT *, ROW_NUMBER() OVER (PARTITION BY {partition} ORDER BY hit_seq) AS rn
             FROM global_search_hits WHERE {clause}) WHERE rn = 1"
        )
    };
    let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(AsRef::as_ref).collect();
    let total: i64 = conn
        .query_row(
            &format!("SELECT COUNT(*) FROM ({source})"),
            refs.as_slice(),
            |row| row.get(0),
        )
        .expect("total");
    let limit = i64::try_from(query.limit).unwrap_or(-1);
    let mut statement = conn
        .prepare(&format!(
            "{source} ORDER BY hit_seq LIMIT {limit} OFFSET {}",
            query.skip
        ))
        .expect("page sql");
    let items = statement
        .query_map(refs.as_slice(), |row| {
            Ok(GlobalSearchHit {
                hit_seq: from_sqlite(row.get(0)?),
                node_id: row.get(1)?,
                volume_key: row.get(2)?,
                file_path: row.get(3)?,
                file_name: row.get(4)?,
                file_size: from_sqlite(row.get(5)?),
                file_offset: from_sqlite(row.get(6)?),
                match_len: from_sqlite(row.get(7)?),
                encoding: row.get(8)?,
                pattern: row.get(9)?,
                pattern_kind: row.get(10)?,
                match_count: from_sqlite(row.get(11)?),
                context_preview: row.get(12)?,
                context_full: row.get(13)?,
                md5: row.get(14)?,
                sha256: row.get(15)?,
                source_kind: row.get(16)?,
            })
        })
        .expect("page")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows");
    (total as u64, items)
}

fn compare(case_dir: &Path, conn: &Connection, random: &mut Lcg, rounds: usize, label: &str) {
    for case in 0..rounds {
        let query = GlobalSearchPageQuery {
            search_id: "search-1".to_string(),
            skip: random.below(40),
            limit: *random.pick(&[1, 5, 30, 1000]),
            keyword: random.below(2).eq(&0).then(|| {
                random
                    .pick(&[
                        "password", "PASSWORD", "file3", "ålice", "密码", " / line", "custom", "%",
                        "_t", "  ",
                    ])
                    .to_string()
            }),
            distinct: *random.pick(&[
                GlobalSearchDistinct::None,
                GlobalSearchDistinct::File,
                GlobalSearchDistinct::Md5,
                GlobalSearchDistinct::Sha256,
            ]),
            after_seq: random.below(3).eq(&0).then(|| random.below(150)),
        };
        let page = page(case_dir, "image-1", &query).expect("page");
        let (total, items) = sql_page(conn, &query);
        assert_eq!(page.total, total, "{label} case {case}: total of {query:?}");
        assert_eq!(page.items, items, "{label} case {case}: page of {query:?}");
        let mut exported = Vec::new();
        export_rows(case_dir, "image-1", &query, |hit| {
            exported.push(hit);
            Ok(())
        })
        .expect("export");
        let everything = sql_page(
            conn,
            &GlobalSearchPageQuery {
                skip: 0,
                limit: u64::MAX,
                ..query.clone()
            },
        )
        .1;
        assert_eq!(
            exported, everything,
            "{label} case {case}: export of {query:?}"
        );
    }
}

#[test]
fn chunks_answer_every_query_as_the_hit_table_did() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut random = Lcg(7);
    create_running(dir.path(), &sample_meta("search-1", "running")).expect("create");
    let hits: Vec<GlobalSearchHit> = (0..400).map(|seq| hit(&mut random, seq)).collect();
    // Four chunks of the one search.
    let mut writer = HitWriter::open(dir.path(), "image-1", "search-1").expect("writer");
    for part in hits.chunks(100) {
        writer.append(part).expect("append");
        writer.flush().expect("flush");
    }
    let node = |index: u64| format!("ntfs:part:2:{index}");
    // CalcHash; an MD5 pass that also reaches files CalcHash hashed; a SHA-256 alone for the file
    // written with an MD5. Files share digests, and an empty digest keeps the stored one.
    let batches: Vec<Vec<(String, String, String)>> = vec![
        (0..12)
            .filter(|index| index % 3 == 1)
            .map(|index| {
                (
                    node(index),
                    format!("md5-{}", index / 4),
                    format!("{:064}", index / 6),
                )
            })
            .collect(),
        (0..12)
            .filter(|index| index % 3 == 2 || index % 4 == 1)
            .map(|index| (node(index), format!("md5-{}", index / 5), String::new()))
            .collect(),
        vec![(node(6), String::new(), "s-six".to_string())],
    ];
    for batch in &batches {
        writer.set_source_hashes(batch).expect("hashes");
    }
    drop(writer);
    let conn = reference_table("search-1", &hits, &batches);
    let unhashed = sql_unhashed(&conn, "search-1");
    assert_eq!(
        unhashed.iter().cloned().collect::<HashSet<String>>(),
        HashSet::from([node(0), node(3)]),
        "the generated hits leave files without an MD5"
    );
    assert_eq!(
        unhashed_file_sources(dir.path(), "image-1", "search-1").expect("unhashed"),
        unhashed
    );
    // The chunks of the search and the digest rows not merged into them.
    let stored = |dir: &Path| {
        let store = open_reader(dir, "image-1").expect("reader").expect("store");
        let chunks = chunks::chunk_records(&store, "search-1").expect("chunks");
        let digests: i64 = store
            .query_row("SELECT COUNT(*) FROM global_search_digest", [], |row| {
                row.get(0)
            })
            .expect("digests");
        (chunks.len(), digests)
    };
    assert_eq!(stored(dir.path()), (4, 10));
    compare(dir.path(), &conn, &mut random, 150, "chunked");

    let finished = GlobalSearchMeta {
        status: "success".to_string(),
        finished_ms: Some(2),
        ..sample_meta("search-1", "running")
    };
    finish(dir.path(), &finished).expect("finish");
    assert_eq!(
        stored(dir.path()),
        (1, 0),
        "finish merges the chunks and the digests"
    );
    assert_eq!(
        history_get(dir.path(), "image-1", "search-1")
            .expect("get")
            .expect("row")
            .record_count,
        400
    );
    compare(dir.path(), &conn, &mut random, 150, "merged");
    assert_eq!(
        unhashed_file_sources(dir.path(), "image-1", "search-1").expect("unhashed"),
        unhashed
    );

    // An MD5 pass on the finished search: its digests count at once, and the same once merged.
    let late = vec![
        (node(0), "md5-1".to_string(), String::new()),
        (node(4), String::new(), "s-late".to_string()),
    ];
    HitWriter::open(dir.path(), "image-1", "search-1")
        .expect("writer")
        .set_source_hashes(&late)
        .expect("late hashes");
    let conn = reference_table("search-1", &hits, &[batches, vec![late]].concat());
    assert_eq!(stored(dir.path()), (1, 2));
    compare(dir.path(), &conn, &mut random, 100, "hashed after the end");
    fold_digests(dir.path(), "image-1", "search-1");
    assert_eq!(
        stored(dir.path()),
        (1, 0),
        "the digests moved into the hits"
    );
    compare(dir.path(), &conn, &mut random, 100, "folded");
    // The merged chunk is the only file left.
    let files = std::fs::read_dir(case_paths::search_dir(dir.path(), "image-1"))
        .expect("dir")
        .count();
    assert_eq!(files, 1);
}
