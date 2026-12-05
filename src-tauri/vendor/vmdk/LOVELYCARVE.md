# LovelyCarve integration

Vendored from <https://github.com/SecurityRonin/vmdk-forensic>, core crate
`vmdk-core` 0.8.4, commit `8a9831125c6db5cff9a24414481037487a92d410`.
Apache-2.0; see LICENSE. Only the reader crate and committed test images are
included, not the forensic analyzer or CLI. The standalone Cargo manifest
expands workspace dependencies; test paths point to local `tests/data`.

Local modifications:

- Descriptor detection accepts BOM and leading whitespace and limits text to
  1 MiB; opening and dependency enumeration use the same encoding decoder.
- Metadata keys accept whitespace around `=`; malformed CIDs/extents fail;
  flat offsets allow trailing comments and reject arithmetic overflow.
- Split sparse extents validate capacity and checked byte geometry; compressed
  split extents are explicitly rejected instead of treated as raw data.
- Companion paths use the reader's existing directory confinement policy.
- seSparse descriptors retain CID/parent metadata and validate extent count
  and capacity against the binary extent.
- `VmdkFileReader::open_descriptor` opens a text descriptor's flat, sparse and
  seSparse extents through a caller-supplied `ExtentOpener` (the descriptor
  filename in, a `Read + Seek` out); `open_path` is that function with the
  directory-confined path opener. `read_descriptor_text` reads a descriptor
  from any reader. LovelyCarve uses both to open a VMDK stored inside other
  evidence, resolving its extents beside it there.
- `has_layer_data` distinguishes inherited holes from explicit zero grains.
  The application adapter checks parent identity, capacity and cycles, records
  every source file, and propagates short reads as read faults. It rejects
  multi-extent sparse delta layers because the upstream composition erases
  allocation provenance. Base split sparse images remain supported.

- A compressed (streamOptimized) grain inflates in one `Decompress` call with
  `FlushDecompress::Finish`, straight into the caller's buffer when the read
  covers the whole grain, instead of a buffered `take(grain + 1)` read into a
  growing vector. A stream that still produces output once a full grain has
  been decoded is refused as before (decompression bomb); one that ends early
  decodes short, as before. On 8 018 real 64 KiB grains compressed at the
  default zlib level, decoding went from about 530 to 645 MiB/s.
- Each thread keeps one zlib inflater, reset for every compressed grain, and
  its buffers for a grain's compressed bytes and for a grain read only in part
  (each kept up to 1 MiB), instead of new ones per grain: a new inflater is
  one block of about 45 KiB with the host's `zlib-rs` backend, and with many
  threads decoding, those allocations queued on the Windows process heap.
  With a reader per thread, 32 threads reading 64 KiB at a time from a
  streamOptimized disk went from 7 798 to 10 618 MiB/s (66 % → 84 % CPU per
  thread).

- A read of an uncompressed grain (sparse or seSparse) continues over the
  following grains while each is stored directly after the previous one in
  the extent, and fetches them with one seek and read instead of one per
  grain. Recovery mode (`rgd_fallback`) resolves every grain on its own so
  each recovery is counted once. `tests/merged_grains.rs` checks the bytes and
  the number of source reads on grains stored in order, reversed and sparse.

Concurrent reads are the application's job: it keeps a pool of independent
`VmdkFileReader` instances per image (`core/evidence/readers/reader_pool.rs`).
Its adapter reads every span of grains that the same layer holds with one
`read_exact`, so the merged reads above reach the extent.

Verification: `just test-vendor vmdk --features full-encoding,trace,test-helpers`, `just test`, and `just test-cli`.
Committed synthetic/QEMU images are tested locally; optional external corpora
require separately supplied evidence and are not implied by a passing test run.
