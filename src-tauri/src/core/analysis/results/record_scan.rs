//! Scans of one run's records of a type.
//!
//! Sorting, filtering or counting values visits every record a query is about, and SQLite runs one
//! statement on one thread. The record ids of a large type are therefore cut into ranges and several
//! connections work through them at once, each with the same statement over its range; what the
//! ranges return is put together in the order the statement asks for. The scans read only the
//! columns they need: a page first finds the record ids it shows and only then reads those records.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use anyhow::Context;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use super::record_store::table_name;

/// Records from which a scan is worth several connections.
const PARALLEL_FROM: i64 = if cfg!(test) { 40 } else { 20_000 };
/// Most connections one scan uses.
const MAX_CONNECTIONS: usize = 8;
/// Ranges per connection: the records of other runs lie between, so equal ranges hold unequal
/// numbers of records.
const RANGES_PER_CONNECTION: usize = 4;
/// Most records the ranges of a sorted page return to merge. A page deeper than that is read by one
/// statement, which holds no more than the page.
const MERGED_RECORDS: u64 = if cfg!(test) { 4_000 } else { 200_000 };

/// One run's records of one type, narrowed by a filter.
pub(super) struct RecordScan<'a> {
    connection: &'a Connection,
    /// `FROM … WHERE …`, over `r` (`record`) and `t` (the type's table).
    source: String,
    /// The values of `source`: run id, type id and those of the filter.
    parameters: Vec<Value>,
    /// The record ids of the run and type, ascending.
    ranges: Vec<IdRange>,
}

/// Record ids from the first to the second, both included.
type IdRange = (i64, i64);

/// Records of one value of a column.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Group {
    pub value: Value,
    pub count: u64,
    /// Those of them a caller's marker counts.
    pub marked: u64,
}

