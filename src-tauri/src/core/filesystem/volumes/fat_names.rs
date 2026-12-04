//! FAT names that are not Unicode: short names of files without a long one, and labels.
//!
//! They are in the code page of the device that wrote them, which the volume does not
//! record. Windows and Linux add a long name to what is not ASCII, so what is left
//! comes from simpler devices, and is taken for GBK.

use encoding_rs::GBK;

use crate::core::common::text_decode;

pub fn decode(name: &[u8]) -> String {
    text_decode::decode_name(name, GBK)
}

/// Decodes what is behind the first byte of the name of a deleted file, which is lost.
pub fn decode_deleted(rest: &[u8]) -> String {
    // It was the first half of a character if the other half has no partner now.
    let halves = rest.iter().take_while(|byte| !byte.is_ascii()).count();
    format!("_{}", decode(&rest[halves % 2..]))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn names_are_decoded_from_gbk() {
        for (name, expected) in [
            (&b"FILE.TXT"[..], "FILE.TXT"),
            (b"\xcd\xbc\xc6\xac01.JPG", "图片01.JPG"),
            (b"\xd6\xec\xe9F\xbb\xf9.DOC", "朱镕基.DOC"),
            // A character cut off at the end, and a letter in another code page.
            (b"\xcd\xbc\xc6\xac\xcd\xbc\xc6.JPG", "图片图\u{fffd}C6.JPG"),
            (b"CAF\x90.TXT", "CAF\u{fffd}90.TXT"),
        ] {
            assert_eq!(decode(name), expected);
        }
    }

    #[test]
    fn different_names_stay_different() {
        let names = (0..=u16::MAX).map(|name| decode(&name.to_be_bytes()));
        assert_eq!(names.collect::<HashSet<_>>().len(), 1 << 16);
    }

    #[test]
    fn deleted_names_lose_their_first_character() {
        for (name, expected) in [
            (&b"FILE.TXT"[..], "_ILE.TXT"),
            (b"\xcd\xbc\xc6\xac.JPG", "_片.JPG"),
            (b"\xcd\xbc1.JPG", "_1.JPG"),
            (b"A\xcd\xbc\xc6\xac.JPG", "_图片.JPG"),
        ] {
            assert_eq!(decode_deleted(&name[1..]), expected);
        }
    }
}
