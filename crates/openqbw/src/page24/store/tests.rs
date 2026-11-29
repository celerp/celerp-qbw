//! A synthetic company file: invented pages encoded under per-page keys the decoder is never
//! given. It must find every key from the file alone and read back exactly what was written.

use super::super::tests::{correction, encode_page, encode_page_with, numbered_page, Keys};
use super::*;

const Q0: [u8; 8] = [11, 11, 37, 37, 91, 91, 141, 141];
const Q1: [u8; 8] = [13, 29, 29, 51, 51, 77, 77, 101];

fn keys(base: u8, steps: [u8; 8], r0: u16, q: u8) -> Keys {
    Keys { base, steps, r0, q, d: 73 }
}

/// Page number, row count (0 = an empty page), keys. Both phases land sector 7 on rotation 295,
/// so the empty pages of either teach the correction row the row pages need.
fn plan() -> Vec<(u32, usize, Keys)> {
    vec![
        (1, 0, keys(0x10, Q0, 301, 0)),
        (2, 0, keys(0x31, Q0, 301, 0)),
        (3, 12, keys(0x52, Q0, 301, 0)),
        (4, 9, keys(0x73, Q0, 301, 0)),
        (5, 0, keys(0x94, Q1, 303, 1)),
        (6, 12, keys(0xB5, Q1, 303, 1)),
    ]
}

fn file_with(extra: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut file = vec![0u8; PAGE];
    for (pn, rows, k) in plan() {
        assert_eq!(file.len(), pn as usize * PAGE);
        file.extend(encode_page(&numbered_page(pn, rows), &k));
    }
    extra(&mut file);
    file
}

#[test]
fn file_decodes_without_a_key() {
    let store = decode_file(&file_with(|_| {})).unwrap();
    assert!(store.unresolved.is_empty(), "{:?}", store.unresolved);
    for (pn, rows, _) in plan() {
        let got = store.pages.get(&pn).unwrap_or_else(|| panic!("page {pn} missing"));
        assert_eq!(**got, numbered_page(pn, rows), "page {pn}");
    }
    assert!(!store.pages.contains_key(&0), "a page not marked as a row page is not decoded");
}

#[test]
fn checkpoint_copy_listed_not_guessed() {
    let store = decode_file(&file_with(|f| f.extend(encode_page(&numbered_page(3, 12), &keys(0x20, Q0, 301, 0))))).unwrap();
    assert_eq!(store.unresolved, vec![7]);
    assert!(!store.pages.contains_key(&7));
}

#[test]
fn sector_off_the_rotation_rule_repaired_from_row_lengths() {
    let k = keys(0x44, Q0, 301, 0);
    let l = numbered_page(7, 12);
    let mut page = encode_page(&l, &k);
    let odd = SectorKey { rot: sector_rot(k.r0, 1, k.q) + 2, step: k.steps[1], base: k.base.wrapping_add(1) };
    for i in 0..SECTOR {
        page[SECTOR + i] = l[SECTOR + (i + SECTOR - usize::from(odd.rot)) % SECTOR].wrapping_add(odd.base).wrapping_add((i as u8).wrapping_mul(odd.step));
    }
    let store = decode_file(&file_with(|f| f.extend(page))).unwrap();
    assert_eq!(**store.pages.get(&7).expect("page 7 decoded"), l);
}

#[test]
fn hostile_files_refused_bounded() {
    assert!(decode_file(&[0u8; PAGE + 1]).is_err(), "not a whole number of pages");
    let mut noise = file_with(|_| {});
    let mut x: u32 = 0x1234_5678;
    noise.extend((0..PAGE).map(|_| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    }));
    noise[7 * PAGE + 0xFF2] = b'E';
    let store = decode_file(&noise).unwrap();
    assert_eq!(store.unresolved, vec![7], "random bytes marked as a row page");
    assert!(page_key(&noise[..PAGE - 1], 0).is_none(), "short page");
}

#[test]
fn unlearned_rotation_borrows_the_row_256_away() {
    let l = numbered_page(7, 12);
    let page = encode_page(&l, &keys(0x66, Q0, 45, 0));
    let store = decode_file(&file_with(|f| f.extend(page))).unwrap();
    assert_eq!(**store.pages.get(&7).expect("page 7 decoded with the row learned at rotation 295"), l);
}

#[test]
fn unlearned_rotation_takes_the_mirror_of_its_complement() {
    let c = correction();
    let mirror: [u8; S7] = std::array::from_fn(|i| if i == 0 { c[0] } else { 16 - c[i] });
    let l = numbered_page(7, 12);
    let page = encode_page_with(&l, &keys(0x66, Q0, 223, 0), &mirror);
    let store = decode_file(&file_with(|f| f.extend(page))).unwrap();
    assert_eq!(**store.pages.get(&7).expect("page 7 decoded at rotation 217 with 16 minus the row learned at 295"), l);
}

/// An empty page as files hold them: its number and nothing else, so neither a row-page header
/// nor a row-page trailer.
fn bare_empty_page(pn: u32, k: &Keys) -> Vec<u8> {
    let mut l = [0u8; ROWS_END];
    l[..4].copy_from_slice(&pn.to_le_bytes());
    let mut page = encode_page(&l, k);
    page[TRAILER_KIND] = 0;
    page
}

#[test]
fn correction_rows_learned_from_bare_empty_pages() {
    let mut file = vec![0u8; PAGE];
    for (pn, rows, k) in plan() {
        file.extend(if rows == 0 { bare_empty_page(pn, &k) } else { encode_page(&numbered_page(pn, rows), &k) });
    }
    let store = decode_file(&file).unwrap();
    assert!(store.unresolved.is_empty(), "{:?}", store.unresolved);
    for (pn, rows, _) in plan().into_iter().filter(|p| p.1 > 0) {
        assert_eq!(**store.pages.get(&pn).unwrap_or_else(|| panic!("page {pn} missing")), numbered_page(pn, rows), "page {pn}");
    }
}
