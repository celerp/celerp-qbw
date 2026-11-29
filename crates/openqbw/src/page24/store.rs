//! A whole Enterprise 23/24 company file decoded with no key file.
//!
//! Every key comes from the file itself:
//! - sector 0 of each page is keyed by its own page number ([`sector0_keys`]); the steps of the
//!   other sectors are the ones that leave the most zero bytes under the page base `B + s`;
//! - the pairing phase comes from the steps, or else from the phase the neighbouring pages in the
//!   same group of 32 follow;
//! - the sector-7 correction rows are learned from the file's empty pages (sectors 1..=6 all zero;
//!   these pages carry no row-page trailer, so every page of the file is tried),
//!   where the stored sector 7 minus its additive keystream is `d * C` with every `C` byte in 0..=16;
//! - a low sector whose row lengths do not read is solved again from those row lengths, and sector
//!   7 is accepted only when its row lengths agree (a fallback search is accepted only when every
//!   row on the page chains to 0xFFC).
//!
//! Pages that cannot be keyed (checkpoint copies, other page formats) are listed, never guessed.

use std::collections::{BTreeMap, HashMap};

use super::*;
use crate::{Error, Result};

/// Most pages a file may hold (4 GiB).
pub const MAX_PAGES: usize = 1 << 20;
const TRAILER_KIND: usize = 0xFF2;
const GROUP: usize = 32;
/// Zero bytes (of 512) a sector of an empty page decodes to.
const EMPTY_ZEROS: u16 = 510;

/// The keys of one page found from the page alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageKey {
    /// Sector 0: rotation, step and the page base `B`.
    pub s0: SectorKey,
    /// Keystream step of each sector (sector 0's is `s0.step`).
    pub steps: [u8; 8],
    /// Zero bytes each sector decodes to under its step.
    pub zeros: [u16; 8],
}

/// A decoded file: the logical bytes of every page whose rows read, by page number, and the
/// row pages that did not decode.
#[derive(Debug, Default)]
pub struct Store {
    /// Logical page bytes 0..0xFFC by page number.
    pub pages: BTreeMap<u32, Box<[u8; ROWS_END]>>,
    /// Row pages with no key or no sector-7 solve.
    pub unresolved: Vec<u32>,
    /// Sectors 0..=6 of the unresolved pages that have a key but no sector-7 solve: the rows
    /// lying wholly in them still read (see [`low_rows`]).
    pub partial: BTreeMap<u32, Box<[u8; LOW_END]>>,
}

fn sector(page: &[u8], s: usize) -> &[u8] {
    &page[s * SECTOR..if s < 7 { (s + 1) * SECTOR } else { S7_END }]
}

fn zeros(stored: &[u8], base: u8, step: u8) -> u16 {
    stored.iter().enumerate().filter(|&(i, &b)| b.wrapping_sub(base).wrapping_sub((i as u8).wrapping_mul(step)) == 0).count() as u16
}

/// The odd step leaving the most zero bytes under `base` (the first on a tie) and that count.
fn best_step(stored: &[u8], base: u8) -> (u8, u16) {
    (1..=255u8).step_by(2).map(|st| (st, zeros(stored, base, st))).fold((1, 0), |a, b| if b.1 > a.1 { b } else { a })
}

/// The keys of `page` from its number: every sector-0 key the number gives, each with the
/// zero-maximising steps of the other sectors; the key with the most zero bytes over the page,
/// `None` when no key or a tie.
pub fn page_key(page: &[u8], page_no: u32) -> Option<PageKey> {
    best_key(sector0_keys(page, page_no), page)
}

/// The keys of an empty page (its header is not a row page's, so sector 0 is keyed by the page
/// number alone): as [`page_key`], `Some` only when sectors 1..=6 decode to zeros.
fn empty_page_key(page: &[u8], page_no: u32) -> Option<PageKey> {
    best_key(sector0_anchors(page, page_no), page).filter(|k| k.zeros[1..7].iter().all(|&z| z >= EMPTY_ZEROS))
}

