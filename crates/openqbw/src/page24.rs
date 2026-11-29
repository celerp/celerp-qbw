//! Page layer of the QuickBooks Enterprise 23/24 company file (the SQL Anywhere 17 page store as
//! those versions write it).
//!
//! Each 4096-byte page is cut into sectors: seven of 512 bytes (0x000..0xE00) and an eighth of
//! 496 bytes (0xE00..0xFF0). A sector is stored as its logical bytes rotated left by `rot` and then
//! offset by an additive keystream: stored byte `i` = logical byte `(i - rot) mod 512` + `base` +
//! `i * step` (mod 256). The base of sector `s` is the page base `B + s`; steps come in pairs
//! (pairing phase `q`), and the rotation of sector `s` follows sector 0's: `r0 - 2 * floor((s + q) / 2)`.
//!
//! Sector 0 starts with the page's own number, so trying every step and aligning the number fixes
//! the base and rotation of sector 0. A sector whose key is not known is solved from known
//! plaintext: every row starts with its length, which is the gap to the next row start in the
//! page's slot directory (the last row ends at 0xFFC).
//!
//! Sector 7 adds `d * C[i]` (odd `d`, a correction row `C` chosen by the sector's rotation) to the
//! keystream, and stores its logical bytes in an order where a 16-byte block is moved to the end;
//! the page's last 12 logical bytes repeat header bytes 18..20 and 6..16.
//!
//! Every function here works on fixed-size inputs and bounded loops: a page that is short, a
//! rotation outside a sector, or a slot directory past its sectors is refused (`None` or no
//! candidates), never read past its end.

/// Bytes in a page.
pub const PAGE: usize = 4096;
/// Bytes in each of sectors 0..=6.
pub const SECTOR: usize = 512;
/// End of the logical bytes held by sectors 0..=6.
pub const LOW_END: usize = 7 * SECTOR;
/// Bytes in sector 7.
pub const S7: usize = 496;
/// End of sector 7 in the stored page.
pub const S7_END: usize = LOW_END + S7;
/// Where the last row of a page ends.
pub const ROWS_END: usize = 4092;
const SLOTS: usize = 28;
const MAX_SLOTS: usize = 1500;

/// How one sector is stored: its rotation, keystream step and base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectorKey {
    /// Left rotation of the logical bytes, 0..512.
    pub rot: u16,
    /// Keystream step per byte.
    pub step: u8,
    /// Keystream base.
    pub base: u8,
}

fn u16_at(b: &[u8], at: usize) -> usize {
    usize::from(b[at]) | usize::from(b[at + 1]) << 8
}

/// The logical bytes of one stored sector of sectors 0..=6 under `key`; `None` for a sector that
/// is not 512 bytes or a rotation outside it.
pub fn decode_sector(stored: &[u8], key: SectorKey) -> Option<[u8; SECTOR]> {
    let r = usize::from(key.rot);
    if stored.len() != SECTOR || r >= SECTOR {
        return None;
    }
    let mut out = [0u8; SECTOR];
    for (j, o) in out.iter_mut().enumerate() {
        let i = (j + r) % SECTOR;
        *o = stored[i].wrapping_sub(key.base).wrapping_sub((i as u8).wrapping_mul(key.step));
    }
    Some(out)
}

/// Whether `h` (logical sector 0) is a page header: the store's marker byte, a known page kind
/// and a slot count the page can hold.
pub fn header_ok(h: &[u8]) -> bool {
    let kind = h[17];
    h[16] == 4 && (kind <= 4 || (0x10..=0x14).contains(&kind)) && u16_at(h, 22) <= MAX_SLOTS
}

/// Every key for stored sector 0 under which the page's number `page_no` reads at the start of a
/// valid header. A page that is not 4096 bytes gives none.
pub fn sector0_keys(page: &[u8], page_no: u32) -> Vec<SectorKey> {
    sector0_anchors(page, page_no).into_iter().filter(|&k| decode_sector(&page[..SECTOR], k).is_some_and(|h| header_ok(&h))).collect()
}

