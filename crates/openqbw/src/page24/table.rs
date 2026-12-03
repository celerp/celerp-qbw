//! Tables of a decoded Enterprise 23/24 company file, read by the file's own column catalog.
//!
//! - Every row page names its owning table at offset 24. Table 1 (`ISYSTAB`) holds a row per
//!   table: its id at row offset 4 and its name, length-prefixed, at 54. Table 2 (`ISYSTABCOL`)
//!   holds a row per column definition: table id, column id, domain, nullability, width, scale,
//!   object id and the name, length-prefixed, at 38.
//! - A column may be defined more than once (older copies stay in the file). The definition seen
//!   most often wins, then the one with the highest object id.
//! - A row is its length (`u16`), a flags byte (bit `0x40`: one extra byte follows), a null
//!   bitmap with one bit per nullable column, most significant bit first, then the values of the
//!   present columns in column-id order. A row written before columns were added to its table
//!   stops early, so the walk drops trailing columns (up to [`MAX_DROPPED`]) until it ends
//!   exactly at the row's end. A row no walk fits is undecodable.
//! - A row that moved to another page leaves a stub behind: flags bit `0x04` and 9 bytes in all,
//!   the new page (`u32`) and slot (`u16`) after the flags. The row is read on its new page; the
//!   stub is not a row, unless its slot holds no row of the table.
//! - Long text stored outside the row is an inline prefix, then a zero byte, the text's length
//!   (`u32`), its page (`u32`), two zero bytes and its slot (`u16`). The text sits there as a row
//!   of its own, which is not a row of the table.
//!
//! Binary values (present or null) and long text stored outside the row are walked over and left
//! out of the row.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use super::store::{decode_file, low_rows, Store};
use super::{u16_at, ROWS_END, SLOTS};
use crate::scan::{ReadOptions, Scan, Warning, WarningKind};
use crate::{Decimal, Error, Result};

/// Most trailing columns a row may lack.
pub const MAX_DROPPED: usize = 17;
const TABLES: u32 = 1;
const COLUMNS: u32 = 2;
const OWNER: usize = 24;
/// Flags bit of a stub left by a row that moved to another page.
const MOVED: u8 = 0x04;
/// Days from the file's day 0 (1600-02-29) to 1970-01-01.
const EPOCH_DAYS: i64 = 135_081;

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// One column definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Column {
    /// Column id: values are stored in this order.
    pub id: u32,
    /// Domain (storage type) code.
    pub domain: u16,
    /// Whether the column has a bit in the null bitmap.
    pub nullable: bool,
    /// Declared width.
    pub width: u32,
    /// Declared scale.
    pub scale: u16,
    /// Object id: higher is newer.
    pub object_id: u64,
    /// Column name.
    pub name: Arc<str>,
}

/// A typed value.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Value {
    /// Signed integer.
    Int(i64),
    /// Unsigned integer.
    UInt(u64),
    /// Floating point.
    Float(f64),
    /// Exact decimal.
    Decimal(Decimal),
    /// Calendar date as days since 1970-01-01.
    Date(i64),
    /// Date and time as minutes since 1970-01-01 00:00.
    Timestamp(i64),
    /// Text.
    Text(String),
}

/// One row: each column the row carries and its value (`None` for a null), in column order.
pub type Row = Vec<(Arc<str>, Option<Value>)>;

/// A row as stored, without the optional extra byte.
fn strip(r: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if r.len() > 3 && r[2] & 0x40 != 0 {
        let mut v = r[..3].to_vec();
        v.extend_from_slice(&r[4..]);
        v.into()
    } else {
        r.into()
    }
}

/// Where a moved row went: the page and slot a stub names.
fn moved_to(r: &[u8]) -> Option<(u32, usize)> {
    (r.len() == 9 && r[2] & MOVED != 0).then(|| (u32_at(r, 3), u16_at(r, 7)))
}

