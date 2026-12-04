//! Shape checks when a file is opened, and the full verification.

use rayon::prelude::*;

use super::sections::{raw, typed};
use super::VolumeIndex;
use crate::entry::EntryKind;
use crate::error::IndexError;
use crate::format::{ORPHAN_PARENT, ROOT_PARENT};
use crate::natural::natural_cmp_bytes;

fn expect(what: &str, got: usize, want: usize) -> Result<(), IndexError> {
    if got == want {
        Ok(())
    } else {
        Err(IndexError::corrupt(format!(
            "{what} has {got} elements, expected {want}"
        )))
    }
}

impl VolumeIndex {
    /// Checks that every section has the length the row count and the other
    /// sections call for. Runs at open time and reads no section data.
    pub(super) fn check_shape(&self) -> Result<(), IndexError> {
        let rows = self.rows as usize;
        let spans = &self.spans;
        let bytes = self.bytes();
        let meta = &self.meta;
        expect("entry count", meta.summary.entry_count as usize, rows)?;
        if meta.root_end > self.rows {
            return Err(IndexError::corrupt("root rows exceed the row count"));
        }

        for (what, span) in [
            ("parent", spans.parent),
            ("subtree_end", spans.subtree_end),
            ("ext_id", spans.ext_id),
            ("name_rank", spans.name_rank),
            ("path_rank", spans.path_rank),
            ("nid_rank", spans.nid_rank),
            ("by_name", spans.by_name),
            ("by_meta", spans.by_meta),
            ("by_nid", spans.by_nid),
            ("by_child", spans.by_child),
        ] {
            expect(what, self.u32s(span).len(), rows)?;
        }
        expect("flags", typed::<u16>(bytes, spans.flags).len(), rows)?;
        expect("size", typed::<u64>(bytes, spans.size).len(), rows)?;
        // Columns that may be left out when every row has the default.
        let optional = [spans.inode, spans.meta_addr, spans.meta_addr_high]
            .into_iter()
            .chain(spans.times);
        for span in optional {
            if !span.is_absent() {
                expect("optional column", typed::<u64>(bytes, span).len(), rows)?;
            }
        }
        for (what, span) in [
            ("names", spans.names),
            ("lowercase names", spans.names_low),
            ("node ids", spans.nids),
        ] {
            expect(what, self.strings(span)?.len(), rows)?;
        }

        let extensions = self.strings(spans.extensions)?.len();
        expect(
            "extension counts",
            self.u32s(spans.ext_counts).len(),
            extensions + 1,
        )?;

        let directories = self.u32s(spans.dir_rows).len();
        expect(
            "directory count",
            meta.summary.dir_count as usize,
            directories,
        )?;
        expect(
            "dir_children",
            self.u32s(spans.dir_children).len(),
            directories,
        )?;
        expect(
            "dir_deleted_children",
            self.u32s(spans.dir_deleted_children).len(),
            directories,
        )?;
        expect(
            "dir_live_files",
            self.u32s(spans.dir_live_files).len(),
            directories,
        )?;
        expect(
            "dir_flags",
            typed::<u8>(bytes, spans.dir_flags).len(),
            directories,
        )?;

        expect(
            "link targets",
            self.strings(spans.links)?.len(),
            self.u32s(spans.link_rows).len(),
        )?;
        expect(
            "parent id exceptions",
            self.strings(spans.parent_ids)?.len(),
            self.u32s(spans.parent_id_rows).len(),
        )?;
        let path_exceptions = self.u32s(spans.path_rows).len();
        expect(
            "path exceptions",
            self.strings(spans.paths)?.len(),
            path_exceptions,
        )?;
        expect(
            "path exception kinds",
            typed::<u8>(bytes, spans.path_kinds).len(),
            path_exceptions,
        )?;
        expect(
            "timestamp exceptions",
            self.strings(spans.time_texts)?.len(),
            typed::<u64>(bytes, spans.time_keys).len(),
        )?;
        expect(
            "unfinished unreadable directory",
            self.strings(spans.unreadable)?.len() % 3,
            0,
        )?;
        let orphans = self.strings(spans.orphan_ids)?.len();
        let starts = self.u32s(spans.orphan_starts).len();
        expect(
            "orphan groups",
            starts,
            if orphans == 0 { 0 } else { orphans + 1 },
        )
    }

