//! Names of ZIP members.
//!
//! A member can say that its name is UTF-8. Other names are in the code page of the system
//! that wrote them, which the archive does not record. The `zip` crate reads them as CP437,
//! the code page of the format, unless they are valid UTF-8. That suits Latin names. Names
//! in Chinese, Japanese, Korean and Russian are recognized here, by all names together.

use std::io::{Read, Seek};

use encoding_rs::{Encoding, BIG5, EUC_KR, GBK, IBM866, SHIFT_JIS};
use zip::{read::ZipFile, ZipArchive};

use super::normalize_zip_path;
use crate::core::common::text_decode::{self, Span};

/// Flag of a member whose name is UTF-8.
const UTF8_NAME: u16 = 1 << 11;

/// Reads the names of one archive.
pub(crate) struct MemberNames {
    /// What names that can be in a code page are in, unless it is for the `zip` crate.
    code_page: Option<&'static Encoding>,
}

/// Where a member is in its archive.
pub(crate) struct MemberPath {
    pub path: String,
    pub is_dir: bool,
}

impl MemberNames {
    pub fn new<R: Read + Seek>(archive: &ZipArchive<R>) -> Self {
        let members = (0..archive.len()).filter_map(|index| archive.by_index_data(index).ok());
        let mut names = Vec::new();
        for member in members {
            let name = member.name_raw();
            if can_be_in_code_page(name, member.flags().as_u16()) {
                names.extend_from_slice(name);
                names.push(b'\n');
            }
        }
        names.pop();
        Self {
            code_page: code_page(&names),
        }
    }

    /// `None` for a name that leads out of the archive or nowhere.
    pub fn path<R: Read>(&self, member: &ZipFile<'_, R>) -> Option<MemberPath> {
        let name = member.name_raw();
        let (path, is_dir) = match self.code_page {
            Some(code_page) if can_be_in_code_page(name, member.flags().as_u16()) => {
                let name = text_decode::decode_name(name, code_page);
                (enclosed_name(&name)?, name.ends_with(['/', '\\']))
            }
            _ => {
                let path = member.enclosed_name()?.to_string_lossy().into_owned();
                (path, member.is_dir())
            }
        };
        let path = normalize_zip_path(&path)?;
        Some(MemberPath { path, is_dir })
    }
}

/// Whether a name is neither said nor bound to be UTF-8. Names in a code page can be valid
/// UTF-8, but not with characters of three bytes, which Chinese has there.
fn can_be_in_code_page(name: &[u8], flags: u16) -> bool {
    let is_utf8 = || {
        let name = std::str::from_utf8(name);
        name.is_ok_and(|name| name.is_ascii() || name.chars().any(|char| char > '\u{7ff}'))
    };
    flags & UTF8_NAME == 0 && !is_utf8()
}

/// Whether `name` is a word in UTF-8. Chinese in GBK that is valid UTF-8 has no bytes below
/// 0xA1 and seldom reads as letters of one of these languages: 图片 is ͼƬ.
fn is_utf8_word(name: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(name) else {
        return false;
    };
    let mut previous = ' ';
    name.iter().any(|byte| (0x80..0xa1).contains(byte))
        || text.chars().all(|char| {
            let accent = previous.is_ascii_alphabetic() && ('\u{300}'..'\u{370}').contains(&char);
            previous = char;
            accent
                || matches!(char,
                    '\0'..='\u{bb}' | '\u{bf}'..='\u{17f}' // Latin
                    | '\u{1a1}' | '\u{1af}' | '\u{1b0}' // Vietnamese
                    | '\u{386}'..='\u{3ce}' // Greek
                    | '\u{400}'..='\u{45f}' // Cyrillic
                    | '\u{5d0}'..='\u{5ea}' // Hebrew
                    | '\u{621}'..='\u{64a}' // Arabic
                )
        })
}

/// What `names`, one on each line, are in. `None` if they are Latin or UTF-8.
fn code_page(names: &[u8]) -> Option<&'static Encoding> {
    let lines = || names.split(|byte| *byte == b'\n');
    if lines().filter(|name| is_utf8_word(name)).count() * 2 > lines().count() {
        return None;
    }
    let letter = |at: Option<usize>| {
        let byte = at.and_then(|at| names.get(at));
        byte.is_some_and(u8::is_ascii_alphabetic)
    };
    // Characters of two bytes, and how many of them are rather an accented letter of a Latin
    // word and what follows it: few in a row, next to letters.
    let (mut characters, mut accented) = (0, 0);
    let mut at = 0;
    while at < names.len() {
        let start = at;
        let mut beyond_latin = false;
        while names.get(at).is_some_and(|byte| *byte > 0x80) {
            beyond_latin |= names[at..].iter().take(2).all(|byte| *byte > 0xa0);
            at += 2;
        }
        let row = (at - start) / 2;
        let in_word = letter(start.checked_sub(1)) || letter(at.checked_sub(1)) || letter(Some(at));
        characters += row;
        if row <= 2 && in_word && !beyond_latin {
            accented += row;
        }
        at += usize::from(row == 0);
    }
    if accented * 2 >= characters {
        return None;
    }
    let guess = text_decode::detect(names, Span::Whole).encoding;
    if [GBK, BIG5, SHIFT_JIS, IBM866].contains(&guess) || (guess == EUC_KR && characters >= 8) {
        return Some(guess);
    }
    // Short Chinese names look like any language. A damaged one among many does not count.
    let damaged = lines().filter(|name| {
        let text = GBK.decode_without_bom_handling_and_without_replacement(name);
        text.is_none()
    });
    (damaged.count() * 10 < lines().count()).then_some(GBK)
}

