//! `text@1`: a text file decoded line by line, its encoding detected the
//! way the native text view detects it (a byte order mark, else
//! statistics) unless the plugin names one. Lines are split on the
//! encoding's line feed (`0x0A`, or the `0x000A` code unit of UTF-16) in the
//! raw bytes, so each line keeps its byte offset; a line longer than one
//! read is cut there.

use std::sync::Arc;

use encoding_rs::Encoding;
use lovelycarve_plugin::services::wire::{
    TextLine, TextLinePage, TextLines, TextOpen, TextOpened, MAX_TEXT_LINES,
};
use parking_lot::Mutex;

use super::super::{RegisteredFile, RunContext};
use super::{rpc, source_of, Handle};
use crate::core::{
    common::text_decode::{self, Span},
    extensions::plugin::Result,
};

/// Bytes the encoding is detected from.
const SAMPLE_BYTES: u64 = 64 * 1024;
/// Bytes read at a time; also the longest line.
const CHUNK_BYTES: u64 = 1024 * 1024;

pub(in crate::core::extensions::plugin::run_context) struct TextState {
    file: RegisteredFile,
    encoding: &'static Encoding,
    /// Bytes of one code unit: 2 for UTF-16, else 1.
    unit: usize,
    /// Where the next line starts.
    position: u64,
    /// Bytes read from there on for an earlier page.
    ahead: Vec<u8>,
    next_number: u64,
    done: bool,
    had_errors: bool,
}

impl TextState {
    fn line_feed(&self) -> &'static [u8] {
        if self.encoding == encoding_rs::UTF_16LE {
            b"\n\0"
        } else if self.encoding == encoding_rs::UTF_16BE {
            b"\0\n"
        } else {
            b"\n"
        }
    }

    fn carriage_return(&self) -> &'static [u8] {
        if self.encoding == encoding_rs::UTF_16LE {
            b"\r\0"
        } else if self.encoding == encoding_rs::UTF_16BE {
            b"\0\r"
        } else {
            b"\r"
        }
    }

    /// Decodes one raw line (its line feed excluded) starting at `offset`.
    fn line(&mut self, mut raw: &[u8], offset: u64) -> TextLine {
        let carriage = self.carriage_return();
        if raw.ends_with(carriage) {
            raw = &raw[..raw.len() - carriage.len()];
        }
        let (text, errors) = self.encoding.decode_without_bom_handling(raw);
        self.had_errors |= errors;
        self.next_number += 1;
        TextLine {
            number: self.next_number,
            offset,
            text: text.into_owned(),
        }
    }
}

impl RunContext {
    pub(super) fn text_open(&self, request: TextOpen) -> Result<Option<TextOpened>> {
        let Some(file) = self.service_file(&request.file)? else {
            return Ok(None);
        };
        let sample = self.read_range(&file, 0, SAMPLE_BYTES.min(file.info.size))?;
        let span = if file.info.size <= SAMPLE_BYTES {
            Span::Whole
        } else {
            Span::Head
        };
        let guess = match request.encoding.as_deref() {
            Some(label) => text_decode::Guess {
                encoding: text_decode::encoding_for_label(label)
                    .ok_or_else(|| rpc("INVALID_PARAMS", format!("unknown encoding {label}")))?,
                from_bom: false,
            },
            None => text_decode::detect(&sample, span),
        };
        // A byte order mark of the encoding read is not part of the text.
        let bom = match Encoding::for_bom(&sample) {
            Some((encoding, length)) if encoding == guess.encoding => length as u64,
            Some(_) | None => 0,
        };
        let state = TextState {
            unit: if guess.encoding == encoding_rs::UTF_16LE
                || guess.encoding == encoding_rs::UTF_16BE
            {
                2
            } else {
                1
            },
            encoding: guess.encoding,
            position: bom,
            ahead: Vec::new(),
            next_number: 0,
            done: file.info.size <= bom,
            had_errors: false,
            file,
        };
        let opened = TextOpened {
            handle: String::new(),
            encoding: guess.encoding.name().to_owned(),
            from_bom: guess.from_bom,
            size: state.file.info.size,
            source: source_of(&state.file),
        };
        let handle = self.new_handle(Handle::Text(Arc::new(Mutex::new(state))));
        Ok(Some(TextOpened { handle, ..opened }))
    }

    pub(super) fn text_lines(&self, request: TextLines) -> Result<TextLinePage> {
        let Handle::Text(state) = self.handle(&request.handle)? else {
            return Err(rpc("INVALID_HANDLE", "the handle is not a text"));
        };
        let mut state = state.lock();
        let limit = request.limit.clamp(1, MAX_TEXT_LINES) as usize;
        let mut lines = Vec::new();
        while lines.len() < limit && !state.done {
            self.check_cancelled()?;
            let start = state.position;
            let mut bytes = std::mem::take(&mut state.ahead);
            let whole_chunk = bytes.is_empty();
            if whole_chunk {
                bytes = self.read_range(&state.file, start, CHUNK_BYTES)?;
            }
            let at_end = start + bytes.len() as u64 >= state.file.info.size;
            let line_feed = state.line_feed();
            let unit = state.unit;
            let mut line_start = 0;
            let mut index = 0;
            while index + unit <= bytes.len() && lines.len() < limit {
                if &bytes[index..index + unit] == line_feed {
                    let line = state.line(&bytes[line_start..index], start + line_start as u64);
                    lines.push(line);
                    line_start = index + unit;
                }
                index += unit;
            }
            if lines.len() == limit && line_start < bytes.len() {
                state.position = start + line_start as u64;
                state.ahead = bytes.split_off(line_start);
                break;
            }
            let rest = &bytes[line_start..];
            if at_end {
                if !rest.is_empty() {
                    let line = state.line(rest, start + line_start as u64);
                    lines.push(line);
                }
                state.position = state.file.info.size;
                state.done = true;
            } else if line_start == 0 && whole_chunk {
                // A line longer than one read: cut it there.
                let line = state.line(rest, start);
                lines.push(line);
                state.position = start + bytes.len() as u64;
            } else {
                state.position = start + line_start as u64;
            }
            if bytes.is_empty() {
                state.done = true;
            }
        }
        Ok(TextLinePage {
            lines,
            done: state.done,
            had_errors: state.had_errors,
        })
    }
}
