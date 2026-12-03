// Modified by Celerp for celerp-qbw, 2026: see NOTICE.

//! Python bindings for the `openqbw` crate.
//!
//! The native module is `openqbw._openqbw`; the `openqbw` package
//! re-exports it together with the exception classes defined in
//! `openqbw/_errors.py`.

#![allow(clippy::useless_conversion)] // pyo3 macro expansions can trigger this on newer clippy

use std::path::PathBuf;

use openqbw_rs::{
    ErrorKind, LineItem as RsLineItem, ReadOptions, Scan, SysIndexEntry, SysTableEntry,
    TransactionHeader,
};
use openqbw_rs::page24::table::{Book as RsBook, Value as RsValue};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyString};

/// Look up a class defined in `openqbw._errors`.
fn errors_attr<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    py.import("openqbw._errors")?.getattr(name)
}

/// Map a crate error to the Python exception hierarchy. The exception
/// carries `kind`, `page_number` and `page_offset` attributes.
fn to_py_err(py: Python<'_>, e: &openqbw_rs::Error, path: Option<&PathBuf>) -> PyErr {
    match build_py_err(py, e, path) {
        Ok(err) => err,
        Err(err) => err,
    }
}

fn build_py_err(py: Python<'_>, e: &openqbw_rs::Error, path: Option<&PathBuf>) -> PyResult<PyErr> {
    let class = match e.kind() {
        ErrorKind::Io => "OpenQBWIOError",
        ErrorKind::InvalidValueLength | ErrorKind::TruncatedValue | ErrorKind::UndecodableRow => {
            "RecordError"
        }
        ErrorKind::ContentOpaque | ErrorKind::UnknownTable => "ContentError",
        ErrorKind::BadMagic
        | ErrorKind::UnsupportedVersion
        | ErrorKind::UnsupportedFlags
        | ErrorKind::BadCrc
        | ErrorKind::BadTrailer
        | ErrorKind::Backup
        | ErrorKind::Store => "FormatError",
        _ => "OpenQBWError",
    };
    let cls = errors_attr(py, class)?;
    let value = match (e, path) {
        (openqbw_rs::Error::Io(io), Some(p)) if io.raw_os_error().is_some() => {
            cls.call1((io.raw_os_error(), io.to_string(), p.display().to_string()))?
        }
        _ => {
            // A lenient open skips a page that failed to decode and a record
            // whose value field cannot be read; say so on those errors only.
            let lenient_helps = matches!(
                e.kind(),
                ErrorKind::InvalidValueLength
                    | ErrorKind::TruncatedValue
                    | ErrorKind::UndecodableRow
            ) || (e.kind() == ErrorKind::Store && e.page_number().is_some());
            let msg = if lenient_helps {
                format!(
                    "{e} (open the file with lenient=True to skip undecodable records \
                     and pages; they are listed in `rejected`)"
                )
            } else {
                e.to_string()
            };
            cls.call1((msg,))?
        }
    };
    value.setattr("kind", e.kind().as_str())?;
    value.setattr("page_number", e.page_number())?;
    value.setattr("page_offset", e.page_offset())?;
    Ok(PyErr::from_value(value))
}

fn warn(py: Python<'_>, msg: &str) -> PyResult<()> {
    let category = errors_attr(py, "OpenQBWWarning")?;
    py.import("warnings")?
        .call_method1("warn", (msg, category, 2))?;
    Ok(())
}

/// A record or page a lenient read skipped.
#[pyclass(module = "openqbw", frozen, get_all)]
#[derive(Clone)]
struct Rejected {
    /// Stable error code, for example `"invalid_value_length"`.
    kind: String,
    page_number: Option<u64>,
    page_offset: Option<usize>,
    message: String,
}