/// The rows of logical page `l` whose stored length is the gap to the next row, with offsets.
pub fn page_rows(l: &[u8; ROWS_END]) -> Vec<(usize, &[u8])> {
    let n = u16_at(l, 22).min((ROWS_END - SLOTS) / 2);
    let mut starts: Vec<usize> =
        (0..n).map(|i| u16_at(l, SLOTS + 2 * i)).filter(|&x| x != 0).map(|x| SLOTS + x).filter(|&x| x + 2 <= ROWS_END).collect();
    starts.sort_unstable();
    starts.dedup();
    let mut out = Vec::new();
    for (i, &s) in starts.iter().enumerate() {
        let next = starts.get(i + 1).copied().unwrap_or(ROWS_END);
        let len = u16_at(l, s);
        if len >= 3 && len == next - s {
            out.push((s, &l[s..next]));
        }
    }
    out
}

fn printable(b: &[u8]) -> Option<&str> {
    (!b.is_empty() && b.iter().all(|&c| (33..127).contains(&c))).then(|| std::str::from_utf8(b).ok()).flatten()
}

/// The tables a file names and the columns of each.
#[derive(Debug, Default)]
pub struct Catalog {
    /// Table id by name (the first row naming it).
    pub tables: BTreeMap<String, u32>,
    /// Columns of each table id, in id order.
    pub columns: HashMap<u32, Vec<Column>>,
}

impl Catalog {
    /// Read the catalog from the decoded pages of `store`.
    pub fn read(store: &Store) -> Self {
        let mut defs: HashMap<(u32, u32), HashMap<Column, usize>> = HashMap::new();
        let mut tables: BTreeMap<String, u32> = BTreeMap::new();
        let mut first: HashMap<u32, String> = HashMap::new();
        // Pages with no sector 7 still give the rows wholly in their low sectors.
        let decoded = store.pages.values().map(|l| (u32_at(&l[..], OWNER), page_rows(l)));
        let partial = store.partial.values().map(|l| (u32_at(&l[..], OWNER), low_rows(l)));
        for (owner, rows) in decoded.chain(partial) {
            if owner != TABLES && owner != COLUMNS {
                continue;
            }
            for (_, r) in rows {
                let r = strip(r);
                if owner == COLUMNS {
                    if r.len() < 40 || r[14] != 1 || !matches!(r[15], b'Y' | b'N') {
                        continue;
                    }
                    let Some(name) = r.get(39..39 + usize::from(r[38])).and_then(printable) else { continue };
                    let c = Column {
                        id: u32_at(&r, 8),
                        domain: u16_at(&r, 12) as u16,
                        nullable: r[15] == b'Y',
                        width: u32_at(&r, 16),
                        scale: u16_at(&r, 20) as u16,
                        object_id: u64::from_le_bytes(r[22..30].try_into().unwrap_or_default()),
                        name: name.into(),
                    };
                    *defs.entry((u32_at(&r, 4), c.id)).or_default().entry(c).or_default() += 1;
                } else if r.len() > 56 && r[54] != 0 {
                    if let Some(name) = r.get(55..55 + usize::from(r[54])).and_then(printable) {
                        first.entry(u32_at(&r, 4)).or_insert_with(|| name.to_owned());
                    }
                }
            }
        }
        for (id, name) in first {
            let e = tables.entry(name).or_insert(id);
            *e = (*e).min(id);
        }
        let mut columns: HashMap<u32, Vec<Column>> = HashMap::new();
        for ((t, _), d) in defs {
            if let Some((c, _)) = d.into_iter().max_by(|a, b| (a.1, a.0.object_id).cmp(&(b.1, b.0.object_id)).then_with(|| b.0.cmp(&a.0))) {
                columns.entry(t).or_default().push(c);
            }
        }
        for cs in columns.values_mut() {
            cs.sort_by_key(|c| c.id);
        }
        Self { tables, columns }
    }
}

/// Whether domain `dom` holds binary values, which rows leave out whether present or null.
fn binary(dom: u16) -> bool {
    matches!(dom, 11 | 12 | 28)
}

