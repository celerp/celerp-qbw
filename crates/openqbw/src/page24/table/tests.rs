//! Catalog and row walks over a synthetic company file: invented catalog and data rows packed
//! into pages, encoded under keys the decoder is never given, then read back by table name.

use super::super::tests::{encode_page, numbered_page, Keys};
use super::super::PAGE;
use super::*;
use crate::scan::Leniency;

const Q0: [u8; 8] = [11, 11, 37, 37, 91, 91, 141, 141];
const ACCOUNTS: &str = "abmc_account_user";
const LINES: &str = "abmc_general_journal_lineitem";
const ACCOUNTS_ID: u32 = 3023;
const LINES_ID: u32 = 3068;
/// 2024-03-31 as days since 1970-01-01.
const MARCH_31: i64 = 19_813;
/// 2024-01-02 09:30 as minutes since 1970-01-01 00:00.
const CREATED: i64 = (19_724 * 24 + 9) * 60 + 30;

fn keys(base: u8) -> Keys {
    Keys { base, steps: Q0, r0: 301, q: 0, d: 73 }
}

/// Logical page `page_no` owned by table `owner`, holding `rows` (each a whole row; its first
/// two bytes are overwritten with its length) packed so the last ends at the end of the rows.
fn row_page(page_no: u32, owner: u32, rows: &[Vec<u8>]) -> [u8; ROWS_END] {
    let mut l = [0u8; ROWS_END];
    l[..4].copy_from_slice(&page_no.to_le_bytes());
    l[16] = 4;
    l[17] = 1;
    l[22..24].copy_from_slice(&(rows.len() as u16).to_le_bytes());
    l[OWNER..OWNER + 4].copy_from_slice(&owner.to_le_bytes());
    let mut at = ROWS_END - rows.iter().map(Vec::len).sum::<usize>();
    for (i, r) in rows.iter().enumerate() {
        l[SLOTS + 2 * i..SLOTS + 2 * i + 2].copy_from_slice(&((at - SLOTS) as u16).to_le_bytes());
        l[at..at + r.len()].copy_from_slice(r);
        l[at..at + 2].copy_from_slice(&(r.len() as u16).to_le_bytes());
        at += r.len();
    }
    // The last 12 bytes repeat header bytes 18..20 and 6..16.
    let tail: [u8; 12] = l[ROWS_END - 12..].try_into().unwrap();
    l[18..20].copy_from_slice(&tail[..2]);
    l[6..16].copy_from_slice(&tail[2..]);
    l
}

fn table_row(id: u32, name: &str) -> Vec<u8> {
    let mut r = vec![0u8; 55];
    r[4..8].copy_from_slice(&id.to_le_bytes());
    r[54] = name.len() as u8;
    r.extend_from_slice(name.as_bytes());
    r
}

