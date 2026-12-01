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

A column equal to another one is stored once (two table entries name the same
bytes), and a column in which every row has the default is left out.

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
just test-volume-index      unit and whole-index tests
just clippy-volume-index    lints, warnings denied
just bench-volume-index --snapshot-path <tree.dirz>
```

The benchmark lives in the application crate
(`src-tauri/examples/catalog/benchmark_volume_index.rs`): it builds this index
and the SQLite one from the same snapshot.

Two examples time the builder without the application, from this directory:

```text
cargo run --release --example synthetic -- [rows] [output file]
cargo run --release --example rebuild -- <index.lcx> [rounds] [output file]
```

`synthetic` builds a generated volume shaped like a Windows system volume.
`rebuild` reads the rows of an existing index, builds them again, prints the
time of every phase and of its parts, and compares the result with the file.
