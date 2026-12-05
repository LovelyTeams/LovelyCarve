//! Queries read page by page through one connection.
//!
//! A plugin takes the rows of a statement in pages. The statement stays open
//! between them: running it again for every page and skipping the rows already
//! delivered takes time that grows with the square of their number.

use lovelycarve_plugin::{
    services::wire::{SqliteQuery, SqliteRows, MAX_QUERY_ROWS},
    wire::MAX_FRAME_SIZE,
    Value,
};
use rusqlite::{
    types::{Value as SqlValue, ValueRef},
    Connection, Row, Rows, Statement,
};
use self_cell::{self_cell, MutBorrow};

/// Encoded bytes one page carries at most, unless a single row has more.
const PAGE_BYTES: usize = 4 * 1024 * 1024;
/// The largest row a reply can carry beside its other fields.
const ROW_BYTES: usize = MAX_FRAME_SIZE - 64 * 1024;
/// Queries one database keeps open; the one read longest ago makes way, and
/// runs again when it is continued.
const MAX_CURSORS: usize = 16;

pub(super) enum QueryError {
    ReadOnly,
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for QueryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

self_cell!(
    /// A statement and the rows still to be read from it.
    struct RunningStatement<'connection> {
        owner: MutBorrow<Statement<'connection>>,
        #[not_covariant]
        dependent: Rows,
    }
);

/// The next rows of a query.
pub(super) struct Page {
    pub rows: SqliteRows,
    /// Columns in which a value too large for a reply reads as NULL.
    pub oversized: Vec<String>,
}

/// A query with rows left.
struct Cursor<'connection> {
    sql: String,
    params: Vec<Value>,
    columns: Vec<String>,
    /// Rows read before the next page.
    delivered: u64,
    /// The first row of the next page: reading it told that there is one.
    ahead: Option<Vec<Value>>,
    /// Columns that had to leave out a value since the last page.
    oversized: Vec<usize>,
    statement: RunningStatement<'connection>,
}

type Cursors<'connection> = Vec<Cursor<'connection>>;

self_cell!(
    struct OpenConnection {
        owner: Connection,
        #[not_covariant]
        dependent: Cursors,
    }
);

/// A connection and the queries still being read through it.
pub(super) struct PagedConnection(OpenConnection);

// SAFETY: `Connection` is `Send`. The statements and rows are not, because they
// borrow it and it is not `Sync`; here they never leave the connection they
// belong to, so all of them move to another thread together.
unsafe impl Send for PagedConnection {}

impl PagedConnection {
    pub fn new(connection: Connection) -> Self {
        Self(OpenConnection::new(connection, |_| Cursors::new()))
    }

    pub fn connection(&self) -> &Connection {
        self.0.borrow_owner()
    }

    /// The page of rows `request` asks for: the next one of an open query, or
    /// the rows from `request.offset` on of a new one.
    pub fn page(&mut self, request: &SqliteQuery) -> Result<Page, QueryError> {
        self.0.with_dependent_mut(|connection, cursors| {
            let open = cursors.iter().position(|cursor| cursor.continues(request));
            let mut cursor = match open {
                Some(index) => cursors.remove(index),
                None => Cursor::open(connection, request)?,
            };
            let page = cursor.page(request.limit)?;
            if page.rows.more {
                if cursors.len() == MAX_CURSORS {
                    cursors.remove(0);
                }
                cursors.push(cursor);
            }
            Ok(page)
        })
    }
}

impl<'connection> Cursor<'connection> {
    fn open(
        connection: &'connection Connection,
        request: &SqliteQuery,
    ) -> Result<Self, QueryError> {
        let statement = connection.prepare(&request.sql)?;
        if !statement.readonly() {
            return Err(QueryError::ReadOnly);
        }
        let columns = statement
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let parameters: Vec<SqlValue> = request.params.iter().map(sql_parameter).collect();
        let mut statement = RunningStatement::try_new(MutBorrow::new(statement), |statement| {
            statement
                .borrow_mut()
                .query(rusqlite::params_from_iter(parameters))
        })?;
        for _ in 0..request.offset {
            if !statement.with_dependent_mut(|_, rows| rows.next().map(|row| row.is_some()))? {
                break;
            }
        }
        Ok(Self {
            sql: request.sql.clone(),
            params: request.params.clone(),
            columns,
            delivered: request.offset,
            ahead: None,
            oversized: Vec::new(),
            statement,
        })
    }