impl<'a> RecordScan<'a> {
    /// The records of `run_id` and `type_id` that `filter` (`AND …` over `r` and `t`) keeps.
    /// `parameters` binds `?1` (the run id), `?2` (the type id), then the filter's values.
    pub(super) fn new(
        connection: &'a Connection,
        type_id: i64,
        filter: &str,
        parameters: Vec<Value>,
    ) -> anyhow::Result<Self> {
        let scope = rusqlite::params_from_iter(parameters.iter().take(2));
        let bounds: Option<(Option<i64>, Option<i64>)> = connection
            .query_row(
                "SELECT (SELECT MIN(record_id) FROM record WHERE run_id = ?1 AND type_id = ?2),
                        (SELECT MAX(record_id) FROM record WHERE run_id = ?1 AND type_id = ?2)",
                scope,
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let ranges = match bounds {
            Some((Some(low), Some(high))) => {
                let records: i64 = connection
                    .query_row(
                        "SELECT record_count FROM run_type WHERE run_id = ?1 AND type_id = ?2",
                        rusqlite::params_from_iter(parameters.iter().take(2)),
                        |row| row.get(0),
                    )
                    .optional()?
                    .unwrap_or_default();
                cut(low, high, records)
            }
            _ => Vec::new(),
        };
        Ok(Self {
            connection,
            source: format!(
                "FROM record r JOIN {} t ON t.record_id = r.record_id
                 WHERE r.run_id = ?1 AND r.type_id = ?2{filter}",
                table_name(type_id)
            ),
            parameters,
            ranges,
        })
    }

    /// Runs `select … source … AND the range, rest` on every range, several at a time, and returns
    /// the results in range order.
    fn scan<T: Send>(
        &self,
        select: &str,
        rest: &str,
        read: impl Fn(&mut rusqlite::Rows<'_>) -> anyhow::Result<T> + Sync,
    ) -> anyhow::Result<Vec<T>> {
        let first = self.parameters.len() + 1;
        let sql = format!(
            "SELECT {select} {} AND r.record_id BETWEEN ?{first} AND ?{} {rest}",
            self.source,
            first + 1
        );
        // The connection of the scan stays on this thread; the others open their own.
        let parameters = &self.parameters;
        let work = |connection: &Connection, range: &IdRange| -> anyhow::Result<T> {
            let bounds = [Value::Integer(range.0), Value::Integer(range.1)];
            let mut statement = connection.prepare_cached(&sql)?;
            let mut rows = statement.query(rusqlite::params_from_iter(
                parameters.iter().chain(bounds.iter()),
            ))?;
            read(&mut rows)
        };
        in_parallel(self.connection, &self.ranges, work)
    }

    /// How many records the filter keeps.
    pub(super) fn count(&self) -> anyhow::Result<u64> {
        let counts = self.scan("COUNT(*)", "", |rows| {
            let row = rows.next()?.context("a count without a row")?;
            Ok(u64::try_from(row.get::<_, i64>(0)?).unwrap_or_default())
        })?;
        Ok(counts.into_iter().sum())
    }

    /// The ids of one page of the records the filter keeps, and how many it keeps. Records are in
    /// emission order, or by `order` (a column of `r` or `t`) with ties in emission order.
    /// `total` is the number of records when it is known without a filter.
    pub(super) fn page(
        &self,
        order: Option<&str>,
        descending: bool,
        skip: u64,
        limit: u64,
        total: Option<u64>,
    ) -> anyhow::Result<(Vec<i64>, u64)> {
        match order {
            None => self.page_by_id(descending, skip, limit, total),
            Some(column) => self.page_by_column(column, descending, skip, limit, total),
        }
    }

    fn page_by_id(
        &self,
        descending: bool,
        skip: u64,
        limit: u64,
        total: Option<u64>,
    ) -> anyhow::Result<(Vec<i64>, u64)> {
        if let Some(total) = total {
            return Ok((self.ids_by_index(descending, skip, limit, total)?, total));
        }
        // Every match is counted, so its id is read along.
        let matches = self.scan("r.record_id", "ORDER BY r.record_id", |rows| {
            let mut ids = Vec::new();
            while let Some(row) = rows.next()? {
                ids.push(row.get::<_, i64>(0)?);
            }
            Ok(ids)
        })?;
        let total: u64 = matches.iter().map(|ids| ids.len() as u64).sum();
        let mut ids = matches.concat();
        if descending {
            ids.reverse();
        }
        Ok((window(&ids, skip, limit), total))
    }

    /// The ids of one page of all records, read from the index on them.
    fn ids_by_index(
        &self,
        descending: bool,
        skip: u64,
        limit: u64,
        total: u64,
    ) -> anyhow::Result<Vec<i64>> {
        // A page past the middle is read from the other end, in the opposite order.
        let end = skip.saturating_add(limit).min(total);
        let from_end = skip > total / 2;
        let (skip, limit, descending) = if from_end {
            (total - end, end.saturating_sub(skip), !descending)
        } else {
            (skip, end.saturating_sub(skip), descending)
        };
        let direction = if descending { "DESC" } else { "ASC" };
        let mut statement = self.connection.prepare(&format!(
            "SELECT record_id FROM record WHERE run_id = ?1 AND type_id = ?2
             ORDER BY record_id {direction} LIMIT {limit} OFFSET {skip}"
        ))?;
        let mut ids = statement
            .query_map(
                rusqlite::params_from_iter(self.parameters.iter().take(2)),
                |row| row.get(0),
            )?
            .collect::<Result<Vec<i64>, _>>()?;
        if from_end {
            ids.reverse();
        }
        Ok(ids)
    }

    fn page_by_column(
        &self,
        column: &str,
        descending: bool,
        skip: u64,
        limit: u64,
        total: Option<u64>,
    ) -> anyhow::Result<(Vec<i64>, u64)> {
        let total = match total {
            Some(total) => total,
            None => self.count()?,
        };
        let end = skip.saturating_add(limit).min(total);
        if skip >= end {
            return Ok((Vec::new(), total));
        }
        // A page past the middle is read from the other end, in the opposite order.
        let from_end = skip > total / 2;
        let (skip, end, descending) = if from_end {
            (total - end, total - skip, !descending)
        } else {
            (skip, end, descending)
        };
        let direction = if descending { "DESC" } else { "ASC" };
        let order = format!("ORDER BY {column} {direction}, r.record_id {direction}");
        let mut ids = if end.saturating_mul(self.ranges.len() as u64) > MERGED_RECORDS {
            self.ids_by_statement(&order, skip, end - skip)?
        } else {
            // Each range returns its first `end` records; the page is among them.
            let heads = self.scan(
                &format!("{column}, r.record_id"),
                &format!("{order} LIMIT {end}"),
                |rows| {
                    let mut head = Vec::new();
                    while let Some(row) = rows.next()? {
                        head.push((row.get::<_, Value>(0)?, row.get::<_, i64>(1)?));
                    }
                    Ok(head)
                },
            )?;
            merge(heads, descending, end)
                .into_iter()
                .skip(usize::try_from(skip).unwrap_or(usize::MAX))
                .collect()
        };
        if from_end {
            ids.reverse();
        }
        Ok((ids, total))
    }

    /// The ids of one page in `order`, read by one statement.
    fn ids_by_statement(&self, order: &str, skip: u64, limit: u64) -> anyhow::Result<Vec<i64>> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT r.record_id {} {order} LIMIT {limit} OFFSET {skip}",
            self.source
        ))?;
        let ids = statement
            .query_map(rusqlite::params_from_iter(self.parameters.iter()), |row| {
                row.get(0)
            })?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }

    /// The records the filter keeps by the value of `key` (an expression over `t`), each group with
    /// its number of records for which `marked` is 1. Groups are in no order.
    ///
    /// The values are counted here: `GROUP BY` builds a temporary table for every range, and as
    /// measured it takes as long on several connections as on one.
    pub(super) fn groups(&self, key: &str, marked: &str) -> anyhow::Result<Vec<Group>> {
        let parts = self.scan(&format!("{key}, {marked}"), "", |rows| {
            let mut tallies = Tallies::default();
            while let Some(row) = rows.next()? {
                let marked = row.get::<_, Option<i64>>(1)? == Some(1);
                tallies.add(row.get_ref(0)?, marked);
            }
            Ok(tallies)
        })?;
        let mut tallies = Tallies::default();
        for part in parts {
            tallies.merge(part);
        }
        Ok(tallies.into_groups())
    }
}

