# Vendored ewf reader

Source: https://github.com/SecurityRonin/ewf-forensic/tree/c456f993f68385f3438b3ff16ba5ab6fd0850fb4/core
Version: ewf 0.4.10. License: Apache-2.0 (see LICENSE).

Only the core reader and its tests are vendored; the forensic integrity analyser,
upstream CLI, workflows and development scripts are not runtime dependencies.
The standalone manifest expands the upstream workspace dependencies.

Local changes:
- Read EWF2 case_data `at` (acquiry_date) and `tt` (system_date), matching
  libewf_case_data.c; keep the upstream synthetic `ad` / `sd` aliases.
- Export segment discovery and explicit-path lazy opening for source snapshots.
- Open EWF2 segment sets from any `SegmentSource` (not only files) and add
  `open_sources_lazy`, which picks the v1 lazy table or the v2 parser by the
  first segment's signature, so a segment set stored inside other evidence
  reads in place. `tests/segment_source_identity.rs` compares both versions
  against opening the same files by path.
- Escape parent paths, support uppercase Ex01 extensions and signature-only names.
- Preserve sector geometry, media type, compression, model/serial, and UTF-16 header2.
- Decode EWF2 bzip2 and pattern-fill chunks; retain its per-chunk checksum flags
  without increasing the 16-byte chunk-table entry size.
- Bound decompression, verify uncompressed Adler-32 and compressed stream trailers,
  and reject short/oversized decoded chunks instead of returning fabricated zeroes.
- Bound EWF2 geometry and reject offset overflow rather than shifting chunk indices.
- Fix the upstream no-default-features VerifyResult impl gate.
- Gate the truncated-image verify test with `verify`, so the host's
  no-default-features configuration can run the library regression suite.
- Update the synthetic raw-chunk test to include the format's Adler-32 trailer.
- Correct the table-header CRC regression expectation and build valid EnCase
  sectors/table fixtures with independent checksums and exact stored chunk sizes.
- Decode reads of at least 1 MiB in up to four coarse Rayon jobs directly into
  disjoint output spans. Bulk reads bypass the decoded-chunk LRU; small random
  reads retain it. Both paths use the same bounded, checksum-validating decoder,
  including unaligned ranges and final partial chunks. Worker errors propagate
  to the host's existing tolerant-read/fault-audit layer.
- Decode each chunk straight into a page of exactly the chunk size: zlib with
  one `Decompress` call using `FlushDecompress::Finish` (no buffered reader,
  window copy or growing `read_to_end` vector), stored chunks checked in place.
  A stream that is still producing output when the page is full is probed for
  one more byte, which keeps the old `take(chunk_size + 1)` acceptance rules and
  error messages. Bulk jobs decode full chunks into the caller's buffer and read
  the stored bytes of chunks laid out back to back in one segment with one
  positioned read (at most 2 MiB); the lazy table hands a job its chunk entries
  in one lookup per table section.
- Keep LRU pages as `Arc<Vec<u8>>`, so a hit copies only the requested bytes
  instead of cloning the 32 KiB page; the page the LRU evicts is released after
  the lock and reused by that thread's next miss.
- Open path-based segments as `SegmentSource::Named` (`SegmentFile`). Windows
  serialises reads on one synchronous file object even when each read carries
  its own offset, which capped concurrent 64 KiB readers of a shared reader at
  about 3 GB/s; a duplicated handle shares the file object. A named segment
  reopens its path for another handle only when all its handles are busy (at
  most eight at first, 32 now; see below), and only while the file keeps the
  length, modification and creation time seen at open. Other platforms keep
  one descriptor. Recycled page and stored-byte buffers larger than 256 KiB
  are freed, not kept.
- Keep concurrent readers out of each other's way (a scan with a reader per
  core). One zlib inflater per thread is reset for each chunk: a new inflater
  allocates its state and window, one block of about 45 KiB with `zlib-rs`,
  and on Windows those allocations queued on the process heap, so that 16
  threads reading through readers of their own got through less than 8 did. A
  bulk job keeps the buffer for the stored bytes of a run on its thread (at
  most 2 MiB) instead of allocating one per job. Bulk reads in progress share
  the pool: each gets `pool threads / reads in progress` jobs, at most four,
  and decodes on the calling thread once that comes to one, where handing
  spans to a busy pool only added waiting. The hidden `hold_bulk_read` lets
  tests crowd that counter.