#[pymethods]
impl Rejected {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        d.set_item("kind", &self.kind)?;
        d.set_item("page_number", self.page_number)?;
        d.set_item("page_offset", self.page_offset)?;
        d.set_item("message", &self.message)?;
        Ok(d)
    }

    fn __repr__(&self) -> String {
        format!("<openqbw.Rejected {}: {}>", self.kind, self.message)
    }
}

/// A condition that applies to a whole read.
#[pyclass(module = "openqbw", name = "ReadWarning", frozen, get_all)]
#[derive(Clone)]
struct ReadWarning {
    /// Stable warning code, for example `"opaque_pages"`.
    kind: String,
    message: String,
}

#[pymethods]
impl ReadWarning {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        d.set_item("kind", &self.kind)?;
        d.set_item("message", &self.message)?;
        Ok(d)
    }

    fn __repr__(&self) -> String {
        format!("<openqbw.ReadWarning {}: {}>", self.kind, self.message)
    }
}

/// Records found, records a lenient read skipped (`rejected`), and
/// conditions that apply to the whole read (`warnings`). Iterating,
/// indexing and `len()` go over `items`.
#[pyclass(module = "openqbw", frozen)]
struct ScanReport {
    items: Py<PyList>,
    rejected: Vec<Rejected>,
    warnings: Vec<ReadWarning>,
}

#[pymethods]
impl ScanReport {
    /// The records, in page order.
    #[getter]
    fn items<'py>(&self, py: Python<'py>) -> Bound<'py, PyList> {
        self.items.bind(py).clone()
    }

    /// Records or pages skipped by a lenient read. Always empty in strict
    /// mode.
    #[getter]
    fn rejected(&self) -> Vec<Rejected> {
        self.rejected.clone()
    }

    /// Conditions that apply to the whole read, in both modes.
    #[getter]
    fn warnings(&self) -> Vec<ReadWarning> {
        self.warnings.clone()
    }

    fn __len__(&self, py: Python<'_>) -> usize {
        self.items.bind(py).len()
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.items.bind(py).call_method0("__iter__")
    }

    fn __getitem__<'py>(
        &self,
        py: Python<'py>,
        index: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.items.bind(py).as_any().get_item(index)
    }

    fn __repr__(&self, py: Python<'_>) -> String {
        format!(
            "<openqbw.ScanReport items={} rejected={} warnings={}>",
            self.items.bind(py).len(),
            self.rejected.len(),
            self.warnings.len()
        )
    }
}

/// Build a report, issuing an `OpenQBWWarning` for the skipped records and
/// for each run-level warning.
fn report<T, P>(
    py: Python<'_>,
    scan: &Scan<T>,
    to_py: impl Fn(&T) -> PyResult<P>,
) -> PyResult<ScanReport>
where
    P: pyo3::PyClass + Into<pyo3::PyClassInitializer<P>>,
{
    report_objects(py, scan, |t| Ok(Py::new(py, to_py(t)?)?.into_any()))
}

/// As [`report`], with each item built as any Python object.
fn report_objects<T>(
    py: Python<'_>,
    scan: &Scan<T>,
    to_py: impl Fn(&T) -> PyResult<Py<PyAny>>,
) -> PyResult<ScanReport> {
    let items = PyList::empty(py);
    for t in &scan.items {
        items.append(to_py(t)?)?;
    }
    let warnings = read_warnings(py, &scan.warnings)?;
    let rejected = rejections(py, &scan.rejected)?;
    Ok(ScanReport {
        items: items.unbind(),
        rejected,
        warnings,
    })
}

/// The records a lenient read skipped, with an `OpenQBWWarning` naming the first few.
fn rejections(py: Python<'_>, errors: &[openqbw_rs::Error]) -> PyResult<Vec<Rejected>> {
    let rejected: Vec<Rejected> = errors
        .iter()
        .map(|e| Rejected {
            kind: e.kind().as_str().to_owned(),
            page_number: e.page_number(),
            page_offset: e.page_offset(),
            message: e.to_string(),
        })
        .collect();
    if !rejected.is_empty() {
        let first: Vec<&str> = rejected
            .iter()
            .take(3)
            .map(|r| r.message.as_str())
            .collect();
        warn(
            py,
            &format!(
                "openqbw: skipped {} undecodable record(s); first: {}",
                rejected.len(),
                first.join("; ")
            ),
        )?;
    }
    Ok(rejected)
}

