//! Locating the sections of an opened file and reading them as arrays.

use zerocopy::{FromBytes, Immutable, KnownLayout};

use crate::error::IndexError;
use crate::format::{SectionId, TableEntry, ALIGNMENT, HEADER_LEN};
use crate::strings::{Offsets, StrSection};

/// A section's place in the file. `len == 0` means the file has no such
/// section, which reads as an empty or all-default column.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Span {
    pub offset: usize,
    pub len: usize,
}

impl Span {
    pub(crate) fn is_absent(self) -> bool {
        self.len == 0
    }
}

/// The two sections of a string column.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StrSpan {
    pub offsets: Span,
    /// Offsets are 8 bytes each instead of 4.
    pub wide: bool,
    pub bytes: Span,
}

/// Every section this version knows, located.
#[derive(Clone, Debug, Default)]
pub(crate) struct Spans {
    pub meta: Span,
    pub parent: Span,
    pub subtree_end: Span,
    pub flags: Span,
    pub size: Span,
    pub times: [Span; 5],
    pub inode: Span,
    pub meta_addr: Span,
    pub meta_addr_high: Span,
    pub ext_id: Span,
    pub name_rank: Span,
    pub path_rank: Span,
    pub nid_rank: Span,
    pub names: StrSpan,
    pub names_low: StrSpan,
    pub nids: StrSpan,
    pub by_name: Span,
    pub by_meta: Span,
    pub by_nid: Span,
    pub by_child: Span,
    pub extensions: StrSpan,
    pub ext_counts: Span,
    pub dir_rows: Span,
    pub dir_children: Span,
    pub dir_deleted_children: Span,
    pub dir_live_files: Span,
    pub dir_flags: Span,
    pub link_rows: Span,
    pub links: StrSpan,
    pub parent_id_rows: Span,
    pub parent_ids: StrSpan,
    pub path_rows: Span,
    pub path_kinds: Span,
    pub paths: StrSpan,
    pub time_keys: Span,
    pub time_texts: StrSpan,
    pub orphan_starts: Span,
    pub orphan_ids: StrSpan,
    pub unreadable: StrSpan,
}

