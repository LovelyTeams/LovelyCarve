//! The `Meta` section: which volume the index covers and what the builder
//! knew about the walk as a whole.

use crate::entry::{DirStats, IndexIdentity, IndexSummary};
use crate::error::IndexError;
use crate::format::{read_u32, read_u64};
use crate::timestamp::ColumnRule;

/// An encoded [`ColumnRule`] for a column that follows none.
const NO_RULE: [u8; 2] = [0xFF, 0xFF];

/// Everything stored in the `Meta` section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Meta {
    pub identity: IndexIdentity,
    pub summary: IndexSummary,
    /// First row after the volume root's own tree; orphan groups follow it.
    pub root_end: u32,
    /// How each timestamp column spells its values, in `TimeField` order.
    pub time_rules: [Option<ColumnRule>; 5],
}

impl Meta {
    pub(crate) fn encode(&self) -> Vec<u8> {
        let identity = &self.identity;
        let summary = &self.summary;
        let mut out = Vec::new();
        for text in [
            &identity.image_id,
            &identity.volume_key,
            &identity.built_at,
            &identity.fingerprint,
            &identity.indexed_at,
        ] {
            out.extend_from_slice(&(text.len() as u32).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        out.extend_from_slice(&identity.vol_id.to_le_bytes());
        out.extend_from_slice(&identity.source_volume_size.to_le_bytes());
        out.extend_from_slice(&summary.entry_count.to_le_bytes());
        out.extend_from_slice(&summary.dir_count.to_le_bytes());
        out.extend_from_slice(&self.root_end.to_le_bytes());
        out.extend_from_slice(&summary.root.children.to_le_bytes());
        out.extend_from_slice(&summary.root.deleted_children.to_le_bytes());
        out.extend_from_slice(&summary.root.live_files_below.to_le_bytes());
        out.push(u8::from(summary.truncated));
        out.push(u8::from(summary.root_walked));
        out.push(u8::from(summary.root.complete));
        for rule in self.time_rules {
            out.extend_from_slice(&rule.map_or(NO_RULE, ColumnRule::encode));
        }
        out
    }

    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, IndexError> {
        let mut reader = Reader { bytes, at: 0 };
        let identity_texts = [
            reader.text()?,
            reader.text()?,
            reader.text()?,
            reader.text()?,
            reader.text()?,
        ];
        let [image_id, volume_key, built_at, fingerprint, indexed_at] = identity_texts;
        let vol_id = reader.u64()? as i64;
        let source_volume_size = reader.u64()?;
        let entry_count = reader.u64()?;
        let dir_count = reader.u64()?;
        let root_end = reader.u32()?;
        let children = reader.u32()?;
        let deleted_children = reader.u32()?;
        let live_files_below = reader.u32()?;
        let truncated = reader.byte()? != 0;
        let root_walked = reader.byte()? != 0;
        let complete = reader.byte()? != 0;
        let mut time_rules = [None; 5];
        for rule in &mut time_rules {
            let encoded = [reader.byte()?, reader.byte()?];
            *rule = match encoded {
                NO_RULE => None,
                other => Some(
                    ColumnRule::decode(other)
                        .ok_or_else(|| IndexError::corrupt("unknown timestamp rule"))?,
                ),
            };
        }
        Ok(Self {
            identity: IndexIdentity {
                image_id,
                volume_key,
                vol_id,
                built_at,
                fingerprint,
                indexed_at,
                source_volume_size,
            },
            summary: IndexSummary {
                entry_count,
                truncated,
                root_walked,
                dir_count,
                root: DirStats {
                    children,
                    deleted_children,
                    live_files_below,
                    complete,
                },
            },
            root_end,
            time_rules,
        })
    }
}

/// A bounds-checked cursor over the section's bytes.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn short() -> IndexError {
        IndexError::corrupt("meta section is cut short")
    }

    fn byte(&mut self) -> Result<u8, IndexError> {
        let byte = self.bytes.get(self.at).copied().ok_or_else(Self::short)?;
        self.at += 1;
        Ok(byte)
    }

    fn u32(&mut self) -> Result<u32, IndexError> {
        let value = read_u32(self.bytes, self.at).ok_or_else(Self::short)?;
        self.at += 4;
        Ok(value)
    }

    fn u64(&mut self) -> Result<u64, IndexError> {
        let value = read_u64(self.bytes, self.at).ok_or_else(Self::short)?;
        self.at += 8;
        Ok(value)
    }

    fn text(&mut self) -> Result<String, IndexError> {
        let len = self.u32()? as usize;
        let end = self.at.checked_add(len).ok_or_else(Self::short)?;
        let raw = self.bytes.get(self.at..end).ok_or_else(Self::short)?;
        self.at = end;
        String::from_utf8(raw.to_vec()).map_err(|_| IndexError::corrupt("meta text is not UTF-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timestamp::{Fraction, Suffix};

    #[test]
    fn meta_round_trips_and_rejects_short_input() {
        let meta = Meta {
            identity: IndexIdentity {
                image_id: "镜像-1".into(),
                volume_key: "part:2".into(),
                vol_id: -3,
                built_at: "2026-12-01T08:00:00.000Z".into(),
                fingerprint: "sha256:abc".into(),
                indexed_at: "2026-12-01T08:00:09.000Z".into(),
                source_volume_size: 1 << 40,
            },
            summary: IndexSummary {
                entry_count: 1_301_396,
                truncated: true,
                root_walked: true,
                dir_count: 152_534,
                root: DirStats {
                    children: 19,
                    deleted_children: 2,
                    live_files_below: 1_100_000,
                    complete: true,
                },
            },
            root_end: 1_301_000,
            time_rules: [
                Some(ColumnRule {
                    fraction: Fraction::Auto,
                    suffix: Suffix::PlusZero,
                }),
                None,
                Some(ColumnRule {
                    fraction: Fraction::Fixed(3),
                    suffix: Suffix::None,
                }),
                None,
                None,
            ],
        };
        let bytes = meta.encode();
        assert_eq!(Meta::decode(&bytes).expect("decode"), meta);
        for cut in [0, 3, bytes.len() / 2, bytes.len() - 1] {
            assert!(Meta::decode(&bytes[..cut]).is_err(), "cut at {cut}");
        }
    }
}