/// Run-level warnings, each also issued as an `OpenQBWWarning`.
fn read_warnings(py: Python<'_>, warnings: &[openqbw_rs::Warning]) -> PyResult<Vec<ReadWarning>> {
    let out: Vec<ReadWarning> = warnings
        .iter()
        .map(|w| ReadWarning {
            kind: w.kind.as_str().to_owned(),
            message: w.to_string(),
        })
        .collect();
    for w in &out {
        warn(py, &format!("openqbw: {}", w.message))?;
    }
    Ok(out)
}

fn flag_names(flags: &[openqbw_rs::RecordFlag]) -> Vec<String> {
    flags.iter().map(|f| f.as_str().to_owned()).collect()
}

/// A line item.
#[pyclass(module = "openqbw", frozen, get_all)]
struct LineItem {
    /// Parent transaction QB-ID (16 characters); the SQLite and CSV exports
    /// call it `qb_id_parent`.
    qb_id_parent: String,
    item_qb_id: Option<String>,
    /// The numeric value field as a `decimal.Decimal`, exact; `None` means
    /// not decoded, not zero. Not established as the line's amount.
    value: Option<Py<PyAny>>,
    /// Why `value` is `None` (`zero_length`, `digit_over_99`,
    /// `exponent_out_of_range` or `sector_boundary`); `None` when it is decoded.
    value_undecoded: Option<String>,
    value_raw: Py<PyBytes>,
    txn_date_raw: Option<u32>,
    counter: Option<u32>,
    date_source: String,
    txn_date_days_since_unix: Option<i64>,
    source_table: Option<String>,
    page_number: u64,
    page_offset: usize,
    flags: Vec<String>,
}

impl LineItem {
    fn new(py: Python<'_>, li: &RsLineItem) -> PyResult<Self> {
        let value = match li.value {
            Some(v) => Some(
                py.import("decimal")?
                    .getattr("Decimal")?
                    .call1((v.to_string(),))?
                    .unbind(),
            ),
            None => None,
        };
        Ok(Self {
            qb_id_parent: li.qb_id_parent.clone(),
            item_qb_id: li.item_qb_id.clone(),
            value,
            value_undecoded: li.value_undecoded.map(|r| r.as_str().to_owned()),
            value_raw: PyBytes::new(py, &li.value_raw).unbind(),
            txn_date_raw: li.txn_date_raw,
            counter: li.counter,
            date_source: li.date_source.as_str().to_owned(),
            txn_date_days_since_unix: li.txn_date_days_since_unix(),
            source_table: li.source_table.clone(),
            page_number: li.page_number,
            page_offset: li.page_offset,
            flags: flag_names(&li.flags),
        })
    }
}

#[pymethods]
impl LineItem {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        d.set_item("qb_id_parent", &self.qb_id_parent)?;
        d.set_item("item_qb_id", &self.item_qb_id)?;
        d.set_item("value", self.value.as_ref().map(|v| v.bind(py)))?;
        d.set_item("value_undecoded", &self.value_undecoded)?;
        d.set_item("value_raw", self.value_raw.bind(py))?;
        d.set_item("txn_date_raw", self.txn_date_raw)?;
        d.set_item("counter", self.counter)?;
        d.set_item("date_source", &self.date_source)?;
        d.set_item("txn_date_days_since_unix", self.txn_date_days_since_unix)?;
        d.set_item("source_table", &self.source_table)?;
        d.set_item("page_number", self.page_number)?;
        d.set_item("page_offset", self.page_offset)?;
        d.set_item("flags", &self.flags)?;
        Ok(d)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let value = match &self.value {
            Some(v) => v.bind(py).str()?.to_string(),
            None => "None".to_owned(),
        };
        let source_table = match &self.source_table {
            Some(t) => PyString::new(py, t).repr()?.to_string(),
            None => "None".to_owned(),
        };
        Ok(format!(
            "<openqbw.LineItem qb_id_parent={} value={} source_table={}>",
            self.qb_id_parent, value, source_table
        ))
    }
}

