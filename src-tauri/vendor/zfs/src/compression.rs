//! ZFS LZ4 block decompression.
//!
//! On-disk ZFS LZ4 blocks are framed as: `BE u32 compressed_size` followed by
//! exactly `compressed_size` bytes of raw LZ4 block data. The uncompressed
//! size is *not* in the header: it is the logical size in the block pointer,
//! which the caller passes. Like OpenZFS, a block that decodes to more is
//! damaged.
//!
//! Replaces the upstream dependency on the unmaintained `lz4-compression`
//! crate, whose `decompress::decompress` happened to expose a
//! "decompress-until-block-end" entry point that newer LZ4 crates do not.

use nom::combinator::map_res;
use nom::multi::length_data;
use nom::number::complete::be_u32;
use nom::IResult;

pub fn decompress_lz4(input: &[u8], logical_size: usize) -> IResult<&[u8], Vec<u8>> {
    map_res(length_data(be_u32), |compressed: &[u8]| {
        lz4_flex::block::decompress(compressed, logical_size)
    })(input)
}

#[cfg(test)]
mod tests {
    use super::decompress_lz4;

    #[test]
    fn a_block_decodes_to_its_logical_size_at_most() {
        // One literal, 250 copies of it and the five literals a block ends with,
        // then the padding up to the sector.
        let mut block = vec![0, 0, 0, 11, 0x1f, 7, 1, 0, 231, 0x50, 7, 7, 7, 7, 7];
        block.resize(512, 0);

        assert_eq!(decompress_lz4(&block, 256).unwrap().1, [7; 256]);
        assert_eq!(decompress_lz4(&block, 512).unwrap().1, [7; 256]);
        assert!(decompress_lz4(&block, 255).is_err());
    }
}
