"""Rows of any catalogued table, decoded by the column catalog.

The fixtures come from crates/openqbw/tests/common/mod.rs; no real
company file is involved. synthetic-rows.qbw adds to the synthetic file a list
table of accounts and a line table, each with its SYSCOLUMN rows, so the leaf
walk from each table's data root page and the typed decode of every column kind
(string, integer, NUMERIC, date, binary) are exercised.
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
BAD_ROOT = DATA / "synthetic-rows-bad-root.qbw"

ACCOUNTS = "abmc_account"
LINES = "abmc_general_journal_lineitem"

ACCOUNT_ROWS = [
    {"qb_id": "0000000000001QBa", "name": "Checking", "account_number": 1000,
     "account_type": 1, "opening_balance": Decimal("2500.00")},
    {"qb_id": "0000000000002QBa", "name": "Sales", "account_number": 4000,
     "account_type": 11, "opening_balance": Decimal("0.00")},
    {"qb_id": "0000000000003QBa", "name": "Rent", "account_number": 6100,
     "account_type": 13, "opening_balance": Decimal("-12.34")},
]


def _strict(path):
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        return openqbw.open(path)


def _strict_or_flagged(path):
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", openqbw.OpenQBWWarning)
        return openqbw.open(path)


def test_rows_accounts_on_synthetic_fixture():
    """Every account row, in leaf order, each value typed by its column."""
    report = _strict(ROWS).rows(ACCOUNTS)
    assert report.rejected == []
    assert report.warnings == []
    rows = list(report)
    assert rows == ACCOUNT_ROWS
    assert all(type(r["account_number"]) is int for r in rows)
    assert all(type(r["opening_balance"]) is Decimal for r in rows)


def test_rows_lines_carry_dates_and_amounts_and_skip_binary():
    report = _strict(ROWS).rows(LINES)
    rows = list(report)
    assert len(rows) == 4
    assert [r["amount"] for r in rows] == [
        Decimal("100.00"), Decimal("-100.00"), Decimal("45.50"), Decimal("-45.50")]
    assert sum(r["amount"] for r in rows) == 0
    assert {r["txn_date"] for r in rows} == {datetime.date(2024, 3, 31)}
    accounts = {a["qb_id"] for a in ACCOUNT_ROWS}
    assert {r["account_qb_id"] for r in rows} <= accounts
    # A binary column has no typed value; it is left out of the row, not
    # returned as raw bytes.
    assert all(not isinstance(v, (bytes, bytearray)) for r in rows for v in r.values())
    assert all("item_guid" not in r for r in rows)


def test_rows_of_an_unknown_table_is_refused():
    with pytest.raises(openqbw.ContentError) as exc:
        _strict(ROWS).rows("no_such_table")
    assert "no_such_table" in str(exc.value)


def test_rows_undecodable_record_raises_unless_lenient():
    with pytest.raises(openqbw.RecordError) as exc:
        openqbw.open(BAD_ROWS).rows(ACCOUNTS)
    assert "lenient=True" in str(exc.value)

    r = openqbw.open(BAD_ROWS, lenient=True)
    with pytest.warns(openqbw.OpenQBWWarning):
        report = r.rows(ACCOUNTS)
    assert list(report) == [ACCOUNT_ROWS[0], ACCOUNT_ROWS[2]]
    assert len(report.rejected) == 1


def test_rows_root_past_the_store_is_a_format_error():
    """The file opens (the catalog row is flagged), but the rows of a table
    whose data root page lies past the end of the store are refused, never read
    out of bounds."""
    r = _strict_or_flagged(BAD_ROOT)
    with pytest.raises(openqbw.FormatError) as exc:
        r.rows(ACCOUNTS)
    assert ACCOUNTS in str(exc.value)


def test_rows_is_in_the_stub():
    stub = (pathlib.Path(openqbw.__file__).parent / "_openqbw.pyi").read_text()
    assert "def rows(self, table: str)" in stub