- A named segment opens up to 32 handles instead of 8, and a read that finds
  every handle busy waits on the handle its thread was given instead of on the
  first, as `qcow2::ImageFile` does. With a thread per core sharing one reader,
  all eight handles were busy so often that the reads queued behind the first
  one left half of the CPU time idle. Reads under 1 MiB read every 32 KiB
  chunk on its own, which keeps handles busier than in the QCOW2 reader, and
  32 handles beat 16 by about 3 % at 32 threads. Measured 2026-12-01 on
  `master.E01` (50 GiB logical, its 3 GiB of densest data, warm cache,
  i9-13980HX with 32 threads), one shared reader, sequential reads with every
  thread busy for 1.5 s, before and after alternating, medians of three;
  MiB/s and CPU use per thread:

  | threads | 1 | 8 | 16 | 32 |
  | --- | ---: | ---: | ---: | ---: |
  | 64 KiB reads | 847 → 847 | 5 337 → 5 352 | 7 846 (87 %) → 8 407 (93 %) | 8 947 (55 %) → 11 840 (83 %) |
  | 1 MiB reads | 2 286 → 2 256 | 9 264 → 9 864 | 12 486 → 12 678 | 14 890 → 15 119 |
  | 64 KiB reads, one pass | 820 → 818 | 5 227 → 5 271 | 7 497 (81 %) → 7 922 (87 %) | 7 656 (46 %) → 10 762 (83 %) |

  Readers of their own are unchanged (32 threads reading 64 KiB: 10 927 →
  10 887 MiB/s), and a shared reader now does better than they do. Both
  images' stored MD5s still match, and 40 threads reading through one reader
  return the old reader's bytes.

Run `just test-vendor ewf` from the repository root. Adapter tests are part of `just test`.
Large external corpus tests remain opt-in via EWF_TEST_CORPUS; they are not claimed
as local validation when those files are absent. Small committed fixtures retain
upstream provenance in tests/data/README.md and the upstream test descriptions.

## Bulk-read verification and benchmark

`tests/bulk_reads.rs` compares bulk and serial bytes on committed EWF1/EWF2,
raw/compressed and multi-segment fixtures, checks acquisition MD5 when present,
and covers unaligned ranges, EOF, hot-cache preservation and injected worker I/O
failure. The byte comparison runs a second time with the bulk-read counter
crowded, so that the reads decode on the calling thread. The injected failure
poisons every read whose range covers the chunk,
because bulk jobs fetch several stored chunks at once. The compatibility suite
covers checksum and decoded-length rejection; `segment_source.rs` tests
concurrent reads through a named segment and the refusal to reopen a segment
that changed after open.

Measured 2026-11-29 on a 3.3 GiB EnCase E01 (80 GiB logical; the regions read
hold real data), warm OS cache, the process pinned to the i9-13980HX P-cores,
the desktop's size-first release profile and `zlib-rs`. Medians of three
interleaved runs, before → after:

| Read pattern | MiB/s before | MiB/s after |
| --- | --- | --- |
| 16 MiB sequential (bulk path), 3 GiB region | 1 873 | 3 121 |
| 16 MiB sequential (bulk path), 2 GiB region | 1 622 | 2 493 |
| 64 KiB sequential | 918 | 1 164 |
| 64 KiB random | 824 | 1 061 |
| 4 KiB random | 94 | 126 |
| 4 threads × 64 KiB, one shared reader | 2 353 | 4 027 |
| 8 threads × 64 KiB, one shared reader | 2 966 | 7 262 |
| 4 threads × 16 MiB, one shared reader | 2 898 | 6 448 |

Output bytes were identical in every run. A 16 MiB scan of the image's mostly
zero first 8 GiB went from 3 068 to 8 873 MiB/s. A full-image MD5 through a
host-style pipeline (16 MiB reads, one hashing thread) stays bound by MD5 at
about 790 MiB/s in both versions and matches the acquisition hash; an MD5 run
right after a large build first re-read evicted pages from the 40 MB/s source
drive, so check `warm_s` before comparing. Decoding alone (1 GiB of stored chunks
held in memory) went from 745 to 1 050 MiB/s; reusing the inflate state on top of
the single-shot call made no measurable difference to one thread (it is reused
for the sake of concurrent readers, below).
Compiling this crate and `adler2` at opt-level 3 instead of the size-first `s`
changed nothing measurable, in release or in development builds.

Measured 2026-12-01 on a 3.2 GiB EnCase E01 (50 GiB logical), warm OS cache,
all 32 logical processors of the i9-13980HX, an opt-level 3 release build and
`zlib-rs`. Every thread reads its share of a fixed total at sector-aligned
pseudo-random offsets inside the first 12 GiB, through a reader of its own
unless noted. Medians of three interleaved runs, before → after the per-thread
inflater, the per-thread run buffer and the shared job budget:

| Threads × read size | MiB/s before | MiB/s after |
| --- | --- | --- |
| 1 × 4 KiB | 204 | 209 |
| 1 × 256 KiB | 1 809 | 1 849 |
| 1 × 1 MiB (bulk path) | 4 063 | 4 917 |
| 8 × 256 KiB | 7 802 | 8 810 |
| 16 × 256 KiB | 4 098 | 11 941 |
| 32 × 256 KiB | 1 930 | 10 338 |
| 32 × 4 KiB | 239 | 847 |
| 8 × 1 MiB (bulk path) | 9 819 | 18 757 |
| 16 × 1 MiB (bulk path) | 9 577 | 26 033 |
| 32 × 1 MiB (bulk path) | 9 454 | 31 837 |
| 32 × 256 KiB, one shared reader | 11 222 | 11 865 |
| 32 × 1 MiB (bulk path), one shared reader | 9 251 | 31 757 |