    fn continues(&self, request: &SqliteQuery) -> bool {
        self.delivered == request.offset && self.sql == request.sql && self.params == request.params
    }

    fn page(&mut self, limit: u64) -> rusqlite::Result<Page> {
        let limit = limit.clamp(1, MAX_QUERY_ROWS);
        let mut page = SqliteRows {
            columns: self.columns.clone(),
            rows: Vec::new(),
            more: false,
        };
        let mut bytes = 0;
        loop {
            let row = match self.ahead.take() {
                Some(row) => Some(row),
                None => self.next_row()?,
            };
            let Some(row) = row else {
                break;
            };
            bytes += row_bytes(&row);
            let full = page.rows.len() as u64 == limit || bytes > PAGE_BYTES;
            if full && !page.rows.is_empty() {
                self.ahead = Some(row);
                page.more = true;
                break;
            }
            page.rows.push(row);
        }
        self.delivered += page.rows.len() as u64;
        let mut oversized = std::mem::take(&mut self.oversized);
        oversized.sort_unstable();
        oversized.dedup();
        Ok(Page {
            rows: page,
            oversized: oversized
                .into_iter()
                .map(|column| self.columns[column].clone())
                .collect(),
        })
    }

    fn next_row(&mut self) -> rusqlite::Result<Option<Vec<Value>>> {
        let (columns, oversized) = (self.columns.len(), &mut self.oversized);
        self.statement.with_dependent_mut(|_, rows| {
            rows.next()?
                .map(|row| row_values(row, columns, oversized))
                .transpose()
        })
    }
}

/// The values of a row. One that leaves no room for the others in a reply
/// becomes NULL, and its column joins `oversized`.
fn row_values(
    row: &Row<'_>,
    columns: usize,
    oversized: &mut Vec<usize>,
) -> rusqlite::Result<Vec<Value>> {
    let mut room = ROW_BYTES;
    (0..columns)
        .map(|column| {
            let value = row.get_ref(column)?;
            let bytes = match value {
                ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes.len(),
                ValueRef::Null | ValueRef::Integer(_) | ValueRef::Real(_) => 0,
            };
            let Some(left) = room.checked_sub(bytes) else {
                oversized.push(column);
                return Ok(Value::Nil);
            };
            room = left;
            Ok(match value {
                ValueRef::Null => Value::Nil,
                ValueRef::Integer(number) => Value::from(number),
                ValueRef::Real(number) => Value::F64(number),
                ValueRef::Text(text) => match std::str::from_utf8(text) {
                    Ok(text) => Value::from(text),
                    Err(_) => Value::Binary(text.to_vec()),
                },
                ValueRef::Blob(blob) => Value::Binary(blob.to_vec()),
            })
        })
        .collect()
}

/// The bytes of a row's text and blobs; the other values count for nothing.
fn row_bytes(row: &[Value]) -> usize {
    row.iter()
        .map(|value| match value {
            Value::String(text) => text.as_bytes().len(),
            Value::Binary(bytes) => bytes.len(),
            Value::Nil
            | Value::Boolean(_)
            | Value::Integer(_)
            | Value::F32(_)
            | Value::F64(_)
            | Value::Array(_)
            | Value::Map(_)
            | Value::Ext(..) => 0,
        })
        .sum()
}