fn best_key(s0_keys: Vec<SectorKey>, page: &[u8]) -> Option<PageKey> {
    let mut best: Option<(u32, PageKey)> = None;
    let mut tie = false;
    for s0 in s0_keys {
        let mut steps = [s0.step; 8];
        let mut z = [zeros(sector(page, 0), s0.base, s0.step); 8];
        for s in 1..8 {
            (steps[s], z[s]) = best_step(sector(page, s), s0.base.wrapping_add(s as u8));
        }
        let score: u32 = z.iter().map(|&x| u32::from(x)).sum();
        match best {
            Some((b, _)) if b > score => {}
            Some((b, _)) if b == score => tie = true,
            _ => {
                best = Some((score, PageKey { s0, steps, zeros: z }));
                tie = false;
            }
        }
    }
    best.filter(|_| !tie).map(|(_, k)| k)
}

fn low_keys(k: &PageKey, q: u8) -> [SectorKey; 7] {
    std::array::from_fn(|s| match s {
        0 => k.s0,
        _ => SectorKey { rot: sector_rot(k.s0.rot, s, q), step: k.steps[s], base: k.s0.base.wrapping_add(s as u8) },
    })
}

fn r7_of(r0: u16, q: u8) -> u16 {
    let r6 = sector_rot(r0, 6, q);
    if q == 0 { r6 } else { (r6 + SECTOR as u16 - 2) % SECTOR as u16 }
}

fn closes(l: &[u8], starts: &[usize], limit: usize) -> bool {
    row_chain(l, starts, limit).iter().all(|&(_, ok)| ok)
}

/// The known logical bytes of sector 7 (offsets inside it) from the row lengths.
fn known7(starts: &[usize]) -> Vec<(usize, u8)> {
    let mut out = Vec::new();
    for (i, &x) in starts.iter().enumerate() {
        let len = starts.get(i + 1).copied().unwrap_or(ROWS_END) - x;
        for (k, v) in [(0, len as u8), (1, (len >> 8) as u8)] {
            if (LOW_END..S7_END).contains(&(x + k)) {
                out.push((x + k - LOW_END, v));
            }
        }
    }
    out
}

/// The correction row an empty page carries, filed under its sector-7 rotation: the unique odd
/// `d` under which (stored - keystream) / d stays within 0..=16. `None` unless the page is empty
/// (sectors 1..=6 decode to zeros), its number reads once in sector 0, and the pairing is known
/// from its steps.
fn learn_row(page: &[u8], page_no: u32, k: &PageKey) -> Option<(u16, [u8; S7])> {
    if k.zeros[1..7].iter().any(|&z| z < EMPTY_ZEROS) {
        return None;
    }
    let s0: Vec<u8> = sector(page, 0).iter().enumerate().map(|(i, b)| b.wrapping_sub(k.s0.base).wrapping_sub((i as u8).wrapping_mul(k.s0.step))).collect();
    let pat = page_no.to_le_bytes();
    if (0..SECTOR).filter(|&i| (0..4).all(|j| s0[(i + j) % SECTOR] == pat[j])).count() != 1 {
        return None;
    }
    let q = pairing(&k.steps)?;
    let r7 = r7_of(k.s0.rot, q);
    let b7 = k.s0.base.wrapping_add(7);
    let steps: Vec<u8> = if q == 0 { vec![k.steps[6]] } else { (1..=255).step_by(2).collect() };
    let mut found = None;
    for st in steps {
        let res: Vec<u8> = sector(page, 7).iter().enumerate().map(|(i, b)| b.wrapping_sub(b7).wrapping_sub((i as u8).wrapping_mul(st))).collect();
        for d in (1..=255u8).step_by(2) {
            let inv = inverse(d);
            if res.iter().all(|&r| r.wrapping_mul(inv) <= 16) {
                if found.is_some() {
                    return None;
                }
                found = Some(std::array::from_fn(|i| res[i].wrapping_mul(inv)));
            }
        }
    }
    found.map(|c| (r7, c))
}

