# LovelyCarve QCOW reader

## Origin and licensing

Original vendored crate: Dave Vasilevsky's MIT-licensed
[vasi/qcow2-rs, 3ed3ff55b96a2f519216ace7b3a02ac29bf8ba65](https://github.com/vasi/qcow2-rs/commit/3ed3ff55b96a2f519216ace7b3a02ac29bf8ba65).
The retained feature-name parser, feature formatting, integer helpers and error
infrastructure preserve LICENSE-MIT. Original LovelyCarve implementations and
new tests are AGPL-3.0-only; see LICENSE-AGPL. The crate declares both licenses.

The 2026-10-13 capability audit uses all **42** public declarations in
[libyal/libqcow, 3e390fbb465f37f3da92c1362c5df3da04ff9efe](https://github.com/libyal/libqcow/commit/3e390fbb465f37f3da92c1362c5df3da04ff9efe)
and QEMU's public QCOW format specification as references. No libqcow C code,
documentation text, fixtures, bindings or binaries are incorporated. libqcow is
LGPL-3.0-or-later; its format document is GFDL-1.3-or-later.

## Local changes

- Bounded QCOW1/2/3 headers, version-specific table geometry, modern v3 header
  lengths and v2 extensions; reserved descriptor bits and checked source ranges.
- Read-only raw DEFLATE cluster decoding using pure Rust flate2/miniz_oxide.
  Validates complete streams and exact decoded cluster length. Compressed sector
  padding at EOF may be absent; missing DEFLATE bytes still fail.
- Explicit backing-source attachment and automatic relative RAW/QCOW chains,
  capped at 32 files with canonical-path cycle checks. Declared format overrides
  probing; missing backing files never silently become sparse bytes.
- Legacy AES-128-CBC sector reads with ASCII/UTF-16 ASCII passwords or exact
  16-byte keys. Keys and temporary decrypted buffers zero on drop. The format
  has no password verifier; wrong keys can produce unauthenticated plaintext.
- Logical zero clusters override backing data; v2 reserved zero bits fail.
- Independent Read/Seek cursors, positioned access, metadata, signature probing,
  locked-state inspection and operation-scoped cancellation predicates.
- L1 cached once (32 MiB maximum); L2 tables read and cached in slices of up to
  64 KiB (about 8 MiB per image, at least four slices) instead of one 8-byte
  descriptor per cluster; eight decoded clusters (at most 16 MiB retained per
  image).
- A read is planned cluster by cluster, then carried out in pieces: data
  clusters stored one after another are read with one call, adjacent
  unallocated clusters of a differential image read their backing range at
  once, compressed clusters the read covers whole are decoded straight into it
  (one `Finish` call, probing one byte further only when the cluster fills
  without the stream ending) with back-to-back streams fetched together up to
  2 MiB, and only partial compressed clusters use the decoded cache. `read_at`
  splits reads of 2 MiB and more at cluster boundaries into up to four rayon
  jobs; `read_at_cancellable` stays on the calling thread.
- Each thread keeps one raw DEFLATE inflater, reset for every cluster, and its
  buffer for stored compressed bytes (kept up to 2 MiB), instead of a new
  inflater per cluster (one block of about 45 KiB with the host's `zlib-rs`
  backend) and a new buffer per read; with many threads decoding, those
  allocations queued on the Windows process heap. 32 threads reading 1 MiB at a
  time through readers of their own went from 7 316 to 10 566 MiB/s (62 % →
  90 % CPU per thread). Reads of 64 KiB gained only with the next change.
- `open_path` / `open_path_with_key` open the image and every file of its
  backing chain, QCOW or RAW, as an `ImageFile` (`src/file.rs`) instead of a
  `File`. positioned-io's `ReadAt for File` maps a view of the file for every
  read on Windows, after asking the file for its length; `ImageFile` reads
  with `seek_read` (`pread` elsewhere). Windows also serialises reads on one
  synchronous file object even when each carries its own offset, and a
  duplicated handle shares the file object, so a read takes the first handle
  that is not busy and, when all are busy, the path opens again for another,
  at most 16, as `ewf::SegmentFile` does. A reopened handle is used only while
  the file keeps the length, modification and creation time seen at open.
  When all handles are busy, a read waits on the handle its thread was given
  rather than on the first. Single-threaded use keeps one handle. `Size`
  reports the length of a regular file at open and `None` for other files,
  as `Size for File` does. Mapping the whole file once instead was measured
  and not taken: it is faster only while the pages stay mapped, a single
  pass over the image spends much of its time in page faults, and a read
  error would end the process instead of returning an error.

  Measured 2026-12-01: warm cache, i9-13980HX (8 P + 16 E cores, 32 threads),
  one reader shared by every thread as the host shares one, sequential reads
  with every thread busy for 1.5 s, before and after alternating, medians of
  three; MiB/s and CPU use per thread. A 1 GiB guest of 64 KiB DEFLATE
  clusters (2.35:1), and a pass over 4 GiB of plain clusters, each byte read
  once:

  | threads | 1 | 8 | 16 | 32 |
  | --- | ---: | ---: | ---: | ---: |
  | DEFLATE, 64 KiB reads | 590 → 689 | 3 372 → 4 899 | 3 340 (58 %) → 7 953 (96 %) | 3 274 (30 %) → 12 129 (89 %) |
  | DEFLATE, 1 MiB reads | 627 → 703 | 4 510 → 5 108 | 7 422 → 8 539 | 10 792 → 13 580 |
  | plain, 64 KiB reads, one pass | 1 927 → 5 232 | 3 704 → 14 117 | 3 695 → 13 712 | 3 890 → 13 627 |
  | plain, 1 MiB reads, one pass | 2 537 → 6 395 | 8 350 → 17 912 | 8 391 → 18 204 | 9 557 → 17 446 |

  Readers of their own: 32 threads reading 64 KiB went from 2 752 (21 %) to
  12 081 MiB/s (90 %). Plain clusters stop at the system cache's copy rate
  from 8 threads on, with 8, 16 or 32 handles alike. One pass over 4 GiB of
  DEFLATE clusters with 32 threads reading 64 KiB: 10 385 MiB/s over the
  handles, 7 818 over one mapping of the file (48 % of its time in the
  kernel), 3 165 before; over plain clusters 13 627 and 4 240 (95 % kernel).
  With 8 handles and every waiting read queued on the first, as EWF had it
  then, 32 threads reading 64 KiB through a shared reader got 10 344 MiB/s
  (73 % CPU); 16 handles with waiting reads spread over them got 11 895
  (90 %), and 32 handles no more. The host reads VDI images through
  `ImageFile` too (`core/evidence/readers/vdi_image.rs`), behind
  positioned-io2's `ReadAt`.
- Host opens chains and compressed disks automatically; image_load exposes
  transient qcowPassword / qcowKeyHex for CLI and typed IPC consumers.

## Limits and verification

See [QCOW format guide](../../../docs/formats/QCOW.md) for the complete API table,
integration boundary, read rules and unsupported features. Clusters are limited
to 512 bytes–2 MiB, L1 to 32 MiB, and seek/media positions to signed 64-bit.
QCOW1 L2 bits are bounded to 1–21. No repair/write, historical snapshot view,
QCOW LUKS payload, external data file, extended L2 or Zstd decoding.

`just test-vendor qcow2`, `just clippy-vendor qcow2`, `just test qcow --lib --jobs 1`.
`tests/bulk.rs` reads an image and its RAW backing file opened by path from 24
threads; the `file` unit tests read one file from 24 threads and refuse to
reopen a file that changed after it was opened.
Invented independent Python zlib/OpenSSL fixtures, hashes and regeneration
instructions are in tests/data. No real QCOW evidence or compiled libqcow
differential oracle was supplied; these are not claimed as verified.
