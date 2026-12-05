# case-columns

Immutable columnar files for the event lists of a case: timeline segments
(`.lct`) and global search hit chunks (`.lch`). First-party code of
LovelyCarve; it does not depend on the application crate, which converts its
own row types in `core/timeline/timeline_store` and
`core/search/global_search_store`.

Both are derived data written once and then only read. A builder collects the
rows, lays them out as columns and writes one file to a new name; a reader
maps the file and answers from its columns. Nothing is updated in place: a
rebuild produces a new file, and the application's manifest (a small SQLite
table) names the files that are current.

## Container

A 64-byte header, sections that each start on an 8-byte boundary, and a
section table (`src/file.rs`). A section is one column: equally sized
little-endian elements of 1, 2, 4 or 8 bytes, or raw bytes. Each section has a
CRC-32, the table one of itself, the header one of its first 60 bytes.
Unsigned columns use the narrowest width that holds their largest value; an
empty section is left out and reads as empty.

Column encodings (`src/columns.rs`): strings as offsets plus bytes;
dictionaries (each distinct value once, rows hold its id); ascending times as
their distance from the first; sparse strings (only the rows that have a
value). Long texts are kept in blocks of about 64 KiB that are compressed on
their own (zstd, `src/packed.rs`): one string decodes one block, a page of
neighbouring rows a few, and a scan decodes every block it covers once, in row
ranges on several threads. On top of them, `src/split.rs` has split strings
(the text up to its last separator is a dictionary entry — a directory, an id's
volume part — and each row keeps the rest) and sparse strings.

## Timeline segments

Rows are events sorted by time, ties in arrival order. An event's class —
source application, data type, time role, source task — is stored once per
distinct combination; content is split at `/`, the source key at `:`; the
detail text is sparse; deleted rows are listed by number. All three texts are
kept in compressed blocks.

`timeline::Selection` answers every timeline query over a list of segments
read as one timeline in (time, segment, row) order: what a filter keeps (time
bounds, group rule, content text, deleted rows), how many, an ordered page in
either direction, bucket counts and an ordered walk for exports. A page is a
binary search on time across the segments followed by a merge of one page.

Bucket keys are what SQLite's `strftime(format, t, 'unixepoch', '+N hours')`
returns, computed with SQLite's own calendar arithmetic (`src/civil.rs`), so
times outside SQLite's range have no key. The text filter compares like
SQLite's `LIKE`: ASCII letters ignore case, other bytes must be equal
(`src/text.rs`); each directory is searched once per query and each row only
continues over its own name, in row ranges on several threads.

## Hit chunks

Rows are hits in ascending sequence order. What belongs to the file a hit was
found in (node id, volume, path, name, size, kind, digests) is stored once per
distinct file; encodings and (pattern, kind) pairs are dictionaries; the
context texts are kept in compressed blocks, and the context preview is stored
only where the caller could not derive it from the context. `HitReader` reads
rows in order without decoding a block twice, and `HitView::scan` walks row
ranges on several threads.

## Guarantees

- What a builder is given reads back exactly.
- A file is written once, to a new name (`create_new`), and flushed. It is
  never modified afterwards, which is what makes mapping it sound.
- Compressing happens while a file is laid out, on several threads; a file
  holds nothing that depends on how many there were.
- Opening checks the header, the section table and the lengths of the per-row
  columns, and reads no section data. Every offset followed later is
  bounds-checked, so a damaged file gives `ColumnError::Corrupt`, not a panic.
  `verify` checks every checksum and every rule a reader relies on (time and
  sequence order, ids in range, string offsets, UTF-8).
- Readers skip section ids they do not know. Adding a section does not need a
  new format version; changing what an existing one means does.
- There is no hash table in a file; dictionaries are built with Rust's
  `HashMap` in memory only.

## Commands

```text
just test-vendor case-columns                     unit tests, against naive evaluations
just clippy-vendor case-columns -- -D warnings    lints, warnings denied
```

What the queries mean in the application is pinned by
`core/timeline/timeline_store/reference_tests.rs` and
`core/search/global_search_store/reference_tests.rs`, which answer random
queries through these files and through the SQL the stores used before, and
compare. `just run-example-fast benchmark_case_stores` times every store of a
case directory (`src-tauri/examples/casework`).