/// A transaction header.
#[pyclass(module = "openqbw", frozen, get_all)]
struct Transaction {
    qb_id: String,
    source_table: String,
    txn_type: String,
    txn_date_raw: Option<u32>,
    counter: Option<u32>,
    date_source: String,
    txn_date_days_since_unix: Option<i64>,
    page_number: u64,
    page_offset: usize,
    flags: Vec<String>,
}

impl Transaction {
    fn new(h: &TransactionHeader) -> Self {
        Self {
            qb_id: h.qb_id.clone(),
            source_table: h.source_table.clone(),
            txn_type: h.txn_type().to_owned(),
            txn_date_raw: h.txn_date_raw,
            counter: h.counter,
            date_source: h.date_source.as_str().to_owned(),
            txn_date_days_since_unix: h.txn_date_days_since_unix(),
            page_number: h.page_number,
            page_offset: h.page_offset,
            flags: flag_names(&h.flags),
        }
    }
}

#[pymethods]
impl Transaction {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        d.set_item("qb_id", &self.qb_id)?;
        d.set_item("source_table", &self.source_table)?;
        d.set_item("txn_type", &self.txn_type)?;
        d.set_item("txn_date_raw", self.txn_date_raw)?;
        d.set_item("counter", self.counter)?;
        d.set_item("date_source", &self.date_source)?;
        d.set_item("txn_date_days_since_unix", self.txn_date_days_since_unix)?;
        d.set_item("page_number", self.page_number)?;
        d.set_item("page_offset", self.page_offset)?;
        d.set_item("flags", &self.flags)?;
        Ok(d)
    }

    fn __repr__(&self) -> String {
        format!(
            "<openqbw.Transaction qb_id={} txn_type={}>",
            self.qb_id, self.txn_type
        )
    }
}

/// A `SYSTABLE` catalog row.
#[pyclass(module = "openqbw", frozen, get_all)]
struct Table {
    table_id: u32,
    name: String,
    col_count: Option<u8>,
    data_root_page: Option<u32>,
    last_page: Option<u32>,
    page_number: u64,
    stamp_unix_seconds: Option<i64>,
    flags: Vec<String>,
}

impl Table {
    fn new(e: &SysTableEntry) -> Self {
        Self {
            table_id: e.table_id,
            name: e.name.clone(),
            col_count: e.col_count,
            data_root_page: e.data_root_page,
            last_page: e.last_page,
            page_number: e.page_number,
            stamp_unix_seconds: e.stamp_unix_seconds(),
            flags: flag_names(&e.flags),
        }
    }
}

#[pymethods]
impl Table {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        d.set_item("table_id", self.table_id)?;
        d.set_item("name", &self.name)?;
        d.set_item("col_count", self.col_count)?;
        d.set_item("data_root_page", self.data_root_page)?;
        d.set_item("last_page", self.last_page)?;
        d.set_item("page_number", self.page_number)?;
        d.set_item("stamp_unix_seconds", self.stamp_unix_seconds)?;
        d.set_item("flags", &self.flags)?;
        Ok(d)
    }

    fn __repr__(&self) -> String {
        format!("<openqbw.Table {} {}>", self.table_id, self.name)
    }
}

/// A `SYSINDEX` catalog row.
#[pyclass(module = "openqbw", frozen, get_all)]
struct Index {
    name: String,
    table_id: u32,
    root_page: u32,
    is_foreign_key: bool,
    page_number: u64,
    flags: Vec<String>,
}