fn sql_parameter(value: &Value) -> SqlValue {
    match value {
        Value::Nil => SqlValue::Null,
        Value::Boolean(flag) => SqlValue::Integer(i64::from(*flag)),
        Value::Integer(number) => number.as_i64().map_or(SqlValue::Null, SqlValue::Integer),
        Value::F32(number) => SqlValue::Real(f64::from(*number)),
        Value::F64(number) => SqlValue::Real(*number),
        Value::String(text) => SqlValue::Text(text.as_str().unwrap_or_default().to_owned()),
        Value::Binary(bytes) => SqlValue::Blob(bytes.clone()),
        Value::Array(_) | Value::Map(_) | Value::Ext(..) => SqlValue::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(sql: &str, params: Vec<Value>, offset: u64, limit: u64) -> SqliteQuery {
        SqliteQuery {
            handle: String::new(),
            sql: sql.to_owned(),
            params,
            offset,
            limit,
        }
    }

    fn numbers(page: &Page) -> Vec<i64> {
        page.rows
            .rows
            .iter()
            .map(|row| row[0].as_i64().expect("number"))
            .collect()
    }

    /// Every row a query delivers page by page, with `between` run before each
    /// page but the first.
    fn all_rows(
        connection: &mut PagedConnection,
        sql: &str,
        mut between: impl FnMut(&mut PagedConnection),
    ) -> Vec<i64> {
        let mut rows = Vec::new();
        loop {
            let Ok(page) = connection.page(&request(sql, Vec::new(), rows.len() as u64, 7)) else {
                panic!("{sql}: page after {} rows", rows.len());
            };
            rows.extend(numbers(&page));
            if !page.rows.more {
                return rows;
            }
            between(connection);
        }
    }

    #[test]
    fn pages_continue_their_query_whatever_runs_between_them() {
        let connection = Connection::open_in_memory().expect("database");
        connection
            .execute_batch(
                "CREATE TABLE item(id INTEGER);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 50)
                 INSERT INTO item SELECT i FROM n;",
            )
            .expect("rows");
        let mut paged = PagedConnection::new(connection);
        let ascending = "SELECT id FROM item ORDER BY id";
        let expected: Vec<i64> = (1..=50).collect();
        assert_eq!(all_rows(&mut paged, ascending, |_| {}), expected);

        // Another query over several pages, and one per row of the first.
        let nested = all_rows(&mut paged, ascending, |paged| {
            let descending = all_rows(paged, "SELECT id FROM item ORDER BY id DESC", |_| {});
            assert_eq!(descending.len(), 50);
            let Ok(page) = paged.page(&request(
                "SELECT count(*) FROM item WHERE id > ?",
                vec![Value::from(40)],
                0,
                10,
            )) else {
                panic!("lookup");
            };
            assert_eq!(numbers(&page), vec![10]);
        });
        assert_eq!(nested, expected);

        // Queries abandoned half way make room; one of them can still go on.
        for index in 0..2 * MAX_CURSORS as i64 {
            let sql = "SELECT id FROM item WHERE id > ? ORDER BY id";
            let Ok(page) = paged.page(&request(sql, vec![Value::from(index)], 0, 1)) else {
                panic!("abandoned query {index}");
            };
            assert!(page.rows.more);
        }
        let Ok(page) = paged.page(&request(
            "SELECT id FROM item WHERE id > ? ORDER BY id",
            vec![Value::from(0)],
            1,
            2,
        )) else {
            panic!("continued query");
        };
        assert_eq!(numbers(&page), vec![2, 3]);
        assert!(matches!(
            paged.page(&request("DELETE FROM item", Vec::new(), 0, 1)),
            Err(QueryError::ReadOnly)
        ));
    }

    #[test]
    fn a_value_too_large_to_send_costs_only_itself() {
        let connection = Connection::open_in_memory().expect("database");
        connection
            .execute_batch(
                "CREATE TABLE item(id INTEGER, body BLOB, tail BLOB);
                 INSERT INTO item VALUES
                     (1, zeroblob(3000000), NULL),
                     (2, zeroblob(9000000), x'02'),
                     (3, zeroblob(3000000), zeroblob(6000000)),
                     (4, x'04', NULL);",
            )
            .expect("rows");
        let mut paged = PagedConnection::new(connection);
        let mut found = Vec::new();
        let mut oversized = Vec::new();
        loop {
            let sql = "SELECT id, body, tail FROM item ORDER BY id";
            let offset = found.len() as u64;
            let Ok(page) = paged.page(&request(sql, Vec::new(), offset, 1000)) else {
                panic!("page after {offset} rows");
            };
            assert!(
                page.rows
                    .rows
                    .iter()
                    .map(|row| row_bytes(row))
                    .sum::<usize>()
                    <= ROW_BYTES
            );
            oversized.extend(page.oversized);
            found.extend(page.rows.rows.iter().map(|row| {
                let bytes = |value: &Value| value.as_slice().map(<[u8]>::len);
                (row[0].as_i64(), bytes(&row[1]), bytes(&row[2]))
            }));
            if !page.rows.more {
                break;
            }
        }
        assert_eq!(
            found,
            vec![
                (Some(1), Some(3_000_000), None),
                (Some(2), None, Some(1)),
                (Some(3), Some(3_000_000), None),
                (Some(4), Some(1), None),
            ]
        );
        assert_eq!(oversized, vec!["body", "tail"]);
    }
}
