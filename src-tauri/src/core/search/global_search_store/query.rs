//! query implementation.
use super::*;

/// Build a lowercase LIKE parameter by escaping percent, underscore, and backslash and wrapping it
/// in percent signs.
pub(super) fn like_needle(keyword: &str) -> String {
    let escaped = keyword
        .to_lowercase()
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

/// Build the shared WHERE clause from search ID, incremental cursor, and keyword filter. Return the
/// SQL and bind arguments in order. Reuse a numbered `?N` placeholder across the four keyword
/// columns.
pub(super) fn build_where(
    query: &GlobalSearchPageQuery,
) -> (String, Vec<Box<dyn rusqlite::ToSql>>) {
    let mut clause = String::from("search_id = ?1");
    let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(query.search_id.clone())];
    if let Some(after_seq) = query.after_seq {
        let index = binds.len() + 1;
        clause.push_str(&format!(" AND hit_seq > ?{index}"));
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
            " AND (context_low LIKE ?{index} ESCAPE '\\'
                 OR file_name_low LIKE ?{index} ESCAPE '\\'
                 OR file_path_low LIKE ?{index} ESCAPE '\\'
                 OR pattern_low LIKE ?{index} ESCAPE '\\')"
        ));
        binds.push(Box::new(like_needle(keyword)));
    }
    (clause, binds)
}

/// PARTITION BY expression for the deduplication group. A hit without the digest stays in its
/// file's group; node ids never start with a digest prefix.
pub(super) fn distinct_partition(distinct: GlobalSearchDistinct) -> &'static str {
    match distinct {
        GlobalSearchDistinct::None | GlobalSearchDistinct::File => "node_id",
        GlobalSearchDistinct::Md5 => "CASE WHEN md5 = '' THEN node_id ELSE 'md5:' || md5 END",
        GlobalSearchDistinct::Sha256 => {
            "CASE WHEN sha256 = '' THEN node_id ELSE 'sha:' || sha256 END"
        }
    }
}

/// The node ids of the files a search hit that have no MD5 yet, once each, in the order of their
/// first hit. Unallocated space and partition gaps are left out: they are regions, not files, and
/// can be far larger than any file. Returns nothing when the evidence was never searched.
pub fn unhashed_file_sources(
    case_dir: &Path,
    image_id: &str,
    search_id: &str,
) -> anyhow::Result<Vec<String>> {
    let Some(conn) = open_reader(case_dir, image_id)? else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(
        "SELECT node_id FROM global_search_hits
         WHERE search_id = ?1 AND md5 = '' AND source_kind = 'file'
         GROUP BY node_id ORDER BY MIN(hit_seq)",
    )?;
    let rows = stmt.query_map(rusqlite::params![search_id], |row| row.get(0))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Read one hit page and the count under the same criteria.
pub fn page(
    case_dir: &Path,
    image_id: &str,
    query: &GlobalSearchPageQuery,
) -> anyhow::Result<GlobalSearchPage> {
    let empty = || GlobalSearchPage {
        search_id: query.search_id.clone(),
        items: Vec::new(),
        total: 0,
    };
    let Some(conn) = open_reader(case_dir, image_id)? else {
        return Ok(empty());
    };
    let (where_clause, binds) = build_where(query);
    let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(|value| value.as_ref()).collect();

    let items = if query.distinct == GlobalSearchDistinct::None {
        let sql = format!(
            "SELECT {HIT_COLUMNS} FROM global_search_hits
             WHERE {where_clause} ORDER BY hit_seq LIMIT ?{} OFFSET ?{}",
            binds.len() + 1,
            binds.len() + 2
        );
        let mut stmt = conn.prepare(&sql)?;
        let limit = i64::try_from(query.limit).unwrap_or(i64::MAX);
        let offset = i64::try_from(query.skip).unwrap_or(0);
        let mut all_refs = refs.clone();
        all_refs.push(&limit);
        all_refs.push(&offset);
        let rows = stmt.query_map(all_refs.as_slice(), hit_from_row)?;
        rows.collect::<Result<Vec<_>, _>>()?
    } else {
        let partition = distinct_partition(query.distinct);
        let sql = format!(
            "SELECT {HIT_COLUMNS} FROM (
                 SELECT *, ROW_NUMBER() OVER (PARTITION BY {partition} ORDER BY hit_seq) AS rn
                 FROM global_search_hits WHERE {where_clause}
             )
             WHERE rn = 1 ORDER BY hit_seq LIMIT ?{} OFFSET ?{}",
            binds.len() + 1,
            binds.len() + 2
        );
        let mut stmt = conn.prepare(&sql)?;
        let limit = i64::try_from(query.limit).unwrap_or(i64::MAX);
        let offset = i64::try_from(query.skip).unwrap_or(0);
        let mut all_refs = refs.clone();
        all_refs.push(&limit);
        all_refs.push(&offset);
        let rows = stmt.query_map(all_refs.as_slice(), hit_from_row)?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    // Count all matches under the same criteria, including deduplication and cursor, without
    // paging.
    let total_sql = match query.distinct {
        GlobalSearchDistinct::None => {
            format!("SELECT COUNT(*) FROM global_search_hits WHERE {where_clause}")
        }
        GlobalSearchDistinct::File | GlobalSearchDistinct::Md5 | GlobalSearchDistinct::Sha256 => {
            format!(
                "SELECT COUNT(*) FROM (
                     SELECT DISTINCT {} FROM global_search_hits WHERE {where_clause})",
                distinct_partition(query.distinct)
            )
        }
    };
    let total: i64 = conn.query_row(&total_sql, refs.as_slice(), |row| row.get(0))?;

    Ok(GlobalSearchPage {
        search_id: query.search_id.clone(),
        items,
        total: total.max(0) as u64,
    })
}

/// Stream all export rows with the same filters and deduplication as the table. Call `sink` per row
/// to bound memory.
pub fn export_rows(
    case_dir: &Path,
    image_id: &str,
    query: &GlobalSearchPageQuery,
    mut sink: impl FnMut(GlobalSearchHit) -> anyhow::Result<()>,
) -> anyhow::Result<u64> {
    let Some(conn) = open_reader(case_dir, image_id)? else {
        return Ok(0);
    };
    let (where_clause, binds) = build_where(query);
    let refs: Vec<&dyn rusqlite::ToSql> = binds.iter().map(|value| value.as_ref()).collect();
    let sql = if query.distinct == GlobalSearchDistinct::None {
        format!(
            "SELECT {HIT_COLUMNS} FROM global_search_hits
             WHERE {where_clause} ORDER BY hit_seq"
        )
    } else {
        let partition = distinct_partition(query.distinct);
        format!(
            "SELECT {HIT_COLUMNS} FROM (
                 SELECT *, ROW_NUMBER() OVER (PARTITION BY {partition} ORDER BY hit_seq) AS rn
                 FROM global_search_hits WHERE {where_clause}
             ) WHERE rn = 1 ORDER BY hit_seq"
        )
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(refs.as_slice(), hit_from_row)?;
    let mut count = 0u64;
    for hit in rows {
        sink(hit?)?;
        count += 1;
    }
    Ok(count)
}
