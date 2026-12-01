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
  90 % CPU per thread). Reads of 64 KiB do not gain: positioned-io's
  `ReadAt for File` maps a view of the file for every read on Windows, which
  keeps 32 threads at about 22 % CPU.
- Host opens chains and compressed disks automatically; image_load exposes
  transient qcowPassword / qcowKeyHex for CLI and typed IPC consumers.

## Limits and verification

See [QCOW format guide](../../../docs/formats/QCOW.md) for the complete API table,
integration boundary, read rules and unsupported features. Clusters are limited
to 512 bytes–2 MiB, L1 to 32 MiB, and seek/media positions to signed 64-bit.
QCOW1 L2 bits are bounded to 1–21. No repair/write, historical snapshot view,
QCOW LUKS payload, external data file, extended L2 or Zstd decoding.

`just test-qcow2`, `just clippy-qcow2`, `just test qcow --lib --jobs 1`.
Invented independent Python zlib/OpenSSL fixtures, hashes and regeneration
instructions are in tests/data. No real QCOW evidence or compiled libqcow
differential oracle was supplied; these are not claimed as verified.