    /// Checks everything a reader relies on: the checksum of every section,
    /// that parents precede their children and subtrees nest, that every
    /// string is in range and UTF-8, that every stored row number, rank and
    /// dictionary id points inside its column, and that the orders the
    /// lookups search hold every row once, sorted.
    ///
    /// Opening a file does none of this. Run it before publishing a freshly
    /// written index and before trusting one that was not built in this
    /// session.
    pub fn verify(&self) -> Result<(), IndexError> {
        // The three checks read the same sections and nothing else, so they
        // run side by side. A checksum mismatch is the one reported first.
        let (checksums, (columns, orders)) = rayon::join(
            || self.verify_checksums(),
            || rayon::join(|| self.verify_columns(), || self.verify_orders()),
        );
        checksums?;
        columns?;
        orders
    }

    fn verify_checksums(&self) -> Result<(), IndexError> {
        let bytes = self.bytes();
        self.entries.par_iter().try_for_each(|entry| {
            let section = usize::try_from(entry.offset)
                .ok()
                .zip(usize::try_from(entry.len).ok())
                .and_then(|(offset, len)| bytes.get(offset..offset.checked_add(len)?))
                .ok_or_else(|| IndexError::corrupt("section lies outside the file"))?;
            if crc32fast::hash(section) == entry.crc {
                Ok(())
            } else {
                Err(IndexError::corrupt(format!(
                    "section {} checksum mismatch",
                    entry.id
                )))
            }
        })
    }

    /// The four orders: each lists every row once, in its sort order.
    fn verify_orders(&self) -> Result<(), IndexError> {
        let spans = &self.spans;
        let names = self.strings(spans.names)?;
        let names_low = self.strings(spans.names_low)?;
        let nids = self.strings(spans.nids)?;
        let parents = self.u32s(spans.parent);
        let parent_of = |row: u32| {
            parents
                .get(row as usize)
                .copied()
                .ok_or_else(|| IndexError::corrupt("an order names a row outside the index"))
        };
        let address_of = |row: u32| {
            (
                self.u64_at(spans.meta_addr, row as usize),
                self.u64_at(spans.meta_addr_high, row as usize),
            )
        };
        let (by_name, (by_meta, (by_nid, by_child))) = rayon::join(
            || {
                self.verify_order("by_name", spans.by_name, |before, after| {
                    let order = natural_cmp_bytes(
                        names.bytes_of(before as usize)?,
                        names.bytes_of(after as usize)?,
                    )
                    .then(
                        nids.bytes_of(before as usize)?
                            .cmp(nids.bytes_of(after as usize)?),
                    );
                    Ok(order.is_le())
                })
            },
            || {
                rayon::join(
                    || {
                        self.verify_order("by_meta", spans.by_meta, |before, after| {
                            Ok((address_of(before), before) < (address_of(after), after))
                        })
                    },
                    || {
                        rayon::join(
                            || {
                                self.verify_order("by_nid", spans.by_nid, |before, after| {
                                    Ok(nids.bytes_of(before as usize)?
                                        <= nids.bytes_of(after as usize)?)
                                })
                            },
                            || {
                                self.verify_order("by_child", spans.by_child, |before, after| {
                                    let left = (
                                        parent_of(before)?,
                                        names_low.bytes_of(before as usize)?,
                                        before,
                                    );
                                    let right = (
                                        parent_of(after)?,
                                        names_low.bytes_of(after as usize)?,
                                        after,
                                    );
                                    Ok(left < right)
                                })
                            },
                        )
                    },
                )
            },
        );
        by_name?;
        by_meta?;
        by_nid?;
        by_child
    }

    /// Checks that the order at `span` lists every row exactly once and that
    /// `in_order` holds for every two neighbours.
    fn verify_order(
        &self,
        what: &str,
        span: super::sections::Span,
        in_order: impl Fn(u32, u32) -> Result<bool, IndexError> + Sync,
    ) -> Result<(), IndexError> {
        let order = self.u32s(span);
        let mut listed = vec![false; self.rows as usize];
        for &row in order {
            match listed.get_mut(row as usize) {
                Some(seen) if !*seen => *seen = true,
                _ => {
                    return Err(IndexError::corrupt(format!(
                        "{what} does not list every row once"
                    )))
                }
            }
        }
        order.par_windows(2).try_for_each(|pair| {
            if in_order(pair[0], pair[1])? {
                Ok(())
            } else {
                Err(IndexError::corrupt(format!("{what} is not sorted")))
            }
        })
    }

