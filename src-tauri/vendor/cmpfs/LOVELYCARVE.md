# LovelyCarve integration

cmpfs 0.1.0 from Dil4rd/dpp at 3a73ee28fdab192fcdfbe8edcad7b520867f2417 (MIT).

This shared Apple compression decoder is used by APFS and HFS+. Local changes and regressions are recorded below.

Upstream audit and verification commands: [../UPSTREAM.md](../UPSTREAM.md).

2026-10-13 libfsapfs comparison: accept the 0xff stored marker for LZFSE
methods 11/12, require the 0xcc RAW marker for method 10, and reject resource
payloads overlapping their offset table. Regression tests cover compressed
LZVN resource blocks, stored LZFSE and multi-block RAW. No C code copied.

2026-10-13 HFS integration additionally bounds decoded output to 512 MiB and limits zlib/LZFSE decoder output to the declared size plus one, preventing expansion beyond the logical-file contract.

zlib blocks inflate with one `Decompress` `Finish` call into a buffer of the declared size plus one, instead of a `ZlibDecoder` read through `take(size + 1)`; the acceptance is the same.

2026-12-01: decoders are kept per thread instead of built per block. One zlib inflater is reset for every block (a new one is one block of about 45 KiB with the host's `zlib-rs` backend), and a block decodes straight onto the end of the file's output, still in one `Finish` call into `expected + 1` bytes (the output is sized one byte over the file for it), instead of into a buffer of its own that is then copied. A second call probing for the extra byte is not an option: once a `Finish` call has run out of output space, miniz_oxide refuses to continue the stream. One LZFSE ring decoder is kept as well: a new one allocated a 512 KiB output ring and its literal and match buffers for every 64 KiB block. With many threads decoding, those allocations queued on the Windows process heap, so that 32 threads did less than 8. 32 threads decompressing 12 KiB zlib files went from 4 681 to 15 544 MiB/s (51 % → 93 % CPU per thread), 8 MiB zlib files from 8 210 to 12 031 MiB/s, 1 MiB LZFSE files from 2 656 to 12 308 MiB/s (40 % → 90 %); one thread decodes 1 MiB LZFSE files 1.6 times as fast.

2026-12-04: `Reader` reads a file from any offset. It reads the block table of a resource fork when the file is opened; a read decodes the 64 KiB blocks it covers and fetches their compressed bytes together, never bytes beyond them. `decompress` is the same reader over the whole file, so both apply the same checks. Every codec decodes into the caller's buffer, LZVN blocks included. Decoding 200 000 valid and damaged files of every type before and after gave the same bytes and errors, except that a fork cut off inside its block table fails when it is opened.