/// [`ZipFile::enclosed_name`] for a name the `zip` crate cannot read.
fn enclosed_name(name: &str) -> Option<String> {
    let mut path = Vec::new();
    for part in name.split(['/', '\\']) {
        match part.as_bytes() {
            [] | b"." => {}
            b".." => {
                path.pop()?;
            }
            [drive, b':'] if path.is_empty() && drive.is_ascii_alphabetic() => {}
            _ => path.push(part),
        }
    }
    (!name.contains('\0')).then(|| path.join("/"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{Cursor, Write};

    use zip::{write::SimpleFileOptions, ZipWriter};

    use super::*;

    /// An archive of members without the UTF-8 flag. Each has its name as its content.
    pub(crate) fn archive(names: &[&[u8]]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let mut stand_ins = Vec::new();
        for (index, name) in names.iter().enumerate() {
            // ASCII of the same length, which the writer does not flag.
            let stand_in = format!("{index:~<width$}", width = name.len());
            writer
                .start_file(&*stand_in, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(name).unwrap();
            stand_ins.push(stand_in);
        }
        let mut archive = writer.finish().unwrap().into_inner();
        for (stand_in, name) in stand_ins.iter().zip(names) {
            let finder = memchr::memmem::Finder::new(stand_in.as_bytes());
            let found: Vec<_> = finder.find_iter(&archive).collect();
            assert_eq!(found.len(), 2, "{stand_in}");
            for at in found {
                archive[at..at + name.len()].copy_from_slice(name);
            }
        }
        archive
    }

    fn paths(archive: Vec<u8>) -> Vec<Option<String>> {
        let mut archive = ZipArchive::new(Cursor::new(archive)).unwrap();
        let names = MemberNames::new(&archive);
        let indexes = 0..archive.len();
        indexes
            .map(|index| Some(names.path(&archive.by_index_raw(index).unwrap())?.path))
            .collect()
    }

    fn listed(names: &[&str]) -> Vec<Option<String>> {
        names.iter().map(|name| Some(name.to_string())).collect()
    }

    fn encoded(encoding: &'static Encoding, names: &[&str]) -> Vec<u8> {
        let names: Vec<_> = names.iter().map(|name| encoding.encode(name).0).collect();
        archive(&names.iter().map(|name| &**name).collect::<Vec<_>>())
    }

    #[test]
    fn names_are_read_in_the_code_page_of_the_archive() {
        for (encoding, names) in [
            (GBK, &["聊天记录.txt", "资料/合同.pdf"][..]),
            // Valid UTF-8 as well.
            (GBK, &["图片/1.jpg", "图片/2.jpg"]),
            (GBK, &["QQ图片.png"]),
            // Alone, these look Korean and Japanese.
            (GBK, &["密码.txt"]),
            (GBK, &["附件"]),
            // Second bytes that are a backslash in ASCII.
            (BIG5, &["會議紀錄/成功", "使用許可證.txt", "功能說明.pdf"]),
            (SHIFT_JIS, &["データ/一覧表", "会議資料.txt"]),
            (EUC_KR, &["새 폴더/회의록.txt", "사진 정리.jpg"]),
            (IBM866, &["Документы/Договор.doc", "Фото.jpg"]),
        ] {
            assert_eq!(paths(encoded(encoding, names)), listed(names));
        }
    }

    #[test]
    fn latin_and_utf8_names_are_left_to_the_zip_crate() {
        for (names, expected) in [
            (&[&b"report.pdf"[..]][..], &["report.pdf"][..]),
            (&[b"Schl\x81ssel.txt"], &["Schlüssel.txt"]),
            (&[b"\x82l\x82ments/No\x89l.txt"], &["éléments/Noël.txt"]),
            (&[b"a\xa4o", b"informaci\xa2n"], &["año", "información"]),
            (&["für.txt".as_bytes()], &["für.txt"]),
            (&["Фото.jpg".as_bytes()], &["Фото.jpg"]),
            (&["图片/照片.jpg".as_bytes()], &["图片/照片.jpg"]),
            // Next to names in a code page.
            (
                &["图片.jpg".as_bytes(), &GBK.encode("聊天记录.txt").0],
                &["图片.jpg", "聊天记录.txt"],
            ),
        ] {
            assert_eq!(paths(archive(names)), listed(expected));
        }
        let mut flagged = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        flagged.start_file("ͼƬ.txt", options).unwrap();
        let flagged = flagged.finish().unwrap().into_inner();
        assert_eq!(paths(flagged), listed(&["ͼƬ.txt"]));
    }

    #[test]
    fn names_stay_in_the_archive() {
        let names = [
            "资料/../../外面.txt",
            "资料/../里面.txt",
            "D:\\资料\\.\\合同.txt",
            "/资料/笔录.txt",
            "资料/",
        ];
        let mut expected = listed(&["", "里面.txt", "资料/合同.txt", "资料/笔录.txt", "资料"]);
        expected[0] = None;
        assert_eq!(paths(encoded(GBK, &names)), expected);
    }

    #[test]
    fn damaged_names_stay_apart() {
        let names = "合同 笔录 发票 收据 会议纪要 聊天记录 通讯录 工资表 现场照片 银行流水";
        let mut names: Vec<_> = names.split(' ').collect();
        let mut raw: Vec<_> = names.iter().map(|name| GBK.encode(name).0).collect();
        // Cut off inside a character.
        raw.push(b"\xba\xcf\xcd".into());
        names.push("合\u{fffd}CD");
        let raw: Vec<_> = raw.iter().map(|name| &**name).collect();
        assert_eq!(paths(archive(&raw)), listed(&names));
    }
}