enum Read {
    Value(Value),
    Skip,
    /// Long text stored outside the row, at this page and slot.
    Outside(u32, usize),
}

/// One value of domain `dom` at `o`; the value and the offset after it, or `None` when the bytes
/// there are not a value of that domain.
fn value(dom: u16, width: u32, b: &[u8], o: usize) -> Option<(Read, usize)> {
    let take = |n: usize| b.get(o..o + n);
    let int = |n: usize, signed: bool| -> Option<(Read, usize)> {
        let s = take(n)?;
        let mut x = [0u8; 8];
        x[..n].copy_from_slice(s);
        let u = u64::from_le_bytes(x);
        let v = if signed {
            let sh = 64 - 8 * n as u32;
            Value::Int(((u << sh) as i64) >> sh)
        } else {
            Value::UInt(u)
        };
        Some((Read::Value(v), o + n))
    };
    let minutes = |n: usize| -> Option<(i64, usize)> { Some((i64::from(u32_at(take(n)?, 0)), o + n)) };
    match dom {
        1 => int(2, true),
        22 => int(2, false),
        2 => int(4, true),
        19 | 21 => int(4, false),
        20 => int(8, true),
        23 => int(8, false),
        24 => int(1, false),
        4 => Some((Read::Value(Value::Float(f64::from(f32::from_le_bytes(take(4)?.try_into().ok()?)))), o + 4)),
        5 => Some((Read::Value(Value::Float(f64::from_le_bytes(take(8)?.try_into().ok()?))), o + 8)),
        6 => {
            let (m, end) = minutes(4)?;
            (m < 1_000_000_000).then(|| (Read::Value(Value::Date(m / 1440 - EPOCH_DAYS)), end))
        }
        13 | 14 => {
            let (m, _) = minutes(8)?;
            Some((Read::Value(Value::Timestamp(m - EPOCH_DAYS * 1440)), o + 8))
        }
        3 | 27 => {
            let (k, c) = (usize::from(*b.get(o)?), *b.get(o + 1)?);
            let digits = b.get(o + 2..o + 2 + k)?;
            if k > 19 || digits.iter().any(|&d| d > 99) {
                return None;
            }
            let coef = digits.iter().rev().fold(0i128, |a, &d| a * 100 + i128::from(d));
            if coef == 0 {
                // Zero is stored with no digits and any sign and exponent byte.
                return Some((Read::Value(Value::Decimal(Decimal::new(0, 0))), o + 2 + k));
            }
            let e = i32::from(c & 0x7f) - 64;
            let (mantissa, scale) = if e >= 0 {
                (coef.checked_mul(100i128.checked_pow(e as u32)?)?, 0)
            } else {
                (coef, (-2 * e) as u32)
            };
            if scale > 38 {
                return None;
            }
            let v = Decimal::new(if c & 0x80 != 0 { -mantissa } else { mantissa }, scale);
            Some((Read::Value(Value::Decimal(v)), o + 2 + k))
        }
        7..=12 | 28 => {
            let f = *b.get(o)?;
            let (bytes, end) = if width <= 255 || f < 0x80 {
                (b.get(o + 1..o + 1 + usize::from(f))?, o + 1 + usize::from(f))
            } else if f == 0xff {
                let n = usize::from(*b.get(o + 1)?) << 8 | usize::from(*b.get(o + 2)?);
                (b.get(o + 3..o + 3 + n)?, o + 3 + n)
            } else {
                // Long text stored outside the row: an inline prefix, then its length and a
                // reference, 13 bytes in all.
                let end = o + 1 + usize::from(f & 0x7f) + 13;
                let at = b.get(o..end)?;
                return Some((Read::Outside(u32_at(at, at.len() - 8), u16_at(at, at.len() - 2)), end));
            };
            if binary(dom) {
                Some((Read::Skip, end))
            } else {
                Some((Read::Value(Value::Text(bytes.iter().map(|&x| char::from(x)).collect())), end))
            }
        }
        _ => None,
    }
}