/// Table id, column id, domain, nullable, width, scale, object id, name.
type Def = (u32, u32, u16, bool, u32, u16, u64, &'static str);

fn column_row(&(table, id, domain, nullable, width, scale, object_id, name): &Def) -> Vec<u8> {
    let mut r = vec![0u8; 39];
    r[4..8].copy_from_slice(&table.to_le_bytes());
    r[8..12].copy_from_slice(&id.to_le_bytes());
    r[12..14].copy_from_slice(&domain.to_le_bytes());
    r[14] = 1;
    r[15] = if nullable { b'Y' } else { b'N' };
    r[16..20].copy_from_slice(&width.to_le_bytes());
    r[20..22].copy_from_slice(&scale.to_le_bytes());
    r[22..30].copy_from_slice(&object_id.to_le_bytes());
    r[38] = name.len() as u8;
    r.extend_from_slice(name.as_bytes());
    r
}

const DEFS: [Def; 16] = [
    (ACCOUNTS_ID, 1, 2, false, 4, 0, 9001, "account_id"),
    (ACCOUNTS_ID, 2, 13, false, 8, 0, 9002, "db_created_tms"),
    (ACCOUNTS_ID, 3, 9, true, 32, 0, 8000, "old_name"),
    (ACCOUNTS_ID, 3, 9, true, 32, 0, 9003, "name"),
    (ACCOUNTS_ID, 4, 24, false, 1, 0, 9004, "is_hidden_bool"),
    (ACCOUNTS_ID, 5, 9, true, 7, 0, 9005, "account_num"),
    (ACCOUNTS_ID, 6, 1, true, 2, 0, 9006, "account_type"),
    (ACCOUNTS_ID, 7, 3, true, 20, 5, 9007, "opening_balance_amt"),
    (ACCOUNTS_ID, 8, 11, true, 16, 0, 9008, "guid"),
    (LINES_ID, 1, 2, false, 4, 0, 9101, "target_id"),
    (LINES_ID, 2, 2, false, 4, 0, 9102, "transaction_id"),
    (LINES_ID, 3, 2, true, 4, 0, 9103, "account_id"),
    (LINES_ID, 4, 6, true, 4, 0, 9104, "transaction_date"),
    (LINES_ID, 9, 3, true, 20, 5, 9109, "amount_amt"),
    (LINES_ID, 20, 9, true, 4095, 0, 9120, "memo"),
    (LINES_ID, 21, 24, false, 1, 0, 9121, "is_cleared_bool"),
];

/// A stored NUMERIC: digit count, sign and exponent byte, base-100 digits least significant
/// first.
fn num(negative: bool, exponent: i8, digits: &[u8]) -> Vec<u8> {
    let mut v = vec![digits.len() as u8, (if negative { 0x80 } else { 0 }) | (64 + exponent) as u8];
    v.extend_from_slice(digits);
    v
}

fn text(s: &str) -> Vec<u8> {
    let mut v = vec![s.len() as u8];
    v.extend_from_slice(s.as_bytes());
    v
}

/// A data row: length placeholder, flags, the null bitmap (most significant bit first) and the
/// present values.
fn data_row(bits: &[bool], values: &[Vec<u8>]) -> Vec<u8> {
    let mut r = vec![0, 0, 0];
    let mut bitmap = vec![0u8; bits.len().div_ceil(8)];
    for (k, &b) in bits.iter().enumerate() {
        bitmap[k / 8] |= u8::from(b) << (7 - k % 8);
    }
    r.extend(bitmap);
    for v in values {
        r.extend_from_slice(v);
    }
    r
}

fn account(id: i32, name: &str, number: Option<&str>, kind: i16, balance: Vec<u8>) -> Vec<u8> {
    let stamp = (CREATED + EPOCH_DAYS * 1440) as u64;
    let guid = [vec![16u8], (0..16).map(|k| k * 7 + id as u8).collect()].concat();
    let mut values = vec![id.to_le_bytes().to_vec(), stamp.to_le_bytes().to_vec(), text(name), vec![0]];
    values.extend(number.map(text));
    // The second account has no guid: a null binary column is left out of the row too.
    let has_guid = id != 2;
    values.extend([kind.to_le_bytes().to_vec(), balance]);
    values.extend(has_guid.then_some(guid));
    data_row(&[true, number.is_some(), true, true, has_guid], &values)
}

fn accounts() -> Vec<Vec<u8>> {
    vec![
        account(1, "Checking", Some("1000"), 1, num(false, 0, &[0, 25])),
        account(2, "Sales", Some("4000"), 11, num(false, 0, &[])),
        account(3, "Rent", None, 13, num(true, -1, &[34, 12])),
    ]
}

/// A journal line; `cleared` is `None` for a line written before the table gained that column.
fn line(target: i32, txn: i32, account: i32, amount: Vec<u8>, memo: Option<&str>, cleared: Option<u8>) -> Vec<u8> {
    let minutes = ((MARCH_31 + EPOCH_DAYS) * 1440) as u32;
    let mut values = vec![target.to_le_bytes().to_vec(), txn.to_le_bytes().to_vec(), account.to_le_bytes().to_vec(), minutes.to_le_bytes().to_vec(), amount];
    values.extend(memo.map(text));
    values.extend(cleared.map(|c| vec![c]));
    data_row(&[true, true, true, memo.is_some()], &values)
}

fn lines() -> Vec<Vec<u8>> {
    vec![
        line(1, 1, 1, num(false, 0, &[0, 1]), None, None),
        line(2, 1, 2, num(true, 0, &[0, 1]), None, None),
        line(3, 2, 3, num(false, -1, &[50, 45]), None, None),
        line(4, 2, 1, num(true, -1, &[50, 45]), Some("March rent"), Some(1)),
    ]
}

/// The synthetic file: page 0 is not a row page, pages 1 and 2 are empty (they teach the
/// decoder the sector-7 correction row), then the table list, the column list, the accounts and
/// the journal lines.
fn file(accounts: Vec<Vec<u8>>, extra: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let names = vec![table_row(ACCOUNTS_ID, ACCOUNTS), table_row(LINES_ID, LINES)];
    let cols: Vec<Vec<u8>> = DEFS.iter().map(column_row).collect();
    let pages = [
        (numbered_page(1, 0), 0x10),
        (numbered_page(2, 0), 0x31),
        (row_page(3, TABLES, &names), 0x52),
        (row_page(4, COLUMNS, &cols), 0x73),
        (row_page(5, ACCOUNTS_ID, &accounts), 0x94),
        (row_page(6, LINES_ID, &lines()), 0xB5),
    ];
    let mut out = vec![0u8; PAGE];
    for (l, base) in pages {
        out.extend(encode_page(&l, &keys(base)));
    }
    extra(&mut out);
    out
}

/// One stored page of noise marked as a row page.
fn noise_page() -> Vec<u8> {
    let mut x: u32 = 0x1234_5678;
    let mut page: Vec<u8> = (0..PAGE)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
    page[0xFF2] = b'E';
    page
}

fn bad_accounts() -> Vec<Vec<u8>> {
    let mut rows = accounts();
    // The balance's last digit, just before the 17-byte guid, becomes 120 (base-100 digits stop
    // at 99).
    let digit = rows[2].len() - 18;
    rows[2][digit] = 120;
    rows
}

fn d(mantissa: i128, scale: u32) -> Option<Value> {
    Some(Value::Decimal(Decimal::new(mantissa, scale)))
}

fn t(s: &str) -> Option<Value> {
    Some(Value::Text(s.to_owned()))
}

fn row(cells: Vec<(&str, Option<Value>)>) -> Row {
    cells.into_iter().map(|(k, v)| (Arc::from(k), v)).collect()
}

fn account_rows() -> Vec<Row> {
    [(1, "Checking", t("1000"), 1, d(2500, 0)), (2, "Sales", t("4000"), 11, d(0, 0)), (3, "Rent", None, 13, d(-1234, 2))]
        .into_iter()
        .map(|(id, name, number, kind, balance)| {
            row(vec![
                ("account_id", Some(Value::Int(id))),
                ("db_created_tms", Some(Value::Timestamp(CREATED))),
                ("name", t(name)),
                ("is_hidden_bool", Some(Value::UInt(0))),
                ("account_num", number),
                ("account_type", Some(Value::Int(kind))),
                ("opening_balance_amt", balance),
            ])
        })
        .collect()
}

/// Every row of `table`, read page by page as a caller of [`Book::rows`] does.
fn read_all(book: &Book, table: &str, options: &ReadOptions) -> Result<Scan<Row>> {
    let mut rows = book.rows(table, options)?;
    let mut items = Vec::new();
    while let Some(page) = book.next_rows(&mut rows)? {
        items.extend(page);
    }
    Ok(Scan { items, rejected: rows.scan.rejected, warnings: rows.scan.warnings })
}

fn book() -> Book {
    Book::from_bytes(&file(accounts(), |_| {})).unwrap()
}

#[test]
fn catalog_names_tables_and_newest_column_definitions() {
    let book = book();
    assert!(book.store().unresolved.is_empty(), "{:?}", book.store().unresolved);
    let cat = book.catalog();
    assert_eq!(cat.tables.get(ACCOUNTS), Some(&ACCOUNTS_ID));
    assert_eq!(cat.tables.get(LINES), Some(&LINES_ID));
    let cols = &cat.columns[&ACCOUNTS_ID];
    assert_eq!(cols.iter().map(|c| c.id).collect::<Vec<_>>(), (1..=8).collect::<Vec<_>>());
    let name = &cols[2];
    assert_eq!((&*name.name, name.object_id, name.domain, name.nullable, name.width), ("name", 9003, 9, true, 32));
    let balance = &cols[6];
    assert_eq!((balance.domain, balance.width, balance.scale), (3, 20, 5));
    assert_eq!(cat.columns[&LINES_ID].iter().map(|c| c.id).collect::<Vec<_>>(), [1, 2, 3, 4, 9, 20, 21]);
}

#[test]
fn rows_read_back_typed_and_binary_left_out() {
    let scan = read_all(&book(), ACCOUNTS, &ReadOptions::strict()).unwrap();
    assert!(scan.rejected.is_empty() && scan.warnings.is_empty());
    assert_eq!(scan.items, account_rows());
}

#[test]
fn rows_written_before_a_column_was_added_drop_it() {
    let scan = read_all(&book(), LINES, &ReadOptions::strict()).unwrap();
    let amounts = [d(100, 0), d(-100, 0), d(4550, 2), d(-4550, 2)];
    let want: Vec<Row> = [(1, 1, 1), (2, 1, 2), (3, 2, 3), (4, 2, 1)]
        .into_iter()
        .zip(amounts)
        .map(|((target, txn, acct), amount)| {
            let mut r = row(vec![
                ("target_id", Some(Value::Int(target))),
                ("transaction_id", Some(Value::Int(txn))),
                ("account_id", Some(Value::Int(acct))),
                ("transaction_date", Some(Value::Date(MARCH_31))),
                ("amount_amt", amount),
                ("memo", None),
            ]);
            if target == 4 {
                r[5].1 = t("March rent");
                r.push((Arc::from("is_cleared_bool"), Some(Value::UInt(1))));
            }
            r
        })
        .collect();
    assert_eq!(scan.items, want);
}

#[test]
fn unknown_table_refused() {
    let err = read_all(&book(), "no_such_table", &ReadOptions::strict()).unwrap_err();
    assert!(matches!(&err, Error::UnknownTable { table } if table == "no_such_table"), "{err:?}");
}

#[test]
fn undecodable_row_refused_unless_lenient() {
    let book = Book::from_bytes(&file(bad_accounts(), |_| {})).unwrap();
    let err = read_all(&book, ACCOUNTS, &ReadOptions::strict()).unwrap_err();
    assert!(matches!(&err, Error::UndecodableRow { table, page_number: 5, .. } if table == ACCOUNTS), "{err:?}");
    let scan = read_all(&book, ACCOUNTS, &ReadOptions::lenient()).unwrap();
    assert_eq!(scan.items, account_rows()[..2]);
    assert_eq!(scan.rejected.len(), 1);
}

#[test]
fn undecoded_row_page_refused_unless_lenient() {
    let book = Book::from_bytes(&file(accounts(), |f| f.extend(noise_page()))).unwrap();
    assert_eq!(book.store().unresolved, vec![7]);
    let err = read_all(&book, ACCOUNTS, &ReadOptions::strict()).unwrap_err();
    assert!(matches!(err, Error::Store { page_number: Some(7), .. }), "{err:?}");
    let scan = read_all(&book, ACCOUNTS, &ReadOptions::default().with_leniency(Leniency::RECORDS)).unwrap();
    assert_eq!(scan.items, account_rows());
    assert!(matches!(scan.warnings[..], [Warning { kind: WarningKind::UndecodedRowPages { pages: 1 }, .. }]), "{:?}", scan.warnings);
}

#[test]
fn hostile_rows_refused_bounded() {
    let cols = &book().catalog().columns[&ACCOUNTS_ID].clone();
    let good = accounts().remove(0);
    let mut sized = good.clone();
    sized[..2].copy_from_slice(&(good.len() as u16).to_le_bytes());
    assert!(walk(&sized, cols).is_some());
    let name_at = 3 + 1 + 4 + 8;
    let mut long_text = sized.clone();
    long_text[name_at] = 200;
    assert!(walk(&long_text, cols).is_none(), "string past the row");
    let balance_at = sized.len() - 17 - 4;
    let mut many_digits = sized.clone();
    many_digits[balance_at] = 200;
    assert!(walk(&many_digits, cols).is_none(), "numeric with 200 digits");
    assert!(walk(&sized[..2], cols).is_none(), "row shorter than its header");

    let mut l = row_page(5, ACCOUNTS_ID, &accounts());
    l[22..24].copy_from_slice(&u16::MAX.to_le_bytes());
    assert!(page_rows(&l).len() <= 3, "slot count past the page");
    let mut l = row_page(5, ACCOUNTS_ID, &accounts());
    let first = SLOTS + u16_at(&l, SLOTS);
    l[first..first + 2].copy_from_slice(&4000u16.to_le_bytes());
    assert_eq!(page_rows(&l).len(), 2, "row length past the page");
}

/// Column list page 7: a definition lying wholly in sectors 0..=6, then rows that reach into
/// sector 7, encoded at a sector-7 rotation no empty page of the file teaches a correction row
/// for, so sector 7 cannot be solved.
fn column_page_without_sector7() -> Vec<u8> {
    let def = column_row(&(LINES_ID, 22, 24, false, 1, 0, 9122, "is_void_bool"));
    encode_page(&row_page(7, COLUMNS, &[def, vec![0; 300], vec![0; 212]]), &Keys { r0: 150, ..keys(0xD6) })
}

#[test]
fn catalog_reads_definitions_from_pages_whose_sector7_did_not_decode() {
    let book = Book::from_bytes(&file(accounts(), |f| f.extend(column_page_without_sector7()))).unwrap();
    assert_eq!(book.store().unresolved, vec![7]);
    let void = book.catalog().columns[&LINES_ID].iter().find(|c| c.id == 22).map(|c| (&*c.name, c.domain, c.object_id));
    assert_eq!(void, Some(("is_void_bool", 24, 9122)));
}

#[test]
fn zero_numeric_reads_as_zero_whatever_its_exponent_byte() {
    let cols = &book().catalog().columns[&ACCOUNTS_ID].clone();
    for exponent_byte in [0u8, 0x80, 0x01, 0xFF] {
        let row = walk(&account(1, "Checking", Some("1000"), 1, vec![0, exponent_byte]), cols).expect("row with a zero balance");
        assert_eq!(row.iter().find(|c| &*c.0 == "opening_balance_amt").unwrap().1, d(0, 0), "exponent byte {exponent_byte:#x}");
    }
}

/// The Python binding's fixtures are written from this builder: OPENQBW_WRITE_FIXTURES=1
/// rewrites them; otherwise the committed files must equal the builder's output.
#[test]
fn python_fixtures_match_the_builder() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let files = [
        ("synthetic-rows.qbw", file(accounts(), |_| {})),
        ("synthetic-rows-bad-record.qbw", file(bad_accounts(), |_| {})),
        ("synthetic-rows-undecoded.qbw", file(accounts(), |f| f.extend(noise_page()))),
    ];
    for (name, bytes) in files {
        let path = dir.join(name);
        if std::env::var_os("OPENQBW_WRITE_FIXTURES").is_some() {
            std::fs::write(&path, &bytes).unwrap();
        }
        assert!(std::fs::read(&path).is_ok_and(|b| b == bytes), "{name} differs from the builder: rerun with OPENQBW_WRITE_FIXTURES=1");
    }
}