/// Every key for stored sector 0 under which the page's number `page_no` reads (at any place,
/// with no header check: an empty page's header is not a row page's). A page that is not 4096
/// bytes gives none.
pub fn sector0_anchors(page: &[u8], page_no: u32) -> Vec<SectorKey> {
    let mut out = Vec::new();
    if page.len() != PAGE {
        return out;
    }
    let pat = page_no.to_le_bytes();
    let raw = &page[..SECTOR];
    for step in 0..=255u8 {
        let off = |i: usize| raw[i].wrapping_sub((i as u8).wrapping_mul(step));
        for pos in 0..SECTOR {
            let base = off(pos).wrapping_sub(pat[0]);
            if (1..4).all(|k| off((pos + k) % SECTOR).wrapping_sub(base) == pat[k]) {
                out.push(SectorKey { rot: pos as u16, step, base });
            }
        }
    }
    out
}

/// The pairing phase from the steps of sectors 0..=7: 0 when sectors pair (0,1)(2,3)(4,5)(6,7),
/// 1 when they pair (1,2)(3,4)(5,6); `None` when the steps say neither.
pub fn pairing(steps: &[u8; 8]) -> Option<u8> {
    let a = [0, 2, 4, 6].iter().filter(|&&i| steps[i] == steps[i + 1]).count();
    let b = [1, 3, 5].iter().filter(|&&i| steps[i] == steps[i + 1]).count();
    match a.cmp(&b) {
        std::cmp::Ordering::Greater => Some(0),
        std::cmp::Ordering::Less => Some(1),
        std::cmp::Ordering::Equal => None,
    }
}

/// The rotation of sector `s` from sector 0's rotation `r0` and the pairing phase `q`.
pub fn sector_rot(r0: u16, s: usize, q: u8) -> u16 {
    let shift = 2 * ((s + usize::from(q)) / 2) as i64;
    (i64::from(r0) - shift).rem_euclid(SECTOR as i64) as u16
}

/// The logical bytes 0..0xE00 of `page` from the keys of sectors 0..=6.
pub fn decode_low(page: &[u8], keys: &[SectorKey; 7]) -> Option<[u8; LOW_END]> {
    if page.len() != PAGE {
        return None;
    }
    let mut out = [0u8; LOW_END];
    for (s, key) in keys.iter().enumerate() {
        let sec = decode_sector(&page[s * SECTOR..(s + 1) * SECTOR], *key)?;
        out[s * SECTOR..(s + 1) * SECTOR].copy_from_slice(&sec);
    }
    Some(out)
}

/// The row starts the slot directory of logical page `l` lists, ascending; `None` when the
/// directory runs past the low sectors or a start lies outside the page's rows.
pub fn row_starts(l: &[u8]) -> Option<Vec<usize>> {
    let n = u16_at(l, 22);
    if n > MAX_SLOTS || SLOTS + 2 * n > LOW_END.min(l.len()) {
        return None;
    }
    let mut starts: Vec<usize> =
        (0..n).map(|i| u16_at(l, SLOTS + 2 * i)).filter(|&x| x != 0).map(|x| SLOTS + x).collect();
    starts.sort_unstable();
    starts.dedup();
    if starts.last().is_some_and(|&x| x + 2 > ROWS_END) {
        return None;
    }
    Some(starts)
}

/// Row starts before `limit` whose stored length is the gap to the next start (the last row
/// ends at 0xFFC), each with whether it agrees.
pub fn row_chain(l: &[u8], starts: &[usize], limit: usize) -> Vec<(usize, bool)> {
    let limit = limit.min(l.len());
    let mut out = Vec::new();
    for (i, &s) in starts.iter().enumerate() {
        if s + 2 > limit {
            break;
        }
        let next = starts.get(i + 1).copied().unwrap_or(ROWS_END);
        out.push((s, u16_at(l, s) == next - s));
    }
    out
}

/// The known plaintext of sector `s` (offsets inside it) from row lengths: each row's first two
/// bytes are its length, the gap to the next start.
pub fn known_from_rows(starts: &[usize], s: usize) -> Vec<(usize, u8)> {
    let a = s * SECTOR;
    let mut out = Vec::new();
    for (i, &x) in starts.iter().enumerate() {
        let len = starts.get(i + 1).copied().unwrap_or(ROWS_END) - x;
        for (k, v) in [(0, len as u8), (1, (len >> 8) as u8)] {
            if (a..a + SECTOR).contains(&(x + k)) {
                out.push((x + k - a, v));
            }
        }
    }
    out
}