/// The values of row `r` under `cols`, dropping trailing columns until the walk ends exactly at
/// the row's end; `None` when no walk fits.
pub fn walk(r: &[u8], cols: &[Column]) -> Option<Row> {
    walk_outside(r, cols).map(|(row, _)| row)
}

/// As [`walk`], with the page and slot of each long text the row stores outside itself.
fn walk_outside(r: &[u8], cols: &[Column]) -> Option<(Row, Vec<(u32, usize)>)> {
    let r = strip(r);
    'drop: for drop in 0..=MAX_DROPPED.min(cols.len()) {
        let cs = &cols[..cols.len() - drop];
        let nullable = cs.iter().filter(|c| c.nullable).count();
        let bitmap = r.get(3..3 + nullable.div_ceil(8))?;
        let mut o = 3 + bitmap.len();
        let mut k = 0;
        let mut out = Row::with_capacity(cs.len());
        let mut outside = Vec::new();
        for c in cs {
            if c.nullable {
                let present = bitmap[k / 8] >> (7 - k % 8) & 1 == 1;
                k += 1;
                if !present {
                    if !binary(c.domain) {
                        out.push((c.name.clone(), None));
                    }
                    continue;
                }
            }
            match value(c.domain, c.width, &r, o) {
                Some((v, end)) if end <= r.len() => {
                    o = end;
                    match v {
                        Read::Value(v) => out.push((c.name.clone(), Some(v))),
                        Read::Outside(page, slot) => outside.push((page, slot)),
                        Read::Skip => {}
                    }
                }
                _ => continue 'drop,
            }
        }
        if o == r.len() {
            return Some((out, outside));
        }
    }
    None
}

/// Where a read of one table's rows has got to (see [`Book::rows`]).
#[derive(Debug)]
pub struct TableRows {
    table: String,
    id: u32,
    /// Row pages of the table still to read, the next one last.
    pages: Vec<u32>,
    /// Long text other rows of the table point to: not rows of the table.
    texts: HashSet<(u32, usize)>,
    options: ReadOptions,
    scan: Scan<Row>,
}

impl TableRows {
    /// Rows skipped so far under [`crate::Leniency::RECORDS`], each with the error that would
    /// have been returned. Always empty in strict mode.
    pub fn rejected(&self) -> &[Error] {
        &self.scan.rejected
    }

    /// Conditions that apply to the whole read, in both modes.
    pub fn warnings(&self) -> &[Warning] {
        &self.scan.warnings
    }
}

/// A decoded Enterprise 23/24 company file and its catalog.
#[derive(Debug)]
pub struct Book {
    store: Store,
    catalog: Catalog,
}

impl Book {
    /// Decode a company file (a QBB backup is unpacked first, up to
    /// [`ReadOptions::max_backup_bytes`]) and read its catalog.
    ///
    /// # Errors
    /// [`Error::Io`] when the file cannot be read, [`Error::Backup`] when a backup cannot be
    /// unpacked, and [`Error::Store`] when it is not a page store.
    pub fn open(path: impl AsRef<Path>, options: &ReadOptions) -> Result<Self> {
        let path = path.as_ref();
        let mut file = std::fs::File::open(path)?;
        let bytes = if crate::qbb::has_signature(&mut file)? {
            crate::qbb::company_bytes(file, options.max_backup_bytes)?
        } else {
            std::fs::read(path)?
        };
        Self::from_bytes(&bytes)
    }

