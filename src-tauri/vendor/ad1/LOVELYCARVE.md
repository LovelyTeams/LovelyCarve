# LovelyCarve integration

Reader crate `ad1-core` 0.1.2 (library name `ad1`) from
<https://github.com/SecurityRonin/ad1-forensic>, commit
`afc3963659a13acf10082e7d76194d3ab789583e`. Apache-2.0; see LICENSE.
Workspace manifest fields are expanded for a standalone crate. The separate
`ad1-forensic` auditor, fuzz targets, hosted CI and the optional
`forensic-vfs` adapter (`vfs` feature) are not included. `docs/format.md` and
`docs/validation.md` are the upstream format notes.

The application uses `core/evidence/readers/ad1_image.rs` and
`core/filesystem/volumes/ad1.rs` to open an
AD1 image as logical evidence: the item tree is browsed, read, searched,
exported and mounted through the normal `fs_tree` paths.

Local changes:

- Segment files are read with positioned reads (`pread` / `ReadFile` at an
  offset) instead of seek-then-read on a `RefCell<File>`, so `Ad1Reader` is
  `Send + Sync` and one reader serves concurrent callers without a lock.
- `read_at` reads only the chunk-table addresses of the chunks the range
  overlaps. Upstream read the whole table on every call, which made a
  sequential stream of a large file quadratic.
- The tree walk reads item headers, names and metadata through two 8 KiB
  read-ahead windows (least recently used replaced) instead of one read per
  field; `SegmentSet::readable_from` keeps the windows inside the data that
  `read` can deliver.
- `Ad1Entry::parent` is the index of the parent folder, filled during the walk,
  so a caller can build the directory tree without re-splitting paths.
- `Ad1Reader::segment_paths` lists every declared segment.
- The header window is read with `read_to_end` rather than one `read` call,
  which may legally return fewer bytes.
- `read_at` fetches the stored bytes of consecutive chunks with one read (up to
  4 MiB), and inflates each chunk with one `Decompress` `Finish` call, straight
  into the caller's buffer when the read starts at the chunk, instead of a
  `ZlibDecoder` read to the end of a growing vector and a copy. Output still
  stops at the chunk size, and a stream that ends or runs out early decodes
  short as before. Reads of 2 MiB and more split their chunks into up to four
  rayon jobs; the results combine as one sequential pass would have returned
  them, so a short chunk still ends the read where it ends.
  `tests/bulk.rs` covers both.
- Concurrent reads no longer queue on the process heap. Each thread keeps one
  zlib inflater, reset for every chunk (a new one allocates its state and
  window, one block of about 45 KiB with the host's `zlib-rs` backend), and its
  buffers for the stored bytes of a run of chunks and for a chunk a read starts
  inside, instead of allocating them per run (`SegmentSet::read_into`). A run
  of stored chunks is now read in pieces of at most 2 MiB instead of 4 MiB,
  which is also the most a thread keeps; a page above 256 KiB is not kept. With
  a reader per thread, 32 threads reading 1 MiB at a time went from 7 619 to
  12 840 MiB/s (56 % → 90 % CPU per thread); one thread is unchanged.
  `tests/malformed.rs` reads intact chunks on the thread a corrupt one failed
  on.
- Every segment is a `SegmentFile` (`src/file.rs`) instead of one `File`.
  Windows serialises reads on one synchronous file object even when each
  carries its own offset, and a duplicated handle shares the file object, so
  a reader shared by many threads (as the application shares one) queued on
  each segment's handle. A read takes the first handle that is not busy and,
  when all are busy, the path opens again for another, at most 16 per
  segment, as `ewf::SegmentFile` does. A reopened handle is used only while
  the file keeps the length, modification and creation time seen at open.
  When all handles are busy, a read waits on the handle its thread was given
  rather than on the first. Single-threaded use keeps one handle, and other
  platforms keep one descriptor for `pread`. Measured 2026-12-01 (warm cache,
  i9-13980HX with 32 threads, one shared reader, sequential reads with every
  thread busy for 1.5 s, before and after alternating, medians of three;
  MiB/s and CPU use per thread) on a 1 GiB file in 64 KiB zlib chunks:

  | threads | 1 | 8 | 16 | 32 |
  | --- | ---: | ---: | ---: | ---: |
  | 64 KiB reads | 639 → 639 | 2 674 (59 %) → 4 312 (97 %) | 2 612 (29 %) → 6 764 (94 %) | 2 577 (15 %) → 9 730 (83 %) |
  | 1 MiB reads | 711 → 712 | 4 828 → 4 885 | 6 724 (77 %) → 8 176 (98 %) | 6 342 (37 %) → 12 835 (96 %) |

  A shared reader now keeps up with readers of their own, which had their own
  handles already and are unchanged (32 threads reading 64 KiB: 9 978 →
  9 953 MiB/s). One pass over a 4 GiB file in two segments, 32 threads:
  64 KiB reads 3 164 → 9 529 MiB/s, 1 MiB reads 6 543 → 12 339.

Tests: `just test-vendor ad1` runs the upstream suites (crafted fixtures from the
independent `testfix` encoder, malformed input) and `tests/lovelycarve.rs`
for the changes above; `AD1_USERBSS=<userbss.ad1> just test-vendor ad1` adds the
upstream stored-hash oracle on a real FTK image (see `docs/validation.md`).
The `file` unit tests read one segment from 24 threads and refuse to reopen a
segment that changed after it was opened.
`just test ad1` covers the application loader, adapter and the end-to-end
`DiskImage::open` path. No real AD1 sample is committed.
