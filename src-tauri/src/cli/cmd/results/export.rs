//! `results export`: every page of a records read into a new file, as
//! JSON lines or CSV. Each page is its own short read and the cursor pins
//! the runs the export started on, so a run replaced meanwhile fails the
//! export instead of mixing publications. The file appears only once the
//! export is complete, and never replaces an existing one.

use std::{
    io::{BufWriter, Write as _},
    path::Path,
};

use serde_json::{json, Value};

use super::{
    page, read_scope,
    source::{address_sources, ResultSource},
    ExportArgs, ExportFormat, Filters,
};
use crate::{
    cli::{CliError, Output},
    core::analysis::results::{
        record_query::{self, StoredRecord, MAX_PAGE_LIMIT},
        result_read::RowsPage,
    },
};

pub fn export_rows(source: &ResultSource, export: &ExportArgs) -> Result<Output, CliError> {
    let destination = export.output.as_path();
    if destination.exists() {
        return Err(CliError::new(
            "alreadyExists",
            format!(
                "{} 已存在：导出从不覆盖已有文件，什么也没有写入；请换一个新的输出路径",
                export.output.text()
            ),
        ));
    }
    if let Some(media) = &export.media {
        if media.as_path().exists() {
            return Err(CliError::new(
                "alreadyExists",
                format!(
                    "{} 已存在：媒体导出到一个新目录，什么也没有写入；请换一个新的目录",
                    media.text()
                ),
            ));
        }
    }
    let (alias, image_id) = source.resolve(export.scope.evidence.as_deref())?;
    let Some(connection) = source.records(&image_id)? else {
        return Err(source.not_produced(&image_id, &export.scope.record_type));
    };
    let mut media_files: u64 = 0;
    let scope = read_scope(&export.scope);
    let filters = Filters::parse(&export.filter)?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    let mut count: u64 = 0;
    let mut first: Option<RowsPage> = None;
    let mut cursor: Option<String> = None;
    {
        let mut writer = BufWriter::new(file.as_file_mut());
        loop {
            let mut current = page(
                source,
                &connection,
                &image_id,
                &filters.query(&scope, &export.filter, MAX_PAGE_LIMIT, cursor.as_deref()),
            )?;
            if first.is_none() && export.format == ExportFormat::Csv {
                let header: Vec<String> = ["recordId", "runId", "title"]
                    .into_iter()
                    .map(str::to_owned)
                    .chain(current.columns.iter().map(|column| column.id.clone()))
                    .chain(["sources".to_owned()])
                    .collect();
                writeln!(writer, "{}", csv_line(&header))?;
            }
            for item in &current.items {
                write_record(&mut writer, export.format, item, &current, &alias)?;
                if let Some(media) = &export.media {
                    media_files += save_media(&connection, media.as_path(), item, &current)?;
                }
                count += 1;
            }
            cursor = current.next_cursor.take();
            current.items.clear();
            first.get_or_insert(current);
            if cursor.is_none() {
                break;
            }
        }
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    file.persist_noclobber(destination)
        .map_err(|error| CliError::from(error.error))?;
    let first = first.ok_or_else(|| crate::cli::internal_error("导出没有读到任何一页"))?;
    let mut value = json!({
        "output": export.output.text(),
        "format": export.format,
        "evidence": alias,
        "recordType": first.record_type,
        "count": count,
        "runs": first.runs,
    });
    if let Some(media) = &export.media {
        value["media"] = json!({ "directory": media.text(), "files": media_files });
    }
    Ok(Output::json(value))
}

/// Saves the record's `blob` values under `directory` as
/// `<record id>-<field>.<extension>`; how many it wrote. `file` values stay
/// in the evidence: their address goes to `export`.
fn save_media(
    connection: &rusqlite::Connection,
    directory: &Path,
    item: &StoredRecord,
    page: &RowsPage,
) -> Result<u64, CliError> {
    let Ok(record_id) = item.record_id.parse::<i64>() else {
        return Ok(0);
    };
    let mut written = 0;
    // Columns of a trait read are roles, not fields: its media are exported
    // by record type.
    for column in page.columns.iter().filter(|column| column.kind == "blob") {
        let Some(blob) = record_query::record_blob(connection, record_id, &column.id)? else {
            continue;
        };
        std::fs::create_dir_all(directory)?;
        let extension = media_extension(&blob.mime);
        let path = directory.join(format!("{record_id}-{}.{extension}", column.id));
        let mut output = std::fs::File::create_new(&path)?;
        output.write_all(&blob.bytes)?;
        written += 1;
    }
    Ok(written)
}

/// A file name extension for a MIME type (`bin` when unknown).
fn media_extension(mime: &str) -> &'static str {
    match mime.split(';').next().unwrap_or_default().trim() {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/heic" => "heic",
        "audio/mpeg" => "mp3",
        "audio/mp4" | "audio/aac" => "m4a",
        "audio/ogg" => "ogg",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/amr" => "amr",
        "audio/silk" => "silk",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        "text/plain" => "txt",
        "application/pdf" => "pdf",
        _ => "bin",
    }
}

fn write_record(
    writer: &mut impl std::io::Write,
    format: ExportFormat,
    item: &StoredRecord,
    page: &RowsPage,
    alias: &str,
) -> Result<(), CliError> {
    let mut sources = serde_json::to_value(&item.sources)?;
    address_sources(&mut sources, alias);
    let files = super::source::file_fields(&page.columns);
    let mut values = serde_json::to_value(&item.values)?;
    super::source::address_file_values(&mut values, &files, alias);
    match format {
        ExportFormat::Jsonl => {
            let mut value = serde_json::to_value(item)?;
            value["sources"] = sources;
            value["values"] = values;
            writeln!(writer, "{}", serde_json::to_string(&value)?)?;
        }
        ExportFormat::Csv => {
            let mut cells = vec![
                item.record_id.clone(),
                item.run_id.clone(),
                item.title.clone(),
            ];
            for column in &page.columns {
                let value = values.get(&column.id).unwrap_or(&Value::Null);
                // A file cell is the address `export` takes.
                cells.push(match value.get("address") {
                    Some(Value::String(address)) if files.contains(&column.id) => address.clone(),
                    _ => cell(value),
                });
            }
            cells.push(
                sources
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|source| source["address"].as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default(),
            );
            writeln!(writer, "{}", csv_line(&cells))?;
        }
    }
    Ok(())
}

/// A value as a CSV cell: text as is, everything else as JSON.
fn cell(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn csv_line(cells: &[String]) -> String {
    cells
        .iter()
        .map(|cell| crate::commands::quote_csv_field(cell))
        .collect::<Vec<_>>()
        .join(",")
}