impl Index {
    fn new(e: &SysIndexEntry) -> Self {
        Self {
            name: e.name.clone(),
            table_id: e.table_id,
            root_page: e.root_page,
            is_foreign_key: e.is_foreign_key(),
            page_number: e.page_number,
            flags: flag_names(&e.flags),
        }
    }
}

#[pymethods]
impl Index {
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        d.set_item("name", &self.name)?;
        d.set_item("table_id", self.table_id)?;
        d.set_item("root_page", self.root_page)?;
        d.set_item("is_foreign_key", self.is_foreign_key)?;
        d.set_item("page_number", self.page_number)?;
        d.set_item("flags", &self.flags)?;
        Ok(d)
    }

    fn __repr__(&self) -> String {
        format!("<openqbw.Index {} table_id={}>", self.name, self.table_id)
    }
}

/// An open QuickBooks company file. Construct with `openqbw.open(path)`.
#[pyclass(module = "openqbw", frozen)]
struct Reader {
    path: PathBuf,
    inner: openqbw_rs::Reader,
}

#[pymethods]
impl Reader {
    /// The filesystem path the reader was opened from.
    #[getter]
    fn path(&self) -> String {
        self.path.display().to_string()
    }

    /// `True` when the reader skips undecodable records.
    #[getter]
    fn lenient(&self) -> bool {
        !self.inner.options().leniency.is_strict()
    }

    /// Why page-to-table attribution is unavailable (`"no_catalog_rows"` or
    /// `"all_roots_zeroed"`), or `None` when it is available.
    #[getter]
    fn attribution_gap(&self) -> Option<&'static str> {
        self.inner.attribution_gap().map(|g| g.as_str())
    }

    /// Number of 4096-byte pages.
    #[getter]
    fn page_count(&self) -> u64 {
        self.inner.page_count()
    }

    /// File size in bytes.
    #[getter]
    fn file_size(&self) -> u64 {
        self.inner.file_size()
    }

    /// Database creation time as Unix seconds (the stored count taken as
    /// UTC), or `None` when the stamp at superblock offset 0x2A is outside
    /// 1990..2100.
    #[getter]
    fn created_unix_seconds(&self) -> Option<i64> {
        self.inner.created_unix_seconds()
    }

    fn __repr__(&self) -> String {
        format!(
            "<openqbw.Reader path={:?} pages={}>",
            self.path,
            self.inner.page_count()
        )
    }

    /// The `SYSTABLE` catalog, as a `ScanReport` of `Table`.
    fn tables(&self, py: Python<'_>) -> PyResult<ScanReport> {
        report(py, self.inner.catalog(), |t| Ok(Table::new(t)))
    }

    /// The `SYSINDEX` catalog, as a `ScanReport` of `Index`.
    fn indexes(&self, py: Python<'_>) -> PyResult<ScanReport> {
        let scan = self.inner.indexes().map_err(|e| to_py_err(py, &e, None))?;
        report(py, &scan, |i| Ok(Index::new(i)))
    }

    /// Every line item, as a `ScanReport` of `LineItem`.
    ///
    /// A record that cannot be decoded raises `RecordError` unless the file
    /// was opened with `lenient=True`, in which case it is listed in
    /// `rejected` and an `OpenQBWWarning` is issued.
    fn line_items(&self, py: Python<'_>) -> PyResult<ScanReport> {
        let scan = self
            .inner
            .line_items()
            .map_err(|e| to_py_err(py, &e, None))?;
        report(py, &scan, |li| LineItem::new(py, li))
    }

    /// Every transaction header, as a `ScanReport` of `Transaction`.
    fn transactions(&self, py: Python<'_>) -> PyResult<ScanReport> {
        let scan = self
            .inner
            .transactions()
            .map_err(|e| to_py_err(py, &e, None))?;
        report(py, &scan, |h| Ok(Transaction::new(h)))
    }
}

