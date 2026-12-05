# volume-index

The columnar index of one volume's file tree: a builder that turns the rows of
a volume walk into one immutable file, and a reader that maps the file and
answers from its columns. First-party code of LovelyCarve; it does not depend
on the application crate, which converts its own row type in
`core/catalog/volume_index.rs`.

## Layout

Rows are stored in pre-order: a directory, then its whole subtree, with every
directory's children in natural name order (`natural_cmp`, then node id).
That order gives three properties without any extra structure:

- the subtree of row `r` is the rows `r + 1 .. subtree_end[r]`;
- the children of `r` are reached from `r + 1` by hopping to each child's
  `subtree_end`, and come out in name order;
- a path is the chain of names up to the volume root, so paths are not stored.

The file is a 64-byte header, sections that each start on an 8-byte boundary,
and a section table. A section is one column: equally sized little-endian
elements, or raw bytes. `src/format.rs` lists the sections and the header;
`src/builder.rs` and `src/reader.rs` describe how they are produced and read.

| Group | Sections |
| --- | --- |
| Per row | `parent`, `subtree_end`, `flags`, `size`, five timestamp columns, `inode`, `meta_addr`, `meta_addr_high`, `ext_id`, `name_rank`, `path_rank`, `nid_rank` |
| Strings | names, lowercase names, node ids: offsets plus bytes |
| Orders and lookups | the rows sorted four ways for binary search — `by_name` (natural name), `by_meta` (metadata address), `by_nid` (node id), `by_child` (parent, then lowercase name) — the extension dictionary with file counts, per-directory statistics |
| Exceptions | symlink targets, parent references that differ from the listing parent, paths that do not follow the names, timestamps the column cannot reproduce, rows under unknown parents |

| Gaps | the live directories that could not be read: node id, path and error, in path order |

A live directory is flagged as walked when its entries were listed; the
metadata says the same of the volume root. A walk names the directories it did
not list (`IndexBuilder::unlisted`) and the ones it could not read
(`IndexBuilder::unreadable`). What these hold is unknown, so no directory above
one of them has complete statistics.

A column equal to another one is stored once (two table entries name the same
bytes), and a column in which every row has the default is left out.

## Queries

A query selects rows, then orders them. Both read columns only; a row is
rebuilt (`VolumeIndex::entry`) for the rows a caller returns, not to test one.

- `Scope` says which rows are looked at and what a row's path is meanwhile:
  the whole volume (paths within the volume), the subtree of a directory
  (paths relative to it) or the rows listed directly under one (`/` and the
  name).
- `Filter` is a set of column tests: kind, deleted, size, time windows,
  extension, name (substring, prefix, `*`/`?` wildcard, glob), keyword and
  path rules, link target, inode. `VolumeIndex::select` returns the rows it
  keeps, ascending. Tests on names and paths run on the lowercase strings; a
  filter that reads paths builds them along the pre-order walk instead of
  climbing to the root for each row, and one that does not is tested on
  several threads once the range is large.
- `Sort` is a key (`SortKey`), a direction and "directories first". Every key
  is a number read from a column (a rank for names, paths and extensions),
  refined by text only where numbers tie, with the node id rank and the row as
  the last words, so an order is total and reproducible. `page` picks one page
  without ordering the rest; `sorted` orders everything; `position_after`
  finds where a page continues after a row.
- Lookups are binary searches in the stored orders: `rows_by_nid`,
  `children_by_name`, `rows_by_path` (component by component, through the
  path exceptions), `row_by_meta_addr`. `directories_in` and
  `extension_counts_in` summarise a row range.

What a filter and an order mean is fixed by the tests in `src/tests/query.rs`,
which evaluate both row by row on rebuilt entries and compare.

## Guarantees

- Every field handed to `IndexBuilder::push`, and the row's path, reads back
  byte for byte. Timestamps are stored as the wall-clock time their text
  shows, with one spelling rule per column; text that does not follow the rule
  is kept verbatim.
- A file is written once, to a new name (`create_new`), and flushed. It is
  never modified afterwards, which is what makes mapping it sound.
- Opening checks the header, the section table and the section lengths, and
  reads no section data. Every offset followed later is bounds-checked, so a
  damaged file gives `IndexError::Corrupt`, not a panic. `VolumeIndex::verify`
  checks the checksums and everything a reader relies on.
- Readers skip section ids they do not know. Adding a section does not need a
  new `FORMAT_VERSION`; changing what an existing one means does. The natural
  order is part of the format.
- Names and ids come from evidence, so nothing depends on how they are
  distributed. Building is a handful of sorts and linear passes, and every
  lookup is a binary search in a sorted row order; there is no hash table in
  the file. A directory holding a million entries with one name costs what any
  other directory of that size costs.
- The file is a function of the rows, not of the order they arrived in. Rows
  sharing a node id are the exception: the one pushed first is the one the id
  resolves to, and for a directory the one its children hang under.

## Commands

```text
just test-vendor volume-index                     unit and whole-index tests
just clippy-vendor volume-index -- -D warnings    lints, warnings denied
just run-example-fast benchmark_volume_index --image <image> [--volume <key>]
```

The benchmark lives in the application crate
(`src-tauri/examples/catalog/benchmark_volume_index.rs`): it walks a volume of
an image straight into this index, as the application does, and times every
stage.

Two examples time the builder without the application, from this directory:

```text
cargo run --release --example synthetic -- [rows] [output file]
cargo run --release --example rebuild -- <index.lcx> [rounds] [output file]
```

`synthetic` builds a generated volume shaped like a Windows system volume.
`rebuild` reads the rows of an existing index, builds them again, prints the
time of every phase and of its parts, and compares the result with the file.