    /// As [`Book::open`], over the bytes of a company file already in memory.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let store = decode_file(bytes)?;
        let catalog = Catalog::read(&store);
        Ok(Self { store, catalog })
    }

    /// The decoded pages and the row pages that did not decode.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The tables and columns the file names.
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// The rows of `table`, in page order, read one row page at a time by [`Book::next_rows`]:
    /// a caller holds the rows of one page at a time, never the whole table, so it can stop
    /// part way through a table larger than it will hold.
    ///
    /// # Errors
    /// [`Error::UnknownTable`] when the catalog does not name it. In strict mode, a row page that
    /// did not decode ([`Error::Store`] with its page number; its owner is unknown, so it may
    /// hold rows of this table). Under [`crate::Leniency::RECORDS`] the pages are counted in a
    /// [`WarningKind::UndecodedRowPages`] warning instead.
    pub fn rows(&self, table: &str, options: &ReadOptions) -> Result<TableRows> {
        let id = *self.catalog.tables.get(table).ok_or_else(|| Error::UnknownTable { table: table.to_owned() })?;
        let mut scan = Scan::default();
        if let Some(&p) = self.store.unresolved.first() {
            if !options.skips_records() {
                return Err(Error::Store { page_number: Some(u64::from(p)), source: "row page did not decode; its rows cannot be read".into() });
            }
            scan.warnings.push(Warning::new(WarningKind::UndecodedRowPages { pages: self.store.unresolved.len() as u64 }));
        }
        // Long text a row keeps outside itself sits as a row of its own, possibly on an earlier
        // page: one walk over the table finds it before any row is returned, holding only where
        // each text sits.
        let cols = self.columns(id);
        let mut pages = Vec::new();
        let mut texts = HashSet::new();
        for (&p, l) in &self.store.pages {
            if u32_at(&l[..], OWNER) != id {
                continue;
            }
            pages.push(p);
            for (_, r) in page_rows(l) {
                if moved_to(r).is_none()
                    && let Some((_, outside)) = walk_outside(r, cols)
                {
                    texts.extend(outside.into_iter().filter_map(|(page, slot)| Some((page, self.row_at(id, page, slot)?))));
                }
            }
        }
        pages.reverse();
        Ok(TableRows { table: table.to_owned(), id, pages, texts, options: *options, scan })
    }

    /// The rows of the next row page of `rows` that holds any, or `None` once every page is read.
    ///
    /// # Errors
    /// In strict mode, a row no walk fits ([`Error::UndecodableRow`]). Under
    /// [`crate::Leniency::RECORDS`] it is listed in [`TableRows::rejected`] instead.
    pub fn next_rows(&self, rows: &mut TableRows) -> Result<Option<Vec<Row>>> {
        let cols = self.columns(rows.id);
        while let Some(p) = rows.pages.pop() {
            let Some(l) = self.store.pages.get(&p) else { continue };
            for (o, r) in page_rows(l) {
                if rows.texts.contains(&(p, o)) {
                    continue;
                }
                let row = match moved_to(r) {
                    Some((page, slot)) if self.row_at(rows.id, page, slot).is_some() => continue,
                    Some(_) => None,
                    None => walk_outside(r, cols).map(|(row, _)| row),
                };
                match row {
                    Some(row) => rows.scan.items.push(row),
                    None => rows.scan.reject(Error::UndecodableRow { table: rows.table.clone(), page_number: u64::from(p), page_offset: o }, &rows.options)?,
                }
            }
            if !rows.scan.items.is_empty() {
                return Ok(Some(std::mem::take(&mut rows.scan.items)));
            }
        }
        Ok(None)
    }

    fn columns(&self, id: u32) -> &[Column] {
        self.catalog.columns.get(&id).map_or(&[][..], Vec::as_slice)
    }

    /// The offset of the row in slot `slot` of page `page`, when that page decoded and holds rows
    /// of table `id`.
    fn row_at(&self, id: u32, page: u32, slot: usize) -> Option<usize> {
        let l = self.store.pages.get(&page).filter(|l| u32_at(&l[..], OWNER) == id)?;
        if slot >= u16_at(&l[..], 22).min((ROWS_END - SLOTS) / 2) {
            return None;
        }
        let at = SLOTS + u16_at(&l[..], SLOTS + 2 * slot);
        page_rows(l).iter().any(|&(o, _)| o == at).then_some(at)
    }
}

#[cfg(test)]
mod tests;
