//! Synthetic pages: an encoder writes invented rows under chosen keys, and the page layer must
//! read back exactly what was written.

use super::*;

const PAGE_NO: u32 = 0x0000_0BAD;

fn logical_page() -> [u8; ROWS_END] {
    numbered_page(PAGE_NO, 12)
}

/// A logical page: header (page number, marker, kind 1, owner 7), a slot directory and `rows`
/// rows of invented text 320 bytes apart, each row starting with its length.
pub(super) fn numbered_page(page_no: u32, rows: usize) -> [u8; ROWS_END] {
    let mut l = [0u8; ROWS_END];
    l[..4].copy_from_slice(&page_no.to_le_bytes());
    l[6..16].copy_from_slice(b"page-tail!");
    l[16] = 4;
    l[17] = 1;
    l[18..20].copy_from_slice(&[0x12, 0x34]);
    l[24..28].copy_from_slice(&7u32.to_le_bytes());
    let starts: Vec<usize> = (0..rows).map(|k| 200 + k * 320).collect();
    l[22..24].copy_from_slice(&(starts.len() as u16).to_le_bytes());
    for (i, &s) in starts.iter().enumerate() {
        l[SLOTS + 2 * i..SLOTS + 2 * i + 2].copy_from_slice(&((s - SLOTS) as u16).to_le_bytes());
        let len = starts.get(i + 1).copied().unwrap_or(ROWS_END) - s;
        l[s..s + 2].copy_from_slice(&(len as u16).to_le_bytes());
        let text = format!("Invented Supplies {i:03} Ltd, 1 Nowhere Row");
        l[s + 4..s + 4 + text.len()].copy_from_slice(text.as_bytes());
    }
    let (low, high) = l.split_at_mut(S7_END);
    high[..2].copy_from_slice(&low[18..20]);
    high[2..].copy_from_slice(&low[6..16]);
    l
}

fn encode_sector(logical: &[u8], key: SectorKey) -> Vec<u8> {
    (0..SECTOR)
        .map(|i| {
            let j = (i + SECTOR - usize::from(key.rot)) % SECTOR;
            logical[j].wrapping_add(key.base).wrapping_add((i as u8).wrapping_mul(key.step))
        })
        .collect()
}

pub(super) fn correction() -> [u8; S7] {
    std::array::from_fn(|i| ((i * 7 + 3) % 17) as u8)
}

pub(super) struct Keys {
    pub(super) base: u8,
    pub(super) steps: [u8; 8],
    pub(super) r0: u16,
    pub(super) q: u8,
    pub(super) d: u8,
}

const KEYS: Keys = Keys { base: 0x5C, steps: [11, 11, 37, 37, 90, 90, 141, 141], r0: 301, q: 0, d: 73 };

fn low_keys(k: &Keys) -> [SectorKey; 7] {
    std::array::from_fn(|s| SectorKey {
        rot: sector_rot(k.r0, s, k.q),
        step: k.steps[s],
        base: k.base.wrapping_add(s as u8),
    })
}

fn r7(k: &Keys) -> u16 {
    let r6 = sector_rot(k.r0, 6, k.q);
    if k.q == 0 { r6 } else { (r6 + SECTOR as u16 - 2) % SECTOR as u16 }
}

/// The stored page for logical page `l` under `k`, marked as a row page in its trailer.
pub(super) fn encode_page(l: &[u8; ROWS_END], k: &Keys) -> Vec<u8> {
    encode_page_with(l, k, &correction())
}

/// As [`encode_page`], with sector 7 under correction row `c`.
pub(super) fn encode_page_with(l: &[u8; ROWS_END], k: &Keys, c: &[u8; S7]) -> Vec<u8> {
    let mut page = Vec::with_capacity(PAGE);
    for (s, key) in low_keys(k).iter().enumerate() {
        page.extend(encode_sector(&l[s * SECTOR..(s + 1) * SECTOR], *key));
    }
    let map = sector7_map(r7(k)).unwrap();
    let mut dec = [0u8; S7];
    for (x, &i) in map.iter().enumerate() {
        dec[usize::from(i)] = l[LOW_END + x];
    }
    let base7 = k.base.wrapping_add(7);
    page.extend((0..S7).map(|i| {
        dec[i].wrapping_add(base7).wrapping_add((i as u8).wrapping_mul(k.steps[7])).wrapping_add(k.d.wrapping_mul(c[i]))
    }));
    page.extend(std::iter::repeat_n(0xA5, PAGE - S7_END));
    page[0xFF2] = b'E';
    page
}