/// Records and marked records per value.
#[derive(Default)]
struct Tallies {
    /// Text values, looked up without copying them.
    texts: HashMap<String, (u64, u64)>,
    others: HashMap<GroupValue, (u64, u64)>,
}

impl Tallies {
    fn add(&mut self, value: ValueRef<'_>, marked: bool) {
        let other = match value {
            ValueRef::Text(text) => {
                let text = String::from_utf8_lossy(text);
                let tally = match self.texts.get_mut(text.as_ref()) {
                    Some(tally) => tally,
                    None => self.texts.entry(text.into_owned()).or_default(),
                };
                tally.0 += 1;
                tally.1 += u64::from(marked);
                return;
            }
            ValueRef::Null => Value::Null,
            ValueRef::Integer(number) => Value::Integer(number),
            ValueRef::Real(number) => Value::Real(number),
            ValueRef::Blob(bytes) => Value::Blob(bytes.to_vec()),
        };
        let tally = self.others.entry(GroupValue(other)).or_default();
        tally.0 += 1;
        tally.1 += u64::from(marked);
    }

    fn merge(&mut self, other: Self) {
        for (value, (count, marked)) in other.texts {
            let tally = self.texts.entry(value).or_default();
            tally.0 += count;
            tally.1 += marked;
        }
        for (value, (count, marked)) in other.others {
            let tally = self.others.entry(value).or_default();
            tally.0 += count;
            tally.1 += marked;
        }
    }