fn inverse(d: u8) -> u8 {
    (1..=255u8).step_by(2).find(|&x| d.wrapping_mul(x) == 1).unwrap_or(1)
}

/// Correction rows by sector-7 rotation, most often seen first. A row that differs from the
/// rotation's main row in more than 100 bytes is also filed under the rotation + 256 (pages whose
/// small rotation flipped); rotations never learned directly borrow the rows of rotation + 256.
fn correction_table(learned: Vec<(u16, [u8; S7])>) -> HashMap<u16, Vec<[u8; S7]>> {
    let mut counts: HashMap<u16, Vec<([u8; S7], usize)>> = HashMap::new();
    for (r, c) in learned {
        let v = counts.entry(r).or_default();
        match v.iter_mut().find(|(x, _)| *x == c) {
            Some(e) => e.1 += 1,
            None => v.push((c, 1)),
        }
    }
    let mut keys: Vec<u16> = counts.keys().copied().collect();
    keys.sort_unstable();
    let mut table: HashMap<u16, Vec<[u8; S7]>> = HashMap::new();
    for r in keys {
        let mut v = counts.remove(&r).unwrap_or_default();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        let main = v[0].0;
        for (c, _) in &v {
            if c.iter().zip(main.iter()).filter(|(a, b)| a != b).count() > 100 {
                table.entry((r + 256) % SECTOR as u16).or_default().push(*c);
            }
            table.entry(r).or_default().push(*c);
        }
    }
    // Rotation 512 - r carries 16 minus the row of rotation r (byte 0 stays 0). An all-zero row
    // fits every `d`, so a rotation whose row is (nearly) zero is never learned from its pages.
    let direct: Vec<u16> = table.keys().copied().collect();
    for r in direct {
        let m = (SECTOR as u16 - r) % SECTOR as u16;
        if !table.contains_key(&m) {
            let rows = table[&r].iter().map(|c| std::array::from_fn(|i| if i == 0 { c[0] } else { 16 - c[i] })).collect();
            table.insert(m, rows);
        }
    }
    let learned: Vec<u16> = table.keys().copied().collect();
    for r in learned {
        let flip = (r + 256) % SECTOR as u16;
        if !table.contains_key(&flip) {
            let rows = table[&r].clone();
            table.insert(flip, rows);
        }
    }
    table
}

/// Solve sector 7 under one (rotation, base, row) over the given steps and every odd `d`: the
/// candidates matching every known byte, each with its plausibility.
fn s7_candidates(stored: &[u8], r7: u16, b7: u8, c: &[u8; S7], steps: &[u8], known: &[(usize, u8)], mut each: impl FnMut(i64, [u8; S7])) {
    let Some(map) = sector7_map(r7) else { return };
    for &st in steps {
        for d in (1..=255u8).step_by(2) {
            let at = |x: usize| {
                let i = usize::from(map[x]);
                stored[i].wrapping_sub(b7).wrapping_sub((i as u8).wrapping_mul(st)).wrapping_sub(d.wrapping_mul(c[i]))
            };
            if known.iter().all(|&(x, v)| at(x) == v) {
                let lg: [u8; S7] = std::array::from_fn(at);
                each(plausibility(&lg), lg);
            }
        }
    }
}

/// Re-solve each low sector 1..=6 whose row lengths do not read (at least three known bytes),
/// taking the solve whose rotation is nearest the predicted one.
fn repair_low(page: &[u8], l: &mut [u8; LOW_END], starts: &[usize], r0: u16, q: u8) {
    for s in 1..7 {
        let known = known_from_rows(starts, s);
        let a = s * SECTOR;
        if known.len() < 3 || known.iter().all(|&(j, v)| l[a + j] == v) {
            continue;
        }
        let pred = i32::from(sector_rot(r0, s, q));
        let dist = |k: &SectorKey| {
            let d = (i32::from(k.rot) - pred).rem_euclid(SECTOR as i32);
            d.min(SECTOR as i32 - d)
        };
        if let Some(sec) = solve_sector(sector(page, s), &known).into_iter().min_by_key(dist).and_then(|k| decode_sector(sector(page, s), k)) {
            l[a..a + SECTOR].copy_from_slice(&sec);
        }
    }
}