/// What a section id refers to inside [`Spans`].
enum Slot<'a> {
    /// Elements of this many bytes.
    Fixed(&'a mut Span, u32),
    Offsets(&'a mut StrSpan),
    Bytes(&'a mut Span),
}

impl Spans {
    /// Places every known section of the table. `data_end` is where the
    /// section table starts; sections lie between the header and it.
    pub(crate) fn resolve(entries: &[TableEntry], data_end: u64) -> Result<Self, IndexError> {
        let mut spans = Self::default();
        for entry in entries {
            let Some(slot) = spans.slot(entry.id) else {
                // A section added by a later build.
                continue;
            };
            let end = entry.offset.checked_add(entry.len);
            if entry.offset < HEADER_LEN as u64
                || entry.offset % ALIGNMENT != 0
                || end.is_none_or(|end| end > data_end)
            {
                return Err(IndexError::corrupt(format!(
                    "section {} lies outside the file",
                    entry.id
                )));
            }
            let located = Span {
                offset: usize::try_from(entry.offset)
                    .map_err(|_| IndexError::corrupt("section offset exceeds memory"))?,
                len: usize::try_from(entry.len)
                    .map_err(|_| IndexError::corrupt("section length exceeds memory"))?,
            };
            let wrong_width =
                || IndexError::corrupt(format!("section {} has the wrong element size", entry.id));
            let target = match slot {
                Slot::Fixed(target, element) => {
                    if entry.element != element || entry.len % u64::from(element) != 0 {
                        return Err(wrong_width());
                    }
                    target
                }
                Slot::Bytes(target) => {
                    if entry.element != 1 {
                        return Err(wrong_width());
                    }
                    target
                }
                Slot::Offsets(target) => {
                    if !matches!(entry.element, 4 | 8) || entry.len % u64::from(entry.element) != 0
                    {
                        return Err(wrong_width());
                    }
                    target.wide = entry.element == 8;
                    &mut target.offsets
                }
            };
            if !target.is_absent() {
                return Err(IndexError::corrupt(format!(
                    "section {} appears twice",
                    entry.id
                )));
            }
            *target = located;
        }
        Ok(spans)
    }

    fn slot(&mut self, id: u32) -> Option<Slot<'_>> {
        if let Some(field) = id
            .checked_sub(SectionId::TimeFirst.code())
            .and_then(|field| self.times.get_mut(field as usize))
        {
            return Some(Slot::Fixed(field, 8));
        }
        use SectionId as Id;
        let section = Id::ALL.into_iter().find(|section| section.code() == id)?;
        Some(match section {
            Id::Meta => Slot::Bytes(&mut self.meta),
            Id::Parent => Slot::Fixed(&mut self.parent, 4),
            Id::SubtreeEnd => Slot::Fixed(&mut self.subtree_end, 4),
            Id::Flags => Slot::Fixed(&mut self.flags, 2),
            Id::Size => Slot::Fixed(&mut self.size, 8),
            // Handled above: the five timestamp columns share one range.
            Id::TimeFirst => return None,
            Id::Inode => Slot::Fixed(&mut self.inode, 8),
            Id::MetaAddr => Slot::Fixed(&mut self.meta_addr, 8),
            Id::MetaAddrHigh => Slot::Fixed(&mut self.meta_addr_high, 8),
            Id::ExtId => Slot::Fixed(&mut self.ext_id, 4),
            Id::NameRank => Slot::Fixed(&mut self.name_rank, 4),
            Id::PathRank => Slot::Fixed(&mut self.path_rank, 4),
            Id::NidRank => Slot::Fixed(&mut self.nid_rank, 4),
            Id::NameOffsets => Slot::Offsets(&mut self.names),
            Id::NameBytes => Slot::Bytes(&mut self.names.bytes),
            Id::NameLowOffsets => Slot::Offsets(&mut self.names_low),
            Id::NameLowBytes => Slot::Bytes(&mut self.names_low.bytes),
            Id::NidOffsets => Slot::Offsets(&mut self.nids),
            Id::NidBytes => Slot::Bytes(&mut self.nids.bytes),
            Id::ByName => Slot::Fixed(&mut self.by_name, 4),
            Id::ByMeta => Slot::Fixed(&mut self.by_meta, 4),
            Id::ByNid => Slot::Fixed(&mut self.by_nid, 4),
            Id::ByChild => Slot::Fixed(&mut self.by_child, 4),
            Id::ExtOffsets => Slot::Offsets(&mut self.extensions),
            Id::ExtBytes => Slot::Bytes(&mut self.extensions.bytes),
            Id::ExtCounts => Slot::Fixed(&mut self.ext_counts, 4),
            Id::DirRows => Slot::Fixed(&mut self.dir_rows, 4),
            Id::DirChildren => Slot::Fixed(&mut self.dir_children, 4),
            Id::DirDeletedChildren => Slot::Fixed(&mut self.dir_deleted_children, 4),
            Id::DirLiveFiles => Slot::Fixed(&mut self.dir_live_files, 4),
            Id::DirFlags => Slot::Fixed(&mut self.dir_flags, 1),
            Id::LinkRows => Slot::Fixed(&mut self.link_rows, 4),
            Id::LinkOffsets => Slot::Offsets(&mut self.links),
            Id::LinkBytes => Slot::Bytes(&mut self.links.bytes),
            Id::ParentIdRows => Slot::Fixed(&mut self.parent_id_rows, 4),
            Id::ParentIdOffsets => Slot::Offsets(&mut self.parent_ids),
            Id::ParentIdBytes => Slot::Bytes(&mut self.parent_ids.bytes),
            Id::PathRows => Slot::Fixed(&mut self.path_rows, 4),
            Id::PathKinds => Slot::Fixed(&mut self.path_kinds, 1),
            Id::PathOffsets => Slot::Offsets(&mut self.paths),
            Id::PathBytes => Slot::Bytes(&mut self.paths.bytes),
            Id::TimeKeys => Slot::Fixed(&mut self.time_keys, 8),
            Id::TimeOffsets => Slot::Offsets(&mut self.time_texts),
            Id::TimeBytes => Slot::Bytes(&mut self.time_texts.bytes),
            Id::OrphanStarts => Slot::Fixed(&mut self.orphan_starts, 4),
            Id::OrphanOffsets => Slot::Offsets(&mut self.orphan_ids),
            Id::OrphanBytes => Slot::Bytes(&mut self.orphan_ids.bytes),
            Id::UnreadableOffsets => Slot::Offsets(&mut self.unreadable),
            Id::UnreadableBytes => Slot::Bytes(&mut self.unreadable.bytes),
        })
    }
}

/// The section at `span` as an array of `T`; empty when the section is
/// absent. Element size and alignment were checked when the file was opened.
pub(crate) fn typed<T>(bytes: &[u8], span: Span) -> &[T]
where
    T: FromBytes + Immutable + KnownLayout,
{
    raw(bytes, span)
        .and_then(|section| <[T]>::ref_from_bytes(section).ok())
        .unwrap_or_default()
}

/// The bytes of the section at `span`.
pub(crate) fn raw(bytes: &[u8], span: Span) -> Option<&[u8]> {
    bytes.get(span.offset..span.offset.checked_add(span.len)?)
}

/// The string column at `span`; a column without strings when it is absent.
pub(crate) fn strings(bytes: &[u8], span: StrSpan) -> Result<StrSection<'_>, IndexError> {
    if span.offsets.is_absent() {
        return Ok(StrSection::empty());
    }
    let offsets = if span.wide {
        Offsets::Wide(typed(bytes, span.offsets))
    } else {
        Offsets::Narrow(typed(bytes, span.offsets))
    };
    StrSection::new(offsets, raw(bytes, span.bytes).unwrap_or_default())
}
