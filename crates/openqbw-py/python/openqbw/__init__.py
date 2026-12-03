# Modified by Celerp for celerp-qbw, 2026: see NOTICE.
"""Read QuickBooks company files (.qbw).

>>> import openqbw
>>> reader = openqbw.open("mybooks.qbw")           # doctest: +SKIP
>>> lines = reader.line_items()                      # doctest: +SKIP
>>> lines.rejected, lines.warnings                   # doctest: +SKIP
"""

from ._errors import (
    ContentError,
    FormatError,
    OpenQBWError,
    OpenQBWIOError,
    OpenQBWWarning,
    RecordError,
)
from ._openqbw import (
    Book,
    Index,
    LineItem,
    open,
    open_book,
    Reader,
    ReadWarning,
    Rejected,
    ScanReport,
    Table,
    TableRows,
    Transaction,
    __version__,
)

__all__ = [
    "Book",
    "ContentError",
    "FormatError",
    "Index",
    "LineItem",
    "OpenQBWError",
    "OpenQBWIOError",
    "OpenQBWWarning",
    "ReadWarning",
    "Reader",
    "RecordError",
    "Rejected",
    "ScanReport",
    "Table",
    "TableRows",
    "Transaction",
    "__version__",
    "open",
    "open_book",
]