    /// Tree shape, strings, and the range of every stored number.
    fn verify_columns(&self) -> Result<(), IndexError> {
        let bytes = self.bytes();
        let spans = &self.spans;
        let rows = self.rows;
        let parents = self.u32s(spans.parent);
        let ends = self.u32s(spans.subtree_end);
        for (row, (&above, &end)) in (0..rows).zip(parents.iter().zip(ends)) {
            if end <= row || end > rows {
                return Err(IndexError::corrupt(format!("row {row}: subtree end {end}")));
            }
            if above != ROOT_PARENT && above != ORPHAN_PARENT {
                let parent_end = ends.get(above as usize).copied().unwrap_or(0);
                if above >= row || end > parent_end {
                    return Err(IndexError::corrupt(format!(
                        "row {row} does not nest under its parent {above}"
                    )));
                }
            }
        }

        for span in [spans.names, spans.names_low, spans.nids] {
            let column = self.strings(span)?;
            for index in 0..column.len() {
                column.str_of(index)?;
            }
        }
        for span in [
            spans.extensions,
            spans.links,
            spans.parent_ids,
            spans.paths,
            spans.time_texts,
            spans.orphan_ids,
            spans.unreadable,
        ] {
            let column = self.strings(span)?;
            for index in 0..column.len() {
                column.str_of(index)?;
            }
        }

        let below = |what: &str, values: &[u32], limit: u32| -> Result<(), IndexError> {
            match values.iter().find(|&&value| value >= limit) {
                None => Ok(()),
                Some(value) => Err(IndexError::corrupt(format!(
                    "{what} holds {value}, limit {limit}"
                ))),
            }
        };
        below("name_rank", self.u32s(spans.name_rank), rows)?;
        below("path_rank", self.u32s(spans.path_rank), rows)?;
        below("nid_rank", self.u32s(spans.nid_rank), rows)?;
        let extension_ids = self.u32s(spans.ext_counts).len() as u32;
        below("ext_id", self.u32s(spans.ext_id), extension_ids)?;

        let ascending = |what: &str, values: &[u32]| -> Result<(), IndexError> {
            if values.windows(2).all(|pair| pair[0] < pair[1]) {
                below(what, values, rows)
            } else {
                Err(IndexError::corrupt(format!("{what} is not in row order")))
            }
        };
        let directories = self.u32s(spans.dir_rows);
        ascending("dir_rows", directories)?;
        let flags: &[u16] = typed(bytes, spans.flags);
        if directories.iter().any(|&row| {
            flags
                .get(row as usize)
                .is_none_or(|&row_flags| EntryKind::from_bits(row_flags) != EntryKind::Dir)
        }) {
            return Err(IndexError::corrupt(
                "dir_rows names a row that is no directory",
            ));
        }
        ascending("link rows", self.u32s(spans.link_rows))?;
        ascending("parent id exception rows", self.u32s(spans.parent_id_rows))?;
        ascending("path exception rows", self.u32s(spans.path_rows))?;
        let time_keys: &[u64] = typed(bytes, spans.time_keys);
        if !time_keys.windows(2).all(|pair| pair[0] < pair[1])
            || time_keys
                .iter()
                .any(|&key| key >> 3 >= u64::from(rows) || key & 7 > 4)
        {
            return Err(IndexError::corrupt("timestamp exceptions are out of order"));
        }

        let starts = self.u32s(spans.orphan_starts);
        if let (Some(&first), Some(&last)) = (starts.first(), starts.last()) {
            if first != self.meta.root_end
                || last != rows
                || !starts.windows(2).all(|pair| pair[0] < pair[1])
            {
                return Err(IndexError::corrupt(
                    "orphan groups do not tile the last rows",
                ));
            }
        } else if self.meta.root_end != rows {
            return Err(IndexError::corrupt(
                "rows after the root tree belong to no group",
            ));
        }
        if raw(bytes, spans.meta).is_none() {
            return Err(IndexError::corrupt("meta section is missing"));
        }
        Ok(())
    }
}