#[test]
fn page_decodes_to_what_was_written() {
    let l = logical_page();
    let page = encode_page(&l, &KEYS);
    let low = decode_low(&page, &low_keys(&KEYS)).unwrap();
    let s7 = decode_sector7(&page[LOW_END..S7_END], r7(&KEYS), KEYS.base.wrapping_add(7), KEYS.steps[7], KEYS.d, &correction()).unwrap();
    assert_eq!(assemble(&low, &s7), l);
    let starts = row_starts(&low).unwrap();
    assert!(row_chain(&l, &starts, ROWS_END).iter().all(|&(_, ok)| ok));
}

#[test]
fn sector0_key_found_from_page_number() {
    let page = encode_page(&logical_page(), &KEYS);
    let want = low_keys(&KEYS)[0];
    assert!(sector0_keys(&page, PAGE_NO).contains(&want));
    assert_eq!(pairing(&KEYS.steps), Some(0));
    assert_eq!(pairing(&[1, 2, 2, 3, 3, 4, 4, 5]), Some(1));
}

#[test]
fn unknown_sector_solved_from_row_lengths() {
    let l = logical_page();
    let page = encode_page(&l, &KEYS);
    let starts = row_starts(&l).unwrap();
    for s in 1..7 {
        let known = known_from_rows(&starts, s);
        assert!(known.len() >= 2, "sector {s}");
        let want = low_keys(&KEYS)[s];
        let found = solve_sector(&page[s * SECTOR..(s + 1) * SECTOR], &known);
        assert!(found.contains(&want), "sector {s}");
    }
}

#[test]
fn sector7_map_is_a_permutation_for_every_rotation() {
    for r in 0..SECTOR as u16 {
        let mut seen = [false; S7];
        for &i in sector7_map(r).unwrap().iter() {
            assert!(!std::mem::replace(&mut seen[usize::from(i)], true), "rotation {r}");
        }
    }
    assert_eq!(sector7_map(0).unwrap()[..3], [0, 1, 2]);
}

#[test]
fn sector7_map_past_the_stored_bytes_moves_back_by_the_rotation() {
    // Rotation 501: logical bytes 0..6 fall on unstored places 501..507 and move back by the
    // rotation to 490..496; bytes 6..11 land past 496 again and move back once more to
    // 485..490; byte 11 onward sits at its rotated place from 0.
    let map = sector7_map(501).unwrap();
    assert_eq!(map[..12], [490, 491, 492, 493, 494, 495, 485, 486, 487, 488, 489, 0]);
    assert_eq!(map[495], 484);
    // Rotation 100: the 16 bytes whose places are unstored (396..412) move back by the rotation
    // to 84..100; the rest keep their rotated places.
    let map = sector7_map(100).unwrap();
    assert_eq!((map[395], map[396], map[411], map[412], map[0]), (495, 84, 99, 0, 100));
}

#[test]
fn sector7_map_moves_back_by_the_rotation_until_stored() {
    // Rotation 509: logical bytes 0..3 fall on 509..511 and move back by the rotation, 506..508,
    // 503..505 and on, until each lands among the stored places: 494, 495, then 496 (unstored)
    // moves once more to 493. Filling free places in order put them at 493, 494, 495.
    let map = sector7_map(509).unwrap();
    assert_eq!(map[..4], [494, 495, 493, 0]);
}

#[test]
fn hostile_pages_refused_bounded() {
    let page = encode_page(&logical_page(), &KEYS);
    assert!(sector0_keys(&page[..PAGE - 1], PAGE_NO).is_empty(), "truncated page");
    assert!(sector0_keys(&[0u8; PAGE], PAGE_NO).is_empty(), "no header anywhere");
    assert!(decode_low(&page[..PAGE / 2], &low_keys(&KEYS)).is_none());
    let bad_rot = SectorKey { rot: SECTOR as u16, ..low_keys(&KEYS)[0] };
    assert!(decode_sector(&page[..SECTOR], bad_rot).is_none(), "impossible rotation");
    assert!(sector7_map(SECTOR as u16).is_none());
    assert!(decode_sector7(&page[LOW_END..S7_END], 0, 0, 0, 2, &correction()).is_none(), "even multiplier");
    assert!(solve_sector(&page[..SECTOR], &[(0, 1)]).is_empty());
    assert!(solve_sector(&page[..SECTOR], &[(0, 1), (SECTOR, 2)]).is_empty(), "known byte past the sector");
    let mut huge = [0u8; LOW_END];
    huge[22..24].copy_from_slice(&1501u16.to_le_bytes());
    assert!(row_starts(&huge).is_none(), "slot count past the page");
    let mut past = [0u8; LOW_END];
    past[22] = 1;
    past[SLOTS..SLOTS + 2].copy_from_slice(&(ROWS_END as u16).to_le_bytes());
    assert!(row_starts(&past).is_none(), "row start past the rows");
}

#[test]
fn plausibility_scores_as_specified() {
    assert_eq!(plausibility(&[0, 0x30, b'A', 0x80, 1]), 2 + 3 + 1 - 1);
}
