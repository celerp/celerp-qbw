"""Rows of any catalogued table of an Enterprise 23/24 file, typed by its columns.

The fixtures are written by the synthetic-file builder in the Rust crate's
row-layer tests (page24/table/tests.rs); no real company file is involved.
synthetic-rows.qbw holds a table list, a column list, an accounts table and a
journal line table, every page encoded under keys the reader must find itself.
"""

import datetime
import pathlib
import warnings
from decimal import Decimal

import pytest

import openqbw

DATA = pathlib.Path(__file__).resolve().parents[2] / "openqbw" / "tests" / "data"
ROWS = DATA / "synthetic-rows.qbw"
BAD_ROWS = DATA / "synthetic-rows-bad-record.qbw"
UNDECODED = DATA / "synthetic-rows-undecoded.qbw"

ACCOUNTS = "abmc_account_user"
LINES = "abmc_general_journal_lineitem"
CREATED = datetime.datetime(2024, 1, 2, 9, 30)

ACCOUNT_ROWS = [
    {"account_id": 1, "db_created_tms": CREATED, "name": "Checking", "is_hidden_bool": 0,
     "account_num": "1000", "account_type": 1, "opening_balance_amt": Decimal("2500")},
    {"account_id": 2, "db_created_tms": CREATED, "name": "Sales", "is_hidden_bool": 0,
     "account_num": "4000", "account_type": 11, "opening_balance_amt": Decimal("0")},
    {"account_id": 3, "db_created_tms": CREATED, "name": "Rent", "is_hidden_bool": 0,
     "account_num": None, "account_type": 13, "opening_balance_amt": Decimal("-12.34")},
]


def _strict(path):
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        return openqbw.open_book(path)


def test_rows_accounts_on_synthetic_fixture():
    """Every account row, in page order, each value typed by its column."""
    book = _strict(ROWS)
    assert book.tables == [ACCOUNTS, LINES]
    assert book.unresolved_pages == []
    report = book.rows(ACCOUNTS)
    rows = list(report)
    assert report.rejected == []
    assert report.warnings == []
    assert rows == ACCOUNT_ROWS
    assert all(type(r["opening_balance_amt"]) is Decimal for r in rows)
    assert all(type(r["db_created_tms"]) is datetime.datetime for r in rows)
    # The binary guid column is left out of the row, present or null.
    assert all("guid" not in r for r in rows)


def test_rows_lines_carry_dates_amounts_and_trailing_columns():
    rows = list(_strict(ROWS).rows(LINES))
    assert [r["amount_amt"] for r in rows] == [
        Decimal("100"), Decimal("-100"), Decimal("45.50"), Decimal("-45.50")]
    assert sum(r["amount_amt"] for r in rows) == 0
    assert {r["transaction_date"] for r in rows} == {datetime.date(2024, 3, 31)}
    assert all(type(r["transaction_date"]) is datetime.date for r in rows)
    assert {r["account_id"] for r in rows} <= {a["account_id"] for a in ACCOUNT_ROWS}
    # Lines written before the table gained is_cleared_bool lack it.
    assert ["is_cleared_bool" in r for r in rows] == [False, False, False, True]
    assert rows[3]["memo"] == "March rent" and rows[3]["is_cleared_bool"] == 1
    assert all(not isinstance(v, (bytes, bytearray)) for r in rows for v in r.values())


def test_rows_of_an_unknown_table_is_refused():
    with pytest.raises(openqbw.ContentError) as exc:
        _strict(ROWS).rows("no_such_table")
    assert "no_such_table" in str(exc.value)


def test_rows_undecodable_record_raises_unless_lenient():
    with pytest.raises(openqbw.RecordError) as exc:
        list(openqbw.open_book(BAD_ROWS).rows(ACCOUNTS))
    assert "lenient=True" in str(exc.value)
    assert exc.value.page_number == 5

    book = openqbw.open_book(BAD_ROWS, lenient=True)
    report = book.rows(ACCOUNTS)
    with pytest.warns(openqbw.OpenQBWWarning):
        assert list(report) == ACCOUNT_ROWS[:2]
    assert len(report.rejected) == 1


def test_rows_undecoded_page_is_a_format_error_unless_lenient():
    """A row page that did not decode may hold rows of any table: strict reads
    refuse naming the page, lenient reads warn and return the rows they have."""
    book = _strict(UNDECODED)
    assert book.unresolved_pages == [7]
    with pytest.raises(openqbw.FormatError) as exc:
        book.rows(ACCOUNTS)
    assert exc.value.page_number == 7
    assert "lenient=True" in str(exc.value)

    with pytest.warns(openqbw.OpenQBWWarning):
        report = openqbw.open_book(UNDECODED, lenient=True).rows(ACCOUNTS)
    assert list(report) == ACCOUNT_ROWS
    assert [w.kind for w in report.warnings] == ["undecoded_row_pages"]


def test_open_book_of_a_file_that_is_not_a_page_store(tmp_path):
    path = tmp_path / "short.qbw"
    path.write_bytes(b"\0" * 4097)
    with pytest.raises(openqbw.FormatError):
        openqbw.open_book(path)


def test_rows_is_in_the_stub():
    stub = (pathlib.Path(openqbw.__file__).parent / "_openqbw.pyi").read_text()
    assert "def rows(self, table: str) -> TableRows" in stub
    assert "def open_book(" in stub


def test_rows_decode_one_row_page_at_a_time():
    """Rows come as the iteration reaches their row page: a page that holds an
    undecodable row raises when the iteration reaches it, not when the table
    is asked for."""
    rows = openqbw.open_book(BAD_ROWS).rows(ACCOUNTS)
    assert isinstance(rows, openqbw.TableRows)
    with pytest.raises(openqbw.RecordError):
        next(rows)
    rows = _strict(ROWS).rows(LINES)
    first = next(rows)
    assert first["target_id"] == 1
    assert [r["target_id"] for r in rows] == [2, 3, 4]
    assert list(rows) == []