    fn into_groups(self) -> Vec<Group> {
        self.texts
            .into_iter()
            .map(|(text, tally)| (Value::Text(text), tally))
            .chain(
                self.others
                    .into_iter()
                    .map(|(value, tally)| (value.0, tally)),
            )
            .map(|(value, (count, marked))| Group {
                value,
                count,
                marked,
            })
            .collect()
    }
}

/// The `limit` groups with the most records, most first and equal ones by value, and whether there
/// are more.
pub(super) fn largest(mut groups: Vec<Group>, limit: usize) -> (Vec<Group>, bool) {
    let by_count = |left: &Group, right: &Group| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| value_order(&left.value, &right.value))
    };
    let more = groups.len() > limit;
    if more {
        groups.select_nth_unstable_by(limit, by_count);
        groups.truncate(limit);
    }
    groups.sort_unstable_by(by_count);
    (groups, more)
}

fn window(ids: &[i64], skip: u64, limit: u64) -> Vec<i64> {
    let start = usize::try_from(skip).unwrap_or(usize::MAX).min(ids.len());
    let end = start.saturating_add(usize::try_from(limit).unwrap_or(usize::MAX));
    ids[start..end.min(ids.len())].to_vec()
}

/// Record ids from `low` to `high` as ranges: one for few records.
fn cut(low: i64, high: i64, records: i64) -> Vec<IdRange> {
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    if records < PARALLEL_FROM || threads < 2 {
        return vec![(low, high)];
    }
    let pieces = (threads.min(MAX_CONNECTIONS) * RANGES_PER_CONNECTION) as i128;
    let width = i128::from(high) - i128::from(low) + 1;
    (0..pieces)
        .filter_map(|piece| {
            let start = i128::from(low) + width * piece / pieces;
            let end = i128::from(low) + width * (piece + 1) / pieces - 1;
            (start <= end).then_some((start as i64, end as i64))
        })
        .collect()
}

/// Works through `ranges` on the given connection and on up to [`MAX_CONNECTIONS`] more, and
/// returns the results in range order.
fn in_parallel<T: Send>(
    connection: &Connection,
    ranges: &[IdRange],
    work: impl Fn(&Connection, &IdRange) -> anyhow::Result<T> + Sync,
) -> anyhow::Result<Vec<T>> {
    let path = match connection.path().filter(|path| !path.is_empty()) {
        Some(path) if ranges.len() > 1 => path,
        _ => return ranges.iter().map(|range| work(connection, range)).collect(),
    };
    let next = AtomicUsize::new(0);
    let run = |connection: &Connection| -> anyhow::Result<Vec<(usize, T)>> {
        let mut done = Vec::new();
        loop {
            let index = next.fetch_add(1, AtomicOrdering::Relaxed);
            let Some(range) = ranges.get(index) else {
                return Ok(done);
            };
            done.push((index, work(connection, range)?));
        }
    };
    let helpers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_CONNECTIONS)
        .min(ranges.len())
        - 1;
    let mut done = std::thread::scope(|scope| -> anyhow::Result<Vec<(usize, T)>> {
        let handles: Vec<_> = (0..helpers)
            .map(|_| {
                scope.spawn(|| match sibling(path) {
                    Ok(connection) => run(&connection),
                    // The other connections take the ranges this one would have.
                    Err(error) => {
                        tracing::debug!("record scan on fewer connections: {error:#}");
                        Ok(Vec::new())
                    }
                })
            })
            .collect();
        let mut done = run(connection)?;
        for handle in handles {
            let part = match handle.join() {
                Ok(part) => part?,
                Err(panic) => std::panic::resume_unwind(panic),
            };
            done.extend(part);
        }
        Ok(done)
    })?;
    done.sort_unstable_by_key(|(index, _)| *index);
    Ok(done.into_iter().map(|(_, result)| result).collect())
}