/// The file with one more row page, page 7, owned by `owner`.
fn file_with_page7(accounts: Vec<Vec<u8>>, owner: u32, rows: &[Vec<u8>]) -> Book {
    let page = row_page(7, owner, rows);
    Book::from_bytes(&file(accounts, |out| out.extend(encode_page(&page, &keys(0xD6))))).unwrap()
}

/// A forwarding stub: flags 0x04, then the page and slot the row moved to.
fn stub(page: u32, slot: u16) -> Vec<u8> {
    [vec![9, 0, 0x04], page.to_le_bytes().to_vec(), slot.to_le_bytes().to_vec()].concat()
}

#[test]
fn moved_row_is_read_from_its_new_page_and_its_stub_is_not_a_row() {
    let [checking, sales, rent]: [Vec<u8>; 3] = accounts().try_into().unwrap();
    let book = file_with_page7(vec![checking.clone(), stub(7, 0), rent.clone()], ACCOUNTS_ID, &[sales.clone()]);
    let rows = account_rows();
    assert_eq!(read_all(&book, ACCOUNTS, &ReadOptions::strict()).unwrap().items, [rows[0].clone(), rows[2].clone(), rows[1].clone()]);
    // A stub whose slot holds no row, or whose page belongs to another table, names a row
    // that cannot be read.
    for bad in [stub(7, 1), stub(7, u16::MAX), stub(6, 0), stub(99, 0)] {
        let book = file_with_page7(vec![checking.clone(), bad, rent.clone()], ACCOUNTS_ID, &[sales.clone()]);
        let err = read_all(&book, ACCOUNTS, &ReadOptions::strict()).unwrap_err();
        assert!(matches!(&err, Error::UndecodableRow { page_number: 5, .. }), "{err:?}");
    }
}