/// Sector 7 by the wider search: rotations from the repaired sector 6 and around the predicted
/// one (and its +256 flip), every correction row filed under them, bases from sector 6 + 1 and
/// `B + 6..=8`, every step; the most plausible solve whose page chains to 0xFFC.
fn solve7_wide(page: &[u8], low: &[u8; LOW_END], starts: &[usize], k: &PageKey, q: u8, table: &HashMap<u16, Vec<[u8; S7]>>) -> Option<[u8; ROWS_END]> {
    let known = known7(starts);
    if known.is_empty() {
        return None;
    }
    let r6 = sector_rot(k.s0.rot, 6, q);
    let r7 = r7_of(k.s0.rot, q);
    let mut rots = Vec::new();
    let mut bases = Vec::new();
    let k6 = known_from_rows(starts, 6);
    if k6.len() >= 4 {
        for s6 in solve_sector(sector(page, 6), &k6) {
            rots.push(if q == 0 { s6.rot } else { (s6.rot + SECTOR as u16 - 2) % SECTOR as u16 });
            bases.push(s6.base.wrapping_add(1));
        }
    }
    for base_r in [r6, (r6 + SECTOR as u16 - 2) % SECTOR as u16] {
        for dr in [0i32, -2, 2, -4, 4, 256] {
            rots.push((i32::from(base_r) + dr).rem_euclid(SECTOR as i32) as u16);
        }
    }
    bases.extend([7u8, 6, 8].map(|o| k.s0.base.wrapping_add(o)));
    dedup(&mut rots);
    dedup(&mut bases);
    let all_steps: Vec<u8> = (0..=255).collect();
    let mut best: Option<(i64, [u8; ROWS_END])> = None;
    for &rr in &rots {
        let Some(rows) = table.get(&rr) else { continue };
        let bonus = if rr == r7 { 420 } else { 400 };
        for c in rows {
            for &b7 in &bases {
                s7_candidates(sector(page, 7), rr, b7, c, &all_steps, &known, |sc, lg| {
                    if best.as_ref().is_none_or(|b| sc + bonus > b.0) {
                        let l = assemble(low, &lg);
                        if closes(&l, starts, ROWS_END) {
                            best = Some((sc + bonus, l));
                        }
                    }
                });
            }
        }
    }
    best.map(|b| b.1)
}

fn dedup<T: PartialEq + Copy>(v: &mut Vec<T>) {
    let mut out: Vec<T> = Vec::with_capacity(v.len());
    for &x in v.iter() {
        if !out.contains(&x) {
            out.push(x);
        }
    }
    *v = out;
}