/// Open a QuickBooks company file.
///
/// Raises `OpenQBWIOError` (an `OSError`) when the file cannot be read and
/// `FormatError` when it is not a supported company file or a page is
/// damaged. With `lenient=True`, records and pages that cannot be decoded
/// are skipped and listed in each result's `rejected` instead of raising.
/// Issues an `OpenQBWWarning` for each condition that applies to the whole
/// file, such as unavailable page-to-table attribution.
#[pyfunction]
#[pyo3(signature = (path, *, lenient = false))]
fn open(py: Python<'_>, path: PathBuf, lenient: bool) -> PyResult<Reader> {
    let options = if lenient {
        ReadOptions::lenient()
    } else {
        ReadOptions::strict()
    };
    let inner =
        openqbw_rs::Reader::open(&path, &options).map_err(|e| to_py_err(py, &e, Some(&path)))?;
    for w in &inner.catalog().warnings {
        warn(py, &format!("openqbw: {w}"))?;
    }
    Ok(Reader { path, inner })
}

/// One typed value of an Enterprise 23/24 row as a Python object: `int`, `float`,
/// `decimal.Decimal`, `datetime.date`, `datetime.datetime` (naive) or `str`.
fn value_to_py(py: Python<'_>, v: &RsValue) -> PyResult<Py<PyAny>> {
    let dt = || py.import("datetime");
    let epoch = || -> PyResult<Bound<'_, PyAny>> { dt()?.getattr("date")?.call1((1970, 1, 1)) };
    let days = |n: i64| -> PyResult<Bound<'_, PyAny>> {
        let kw = PyDict::new(py);
        kw.set_item("days", n)?;
        dt()?.getattr("timedelta")?.call((), Some(&kw))
    };
    Ok(match v {
        RsValue::Int(x) => x.into_pyobject(py)?.into_any().unbind(),
        RsValue::UInt(x) => x.into_pyobject(py)?.into_any().unbind(),
        RsValue::Float(x) => x.into_pyobject(py)?.into_any().unbind(),
        RsValue::Decimal(d) => py
            .import("decimal")?
            .getattr("Decimal")?
            .call1((d.to_string(),))?
            .unbind(),
        RsValue::Date(n) => epoch()?.call_method1("__add__", (days(*n)?,))?.unbind(),
        RsValue::Timestamp(m) => {
            let kw = PyDict::new(py);
            kw.set_item("minutes", *m)?;
            let delta = dt()?.getattr("timedelta")?.call((), Some(&kw))?;
            dt()?
                .getattr("datetime")?
                .call1((1970, 1, 1))?
                .call_method1("__add__", (delta,))?
                .unbind()
        }
        RsValue::Text(t) => PyString::new(py, t).into_any().unbind(),
        _ => py.None(),
    })
}

/// A decoded QuickBooks Enterprise 23/24 company file, read by its own column catalog.
#[pyclass(module = "openqbw", frozen)]
struct Book {
    path: PathBuf,
    options: ReadOptions,
    inner: RsBook,
}

#[pymethods]
impl Book {
    /// The filesystem path the book was opened from.
    #[getter]
    fn path(&self) -> String {
        self.path.display().to_string()
    }

    /// The table names the catalog lists, sorted.
    #[getter]
    fn tables(&self) -> Vec<String> {
        self.inner.catalog().tables.keys().cloned().collect()
    }

    /// Page numbers of row pages that did not decode.
    #[getter]
    fn unresolved_pages(&self) -> Vec<u32> {
        self.inner.store().unresolved.clone()
    }

    fn __repr__(&self) -> String {
        format!(
            "<openqbw.Book path={:?} tables={}>",
            self.path,
            self.inner.catalog().tables.len()
        )
    }