/// A journal line whose memo is stored outside the row: an inline prefix, then a zero byte,
/// the text's length, its page, two zero bytes and its slot.
fn line_with_outside_memo(target: i32, memo: &str, page: u32, slot: u16) -> Vec<u8> {
    let minutes = ((MARCH_31 + EPOCH_DAYS) * 1440) as u32;
    let mut outside = vec![0x80 | 8];
    outside.extend_from_slice(&memo.as_bytes()[..8]);
    outside.push(0);
    outside.extend_from_slice(&(memo.len() as u32).to_le_bytes());
    outside.extend_from_slice(&page.to_le_bytes());
    outside.extend_from_slice(&[0, 0]);
    outside.extend_from_slice(&slot.to_le_bytes());
    let values = [target.to_le_bytes().to_vec(), 9i32.to_le_bytes().to_vec(), 1i32.to_le_bytes().to_vec(), minutes.to_le_bytes().to_vec(), num(false, 0, &[7]), outside, vec![0]];
    data_row(&[true, true, true, true], &values)
}

/// The text a line's memo points to, stored as a row of its own: length, flags, the text.
fn long_text_piece(memo: &str) -> Vec<u8> {
    [vec![0, 0, 0], memo.as_bytes().to_vec()].concat()
}

#[test]
fn long_text_a_row_points_to_is_not_a_row() {
    let memo = "Invented change order: two more crates of sample widgets, delivered after the first load.";
    let book = file_with_page7(accounts(), LINES_ID, &[line_with_outside_memo(5, memo, 7, 1), long_text_piece(memo)]);
    let items = read_all(&book, LINES, &ReadOptions::strict()).unwrap().items;
    assert_eq!(items.len(), lines().len() + 1);
    assert_eq!(items.last().unwrap()[0], (Arc::from("target_id"), Some(Value::Int(5))));
    // Text no row points to is not a row of the table either.
    let book = file_with_page7(accounts(), LINES_ID, &[line_with_outside_memo(5, memo, 7, 2), long_text_piece(memo)]);
    let err = read_all(&book, LINES, &ReadOptions::strict()).unwrap_err();
    assert!(matches!(&err, Error::UndecodableRow { page_number: 7, page_offset, .. } if *page_offset > 0), "{err:?}");
    assert_eq!(read_all(&book, LINES, &ReadOptions::lenient()).unwrap().rejected.len(), 1);
}

#[test]
fn rows_are_read_one_row_page_at_a_time() {
    let [checking, sales, rent]: [Vec<u8>; 3] = accounts().try_into().unwrap();
    let book = file_with_page7(vec![checking, rent], ACCOUNTS_ID, &[sales]);
    let all = account_rows();
    let mut rows = book.rows(ACCOUNTS, &ReadOptions::strict()).unwrap();
    assert_eq!(book.next_rows(&mut rows).unwrap(), Some(vec![all[0].clone(), all[2].clone()]));
    assert_eq!(book.next_rows(&mut rows).unwrap(), Some(vec![all[1].clone()]));
    assert_eq!(book.next_rows(&mut rows).unwrap(), None);
    assert!(rows.rejected().is_empty() && rows.warnings().is_empty());
}