Output bytes were identical in every run. The offsets fall on sparse and on
written regions alike, so the rates are higher than for file content; they
compare the two builds, not the reader with a disk.

Set `EWF_BENCH_IMAGE=<image path>` and run
`just test-vendor ewf --release --features flate2/zlib-rs --test bulk_throughput -- --ignored --nocapture`
for an opt-in full logical-stream benchmark. `EWF_BENCH_MODE` selects `md5`
(default), `sha1` or `read`; `EWF_BENCH_PASSES` controls repetitions, and
`EWF_BENCH_READERS` selects `serial,bulk` (default) or the reverse order. The
serial control uses cached per-chunk reads below the bulk threshold; both paths
use the same open reader and decoder. The benchmark models the host's 16 MiB
reader/hasher pipeline with a bounded channel, but uses this standalone crate's
hash dependencies and release profile; it is not a desktop end-to-end timing.
The explicit `flate2/zlib-rs` feature matches the host's unified backend. Report
read-only decode throughput separately from end-to-end hashing, and distinguish
warm-cache runs from cold reads; the benchmark does not flush the OS cache.

## EWF1 regression fixtures

The EWF1 table header checksum covers bytes `0..20` (including the second
reserved word) and is stored at `20..24`, as documented in libewf's
[`ewf_table.h`](https://github.com/libyal/libewf/blob/33e8dccf18aa0dbb26cee908a3ad122011abbdaf/libewf/ewf_table.h).
The reader already used this range; the old test and layout comments incorrectly
expected `0..16`. The test now uses a fixed checksum and checks corruption of the
reserved word too.

The shared synthetic EnCase fixture now writes `volume`, `sectors`, `table`,
`table2`, `done`, with independently calculated descriptor, volume, table-header
and entry checksums. This matches the sectors-before-table layout in the
[EWF specification](https://github.com/libyal/libewf/blob/33e8dccf18aa0dbb26cee908a3ad122011abbdaf/documentation/Expert%20Witness%20Compression%20Format%20(EWF).asciidoc).
Previously these fixtures put chunks in a separate sectors section after the
table, rather than before it or embedded in an early-format table. The two
failing final-chunk length tests now check exact stored sizes and complete bytes
in eager and lazy mode; a new case covers compressed data larger than its
uncompressed chunk. No production chunk-boundary logic changed for these fixes.

## Header date encodings

The only date fields exposed by `EwfMetadata` are `acquiry_date` and
`system_date`; both retain the stored text. The application adapter adds
`acquiry_date_parsed` / `system_date_parsed` (`display`, `time_basis`) without
changing those raw fields, for both IPC and CLI JSON.

| Section | Acquisition / system keys | Encoding |
| --- | --- | --- |
| EWF1 `header` (zlib, 8-bit text) | `m` / `u` | EnCase/FTK: `YYYY M D h m s`; linen: decimal POSIX seconds |
| EWF1 `header2` (zlib, UTF-16LE) | `m` / `u` | Decimal POSIX seconds |
| EWF2/Ex01 `case_data` (UTF-16LE) | `at` / `tt` | Decimal POSIX seconds, using libewf's implementation mapping |
| Upstream synthetic Ex01 fixtures | `ad` / `sd` | ISO date-only text; aliases retained for compatibility |

Reference: libyal/libewf commit
[`33e8dccf18aa0dbb26cee908a3ad122011abbdaf`](https://github.com/libyal/libewf/tree/33e8dccf18aa0dbb26cee908a3ad122011abbdaf),
`libewf_header_values.c` (`libewf_convert_date_header_value`,
`libewf_convert_date_header2_value`) and `libewf_case_data.c` (the `at` / `tt`
branches of `libewf_case_data_parse_utf8_string_value`). The EWF2 document's
target/actual-time descriptions differ from the implementation; the mapping
above follows the implementation.

Six-part and offset-free ISO dates are displayed as acquisition-machine local
wall time with unknown timezone, without `mktime`, DST normalization or timezone
conversion. Numeric seconds are displayed on the UTC epoch basis with an
explicit Unix-time label; this does not recover the acquisition machine's
offset. Unlike libewf's host-local rendering of numeric seconds, this display is
independent of the examining machine's timezone. ISO date-only values retain
day precision. Invalid dates, overflows, unsupported offsets and unknown formats
fall back to their unchanged raw text. Zero seconds is displayed as the epoch;
it is not inferred to mean a missing acquisition.

The vendor does not expose XML `xheader` dates (including ctime-like strings),
nested source `aq` timestamps or file-entry dates through `EwfMetadata`; this
change does not add those readers. The UI retains both raw fields under the
acquisition disclosure. Adapter parser/model tests cover local dates, epoch
seconds, precision, invalid input and old serialized payloads. Set
`EWF_DATE_IMAGE` to the reported competition E01 when running `just test` to
also check its raw `2026 9 21 9 13 5` and formatted `2026-09-21 09:13:05` values;
the external test returns without reading evidence when the variable is unset.