    /// The rows of `table`, in page order, as dicts from column name to value
    /// (`None` for a null; binary columns are left out). An iterator that
    /// decodes one row page at a time: the caller holds the rows of one page,
    /// never the whole table, and can stop part way through it.
    ///
    /// Raises `ContentError` when the catalog does not name the table. A row
    /// that cannot be decoded raises `RecordError` as the iteration reaches
    /// it, and a row page that did not decode raises `FormatError` here,
    /// unless the book was opened with `lenient=True`: then the rows are
    /// listed in `rejected` once the iteration ends and the pages in a
    /// warning.
    fn rows(slf: Bound<'_, Self>, table: &str) -> PyResult<TableRows> {
        let py = slf.py();
        let book = slf.get();
        let cursor = book
            .inner
            .rows(table, &book.options)
            .map_err(|e| to_py_err(py, &e, None))?;
        let warnings = read_warnings(py, cursor.warnings())?;
        Ok(TableRows {
            book: slf.unbind(),
            cursor,
            page: std::collections::VecDeque::new(),
            rejected: Vec::new(),
            warnings,
            done: false,
        })
    }
}

/// The rows of one table, decoded one row page at a time (see `Book.rows`).
#[pyclass(module = "openqbw", unsendable)]
struct TableRows {
    book: Py<Book>,
    cursor: openqbw_rs::page24::table::TableRows,
    page: std::collections::VecDeque<openqbw_rs::page24::table::Row>,
    rejected: Vec<Rejected>,
    warnings: Vec<ReadWarning>,
    done: bool,
}

#[pymethods]
impl TableRows {
    /// Rows skipped by a lenient read, once the iteration has ended. Always
    /// empty in strict mode.
    #[getter]
    fn rejected(&self) -> Vec<Rejected> {
        self.rejected.clone()
    }

    /// Conditions that apply to the whole read, in both modes.
    #[getter]
    fn warnings(&self) -> Vec<ReadWarning> {
        self.warnings.clone()
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        if self.page.is_empty() && !self.done {
            match self.book.get().inner.next_rows(&mut self.cursor) {
                Ok(Some(rows)) => self.page.extend(rows),
                Ok(None) => {
                    self.done = true;
                    self.rejected = rejections(py, self.cursor.rejected())?;
                }
                Err(e) => return Err(to_py_err(py, &e, None)),
            }
        }
        let Some(row) = self.page.pop_front() else { return Ok(None) };
        let d = PyDict::new(py);
        for (name, v) in &row {
            match v {
                Some(v) => d.set_item(&**name, value_to_py(py, v)?)?,
                None => d.set_item(&**name, py.None())?,
            }
        }
        Ok(Some(d.into_any().unbind()))
    }
}

/// Open a QuickBooks Enterprise 23/24 company file or its backup (.qbb).
///
/// Raises `OpenQBWIOError` (an `OSError`) when the file cannot be read and
/// `FormatError` when it is not a page store or a backup cannot be
/// unpacked. With `lenient=True`, rows and row pages that cannot be decoded
/// are skipped and reported instead of raising.
#[pyfunction]
#[pyo3(signature = (path, *, lenient = false))]
fn open_book(py: Python<'_>, path: PathBuf, lenient: bool) -> PyResult<Book> {
    let options = if lenient {
        ReadOptions::lenient()
    } else {
        ReadOptions::strict()
    };
    let inner = RsBook::open(&path, &options).map_err(|e| to_py_err(py, &e, Some(&path)))?;
    Ok(Book {
        path,
        options,
        inner,
    })
}

/// The native part of the `openqbw` package.
#[pymodule]
fn _openqbw(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_class::<Reader>()?;
    m.add_class::<Book>()?;
    m.add_class::<ScanReport>()?;
    m.add_class::<TableRows>()?;
    m.add_class::<Rejected>()?;
    m.add_class::<ReadWarning>()?;
    m.add_class::<LineItem>()?;
    m.add_class::<Transaction>()?;
    m.add_class::<Table>()?;
    m.add_class::<Index>()?;
    m.add_function(wrap_pyfunction!(open, m)?)?;
    m.add_function(wrap_pyfunction!(open_book, m)?)?;
    Ok(())
}