/// Every key of a 512-byte stored sector under which all `known` logical bytes read: for each
/// rotation the first two fix step and base, the rest must agree. Fewer than two known bytes, or
/// a sector that is not 512 bytes, gives none.
pub fn solve_sector(stored: &[u8], known: &[(usize, u8)]) -> Vec<SectorKey> {
    let mut out = Vec::new();
    if known.len() < 2 || stored.len() != SECTOR || known.iter().any(|&(j, _)| j >= SECTOR) {
        return out;
    }
    let raw = |p: usize| i64::from(stored[p]);
    let (j0, v0) = (known[0].0, i64::from(known[0].1));
    let (j1, v1) = (known[1].0, i64::from(known[1].1));
    for r in 0..SECTOR {
        let (p0, p1) = ((j0 + r) % SECTOR, (j1 + r) % SECTOR);
        let dp = p1 as i64 - p0 as i64;
        let rhs = ((raw(p1) - v1) - (raw(p0) - v0)).rem_euclid(256);
        for step in 0..256i64 {
            if (dp * step - rhs).rem_euclid(256) != 0 {
                continue;
            }
            let base = (raw(p0) - v0 - p0 as i64 * step).rem_euclid(256);
            let agrees = known[2..].iter().all(|&(j, v)| {
                let p = (j + r) % SECTOR;
                (raw(p) - base - p as i64 * step).rem_euclid(256) == i64::from(v)
            });
            if agrees {
                out.push(SectorKey { rot: r as u16, step: step as u8, base: base as u8 });
            }
        }
    }
    out
}

/// For each logical offset of sector 7 (0..496), where it is stored under rotation `r7`. The
/// logical bytes are laid out as `L[0..T) ++ L[496..512) ++ L[T+16..496)` with `T = (496 - r7)
/// mod 512` and stored at `(j + r7) mod 512`; when the 16-byte block wraps (r7 below 16 or above
/// 496), the bytes landing past 496 fill the unused stored places in order. `None` for a
/// rotation outside the sector.
pub fn sector7_map(r7: u16) -> Option<[u16; S7]> {
    let r7 = usize::from(r7);
    if r7 >= SECTOR {
        return None;
    }
    let t = (S7 + SECTOR - r7) % SECTOR;
    let j = (0..t.min(S7)).chain(S7..SECTOR).chain(t + 16..S7).take(S7);
    let mut at: Vec<Option<usize>> = j.map(|j| Some((j + r7) % SECTOR).filter(|&p| p < S7)).collect();
    let mut used = [false; S7];
    for p in at.iter().flatten() {
        if std::mem::replace(&mut used[*p], true) {
            return None;
        }
    }
    let mut free = (0..S7).filter(|&p| !used[p]);
    let mut out = [0u16; S7];
    for (x, slot) in at.iter_mut().enumerate() {
        out[x] = slot.or_else(|| free.next())? as u16;
    }
    Some(out)
}

/// The logical bytes of stored sector 7 (496 bytes) under rotation `r7`, base, step, odd
/// multiplier `d` and correction row `c`.
pub fn decode_sector7(stored: &[u8], r7: u16, base: u8, step: u8, d: u8, c: &[u8; S7]) -> Option<[u8; S7]> {
    if stored.len() != S7 || d % 2 == 0 {
        return None;
    }
    let map = sector7_map(r7)?;
    let mut out = [0u8; S7];
    for (x, o) in out.iter_mut().enumerate() {
        let i = usize::from(map[x]);
        *o = stored[i]
            .wrapping_sub(base)
            .wrapping_sub((i as u8).wrapping_mul(step))
            .wrapping_sub(d.wrapping_mul(c[i]));
    }
    Some(out)
}

/// The whole logical page from its low sectors and sector 7: the last 12 bytes repeat header
/// bytes 18..20 and 6..16.
pub fn assemble(low: &[u8; LOW_END], s7: &[u8; S7]) -> [u8; ROWS_END] {
    let mut l = [0u8; ROWS_END];
    l[..LOW_END].copy_from_slice(low);
    l[LOW_END..S7_END].copy_from_slice(s7);
    l[S7_END..S7_END + 2].copy_from_slice(&low[18..20]);
    l[S7_END + 2..ROWS_END].copy_from_slice(&low[6..16]);
    l
}

/// How much `b` looks like row data: a zero counts 2, the digit '0' 3, other printable text 1,
/// a high byte -1.
pub fn plausibility(b: &[u8]) -> i64 {
    b.iter()
        .map(|&x| match x {
            0 => 2,
            0x30 => 3,
            9 | 10 | 13 | 32..=126 => 1,
            0x80..=0xFF => -1,
            _ => 0,
        })
        .sum()
}

pub mod store;
pub mod table;

#[cfg(test)]
mod tests;
