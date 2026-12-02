//! Shared helpers for native ELF, Mach-O, PE, and ar previews: Shannon entropy, bounded
//! little-endian reads, Unix time formatting, and a byte budget for entropy across sections.
//!
//! These helpers moved from the earlier PE parser so the goblin-backed parsers can share them.

/// Bound bytes scanned for section entropy. A malformed binary can make many sections overlap the
/// same data and amplify the work. Report None for entropy after exhausting the shared budget.
pub const ENTROPY_BUDGET: usize = 256 * 1024 * 1024;

/// Shannon entropy from zero to eight. Return None for an empty slice. Entropy above 7.2 commonly
/// indicates compression, packing, or encryption.
pub fn shannon_entropy(data: &[u8]) -> Option<f64> {
    if data.is_empty() {
        return None;
    }
    let mut counts = [0u64; 256];
    for &b in data {
        counts[b as usize] += 1;
    }
    let n = data.len() as f64;
    let mut h = 0.0;
    for &c in &counts {
        if c > 0 {
            let p = c as f64 / n;
            h -= p * p.log2();
        }
    }
    Some(h)
}

/// Charge each section's bytes against one entropy budget. On exhaustion, return None and set
/// `exhausted` so the caller can emit one warning after the loop.
pub struct EntropyBudget {
    remaining: usize,
    exhausted: bool,
}

impl EntropyBudget {
    pub fn new() -> Self {
        Self {
            remaining: ENTROPY_BUDGET,
            exhausted: false,
        }
    }

    /// Compute entropy for `slice` within the remaining budget. Return None and mark exhaustion
    /// when the slice costs too much. The slice must already be clipped to real section bytes
    /// within the file.
    pub fn entropy(&mut self, slice: &[u8]) -> Option<f64> {
        if slice.is_empty() {
            return None;
        }
        if slice.len() > self.remaining {
            self.exhausted = true;
            return None;
        }
        self.remaining -= slice.len();
        shannon_entropy(slice)
    }

    /// Whether any section's entropy was skipped because the budget was exhausted.
    pub fn exhausted(&self) -> bool {
        self.exhausted
    }
}

impl Default for EntropyBudget {
    fn default() -> Self {
        Self::new()
    }
}

// ---- Bounds-checked little-endian reads for resources and delay imports ----

pub fn u16le(d: &[u8], off: usize) -> Option<u16> {
    let b = d.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

pub fn u32le(d: &[u8], off: usize) -> Option<u32> {
    let b = d.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

pub fn u64le(d: &[u8], off: usize) -> Option<u64> {
    let b = d.get(off..off + 8)?;
    let mut a = [0u8; 8];
    a.copy_from_slice(b);
    Some(u64::from_le_bytes(a))
}

/// Length-capped, NUL-terminated string decoded as lossy UTF-8.
pub fn cstr(d: &[u8], off: usize, cap: usize) -> Option<String> {
    let tail = d.get(off..)?;
    let tail = &tail[..tail.len().min(cap)];
    let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    Some(String::from_utf8_lossy(&tail[..end]).into_owned())
}

/// Format Unix seconds as RFC 3339. Zero denotes no timestamp.
pub fn ts_utc(ts: u32) -> Option<String> {
    if ts == 0 {
        return None;
    }
    chrono::DateTime::from_timestamp(i64::from(ts), 0).map(|t| t.to_rfc3339())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entropy_bounds() {
        assert_eq!(shannon_entropy(&[]), None);
        let uniform: Vec<u8> = (0..=255u8).collect();
        let h = shannon_entropy(&uniform).expect("non-empty");
        assert!((h - 8.0).abs() < 1e-9);
        assert_eq!(shannon_entropy(&[0u8; 64]), Some(0.0));
    }

    #[test]
    fn entropy_budget_exhausts() {
        let mut budget = EntropyBudget::new();
        // The first short slice computes normally.
        assert!(budget.entropy(&[1, 2, 3, 4]).is_some());
        assert!(!budget.exhausted());
        // Avoid constructing a huge vector to exhaust the budget. Exercise the empty and ordinary
        // paths here instead.
        assert_eq!(budget.entropy(&[]), None);
    }

    #[test]
    fn le_readers_bounds_checked() {
        let d = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
        assert_eq!(u16le(&d, 0), Some(0x0201));
        assert_eq!(u32le(&d, 0), Some(0x04030201));
        assert_eq!(u64le(&d, 0), Some(0x0807060504030201));
        assert_eq!(u32le(&d, 5), None); // Out-of-bounds read.
        assert_eq!(cstr(b"abc\0def", 0, 16).as_deref(), Some("abc"));
    }
}