/// Decode every row page of `file` (a company file or the database a backup unpacks to).
///
/// # Errors
/// A file that is not a whole number of pages, or holds more than [`MAX_PAGES`], is refused.
pub fn decode_file(file: &[u8]) -> Result<Store> {
    if file.len() % PAGE != 0 || file.len() / PAGE > MAX_PAGES {
        return Err(Error::Store { page_number: None, source: format!("{} bytes is not a page store of at most {MAX_PAGES} pages of {PAGE} bytes", file.len()).into() });
    }
    let page = |p: usize| &file[p * PAGE..(p + 1) * PAGE];
    let row_pages: Vec<usize> = (0..file.len() / PAGE).filter(|&p| matches!(page(p)[TRAILER_KIND], b'E' | b'e')).collect();
    let mut store = Store::default();
    let mut keyed: Vec<(usize, PageKey)> = Vec::new();
    for &p in &row_pages {
        match page_key(page(p), p as u32) {
            Some(k) => keyed.push((p, k)),
            None => store.unresolved.push(p as u32),
        }
    }
    // Pairing phase for pages whose steps do not say: the phase difference most pages of the
    // same 32-page group show between their base and rotation.
    let mut votes: HashMap<usize, HashMap<u8, usize>> = HashMap::new();
    for (p, k) in &keyed {
        if let Some(q) = pairing(&k.steps) {
            let a = 2 * ((511 - k.s0.rot as i32) / 2) + i32::from(q);
            let d = (a - i32::from(k.s0.base)).rem_euclid(256) as u8;
            *votes.entry(p / GROUP).or_default().entry(d).or_default() += 1;
        }
    }
    let group_d: HashMap<usize, u8> = votes.into_iter().map(|(g, v)| (g, v.into_iter().max_by_key(|&(d, n)| (n, std::cmp::Reverse(d))).map_or(0, |x| x.0))).collect();
    let phase = |p: usize, k: &PageKey| pairing(&k.steps).or_else(|| group_d.get(&(p / GROUP)).map(|d| k.s0.base.wrapping_add(*d) & 1)).unwrap_or(0);
    // Empty pages carry no row-page trailer, so the correction rows are learned over every page.
    let table = correction_table((0..file.len() / PAGE).filter_map(|p| empty_page_key(page(p), p as u32).and_then(|k| learn_row(page(p), p as u32, &k))).collect());
    for (p, k) in &keyed {
        let (pg, q) = (page(*p), phase(*p, k));
        match decode_page(pg, k, q, &table) {
            Ok(l) => {
                store.pages.insert(*p as u32, Box::new(l));
            }
            Err(low) => {
                store.unresolved.push(*p as u32);
                if let Some(low) = low {
                    store.partial.insert(*p as u32, Box::new(low));
                }
            }
        }
    }
    store.unresolved.sort_unstable();
    Ok(store)
}

/// One keyed page: low sectors by the rotation rule; sector 7 under the predicted rotation, its
/// main correction row and base `B + 7`, the most plausible solve matching the row lengths. When
/// that page does not chain to 0xFFC, the low sectors are repaired from row lengths and the wider
/// search is tried; its solve replaces the first only when the whole page chains. With no
/// sector-7 solve, the (repaired) low sectors when their slot directory reads.
fn decode_page(pg: &[u8], k: &PageKey, q: u8, table: &HashMap<u16, Vec<[u8; S7]>>) -> std::result::Result<[u8; ROWS_END], Option<[u8; LOW_END]>> {
    let mut low = decode_low(pg, &low_keys(k, q)).ok_or(None)?;
    let starts = row_starts(&low).ok_or(None)?;
    let r7 = r7_of(k.s0.rot, q);
    let mut first = None;
    if let Some(c) = table.get(&r7).and_then(|v| v.first()) {
        let steps: Vec<u8> = if q == 0 { vec![k.steps[6]] } else { (1..=255).step_by(2).collect() };
        let mut best: Option<(i64, [u8; S7])> = None;
        s7_candidates(sector(pg, 7), r7, k.s0.base.wrapping_add(7), c, &steps, &known7(&starts), |sc, lg| {
            if best.as_ref().is_none_or(|b| sc > b.0) {
                best = Some((sc, lg));
            }
        });
        first = best.map(|(_, lg)| assemble(&low, &lg));
    }
    if let Some(l) = first.filter(|l| closes(l, &starts, ROWS_END)) {
        return Ok(l);
    }
    repair_low(pg, &mut low, &starts, k.s0.rot, q);
    solve7_wide(pg, &low, &starts, k, q, table).or(first).ok_or(Some(low))
}

/// The rows of the low sectors `low` of a page with no sector 7 that end before sector 7 and
/// whose stored length is the gap to the next row, with offsets.
pub fn low_rows(low: &[u8; LOW_END]) -> Vec<(usize, &[u8])> {
    let Some(starts) = row_starts(low) else { return Vec::new() };
    row_chain(low, &starts, LOW_END)
        .into_iter()
        .zip(starts.iter().skip(1).copied().chain([ROWS_END]))
        .filter(|&((s, ok), next)| ok && next <= LOW_END && next - s >= 3)
        .map(|((s, _), next)| (s, &low[s..next]))
        .collect()
}

#[cfg(test)]
mod tests;
