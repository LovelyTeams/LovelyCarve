# LovelyCarve integration

UDIF 0.4.2 from Dil4rd/dpp at 3a73ee28fdab192fcdfbe8edcad7b520867f2417 (MIT).

The standalone manifest omits the upstream CLI example. Library tests and their tempfile dependency are retained. Upstream lzma-rust2 replaces the previous local liblzma alias; block decoders reject short output, and LZFSE also oversized output.

Local additions:

- `partition.rs`: `PartitionReader` serves positioned reads of one partition from its block map through `&self`, over any `ReadAt` source (`open_main` picks the partition `main_partition_id` picks and checks the checksums as `DmgReader::new` does). Stored runs are read straight into the caller's buffer, back-to-back stored runs as one read; compressed runs a read covers whole are decoded straight into it (zlib in one `Finish` call), at most four jobs in parallel for reads of 2 MiB and more with the `parallel` feature, and a run read only in part is decoded once into a 32 MiB cache of decoded runs. Bytes are identical to `decompress_partition_to`. The block map is validated up front: overlapping runs, runs past the partition or the file, a stored run holding more bytes than it declares, ADC runs and compressed runs over 256 MiB are refused. A run that fails to decode is remembered, so piecewise retries fail without decoding it again.
- The data fork checksum is computed over 4 MiB pieces instead of one buffer of the whole fork.
- `DmgReader::with_options` refuses a plist that lies beyond the end of the file before allocating for it, and `MishHeader::from_bytes` reserves no more block runs than the data can hold.

Upstream audit and verification commands: [../UPSTREAM.md](../UPSTREAM.md).