/// Another reader of the database file at `path`, which is open already.
fn sibling(path: &str) -> anyhow::Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open {path} again"))?;
    connection.busy_timeout(std::time::Duration::from_secs(60))?;
    Ok(connection)
}

/// The first `count` ids of sorted lists as one list in the same order.
fn merge(lists: Vec<Vec<(Value, i64)>>, descending: bool, count: u64) -> Vec<i64> {
    let mut cursors = vec![0usize; lists.len()];
    let wanted = usize::try_from(count).unwrap_or(usize::MAX);
    let mut merged = Vec::new();
    while merged.len() < wanted {
        let mut best: Option<usize> = None;
        for (list, records) in lists.iter().enumerate() {
            let Some(candidate) = records.get(cursors[list]) else {
                continue;
            };
            let before = match best {
                None => true,
                Some(held) => {
                    let order = record_order(candidate, &lists[held][cursors[held]]);
                    if descending {
                        order == Ordering::Greater
                    } else {
                        order == Ordering::Less
                    }
                }
            };
            if before {
                best = Some(list);
            }
        }
        let Some(list) = best else {
            break;
        };
        merged.push(lists[list][cursors[list]].1);
        cursors[list] += 1;
    }
    merged
}

fn record_order(left: &(Value, i64), right: &(Value, i64)) -> Ordering {
    value_order(&left.0, &right.0).then(left.1.cmp(&right.1))
}

/// The order SQLite sorts column values in: `NULL`, numbers, text by its bytes, blobs.
fn value_order(left: &Value, right: &Value) -> Ordering {
    let class = |value: &Value| match value {
        Value::Null => 0,
        Value::Integer(_) | Value::Real(_) => 1,
        Value::Text(_) => 2,
        Value::Blob(_) => 3,
    };
    class(left)
        .cmp(&class(right))
        .then_with(|| match (left, right) {
            (Value::Integer(left), Value::Integer(right)) => left.cmp(right),
            // No column holds NaN: SQLite stores it as NULL.
            (Value::Real(left), Value::Real(right)) => {
                left.partial_cmp(right).unwrap_or(Ordering::Equal)
            }
            (Value::Integer(left), Value::Real(right)) => integer_real(*left, *right),
            (Value::Real(left), Value::Integer(right)) => integer_real(*right, *left).reverse(),
            (Value::Text(left), Value::Text(right)) => left.as_bytes().cmp(right.as_bytes()),
            (Value::Blob(left), Value::Blob(right)) => left.cmp(right),
            _ => Ordering::Equal,
        })
}

/// An integer against a real, without rounding either.
fn integer_real(integer: i64, real: f64) -> Ordering {
    if real < -9_223_372_036_854_775_808.0 {
        return Ordering::Greater;
    }
    if real >= 9_223_372_036_854_775_808.0 {
        return Ordering::Less;
    }
    let whole = real as i64;
    integer
        .cmp(&whole)
        .then_with(|| (whole as f64).partial_cmp(&real).unwrap_or(Ordering::Equal))
}

/// A column value as SQLite groups it: two values are one group when neither sorts before the
/// other, so `1` and `1.0` are.
struct GroupValue(Value);

impl PartialEq for GroupValue {
    fn eq(&self, other: &Self) -> bool {
        value_order(&self.0, &other.0) == Ordering::Equal
    }
}

impl Eq for GroupValue {}

impl Hash for GroupValue {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &self.0 {
            Value::Null => 0u8.hash(state),
            Value::Integer(number) => number.hash(state),
            // A real equal to an integer hashes as it does.
            Value::Real(number) if *number as i64 as f64 == *number => {
                (*number as i64).hash(state);
            }
            Value::Real(number) => number.to_bits().hash(state),
            Value::Text(text) => text.hash(state),
            Value::Blob(bytes) => bytes.hash(state),
        }
    }
}

#[cfg(test)]
mod reference_tests;
