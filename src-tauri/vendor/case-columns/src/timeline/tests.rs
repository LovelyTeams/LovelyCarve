//! Segments built from generated events, every query compared with a naive
//! evaluation of the same events.

use std::ops::ControlFlow;

use super::*;
use crate::civil::{bucket_key, BucketUnit};
use crate::text::TextMatcher;

/// A small deterministic generator.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

const APPS: [&str; 3] = ["part:0", "part:2", "org.demo"];
const DIRS: [&str; 4] = ["/Windows/System32/", "/Users/Alice/", "/", "plain "];

fn events(seed: u64, count: usize) -> Vec<Event> {
    let mut random = Lcg(seed);
    (0..count)
        .map(|index| {
            let app = APPS[random.below(3) as usize];
            Event {
                // Few distinct times, so ties across segments are common.
                time: 1_600_000_000 + random.below(40) as i64 * 3_600 * 7,
                from_app: app.to_owned(),
                data_type: if app == "org.demo" { 2 } else { 1 },
                tl_flag: ["修改", "login", ""][random.below(3) as usize].to_owned(),
                tid: if app == "org.demo" {
                    "run_1".to_owned()
                } else {
                    String::new()
                },
                deleted: random.below(5) == 0,
                oid: format!("ntfs:{app}:{index}"),
                content: format!(
                    "{}{}_{index}.dat",
                    DIRS[random.below(4) as usize],
                    ["Config", "system32", "notes"][random.below(3) as usize]
                ),
                extra: if random.below(4) == 0 {
                    format!("{{\"n\":{index}}}")
                } else {
                    String::new()
                },
            }
        })
        .collect()
}

fn build(events: &[Event]) -> Segment {
    let mut builder = SegmentBuilder::new(b"meta".to_vec());
    for event in events {
        builder
            .push(&EventFields {
                time: event.time,
                from_app: &event.from_app,
                data_type: event.data_type,
                tl_flag: &event.tl_flag,
                tid: &event.tid,
                deleted: event.deleted,
                oid: &event.oid,
                content: &event.content,
                extra: &event.extra,
            })
            .unwrap();
    }
    let segment = builder.finish(&|| false).unwrap().into_segment().unwrap();
    segment.verify().unwrap();
    segment
}

/// The events of every segment in merged order: (time, segment, arrival).
fn merged(parts: &[Vec<Event>]) -> Vec<(usize, Event)> {
    let mut all: Vec<(i64, usize, usize, Event)> = parts
        .iter()
        .enumerate()
        .flat_map(|(segment, events)| {
            events
                .iter()
                .enumerate()
                .map(move |(arrival, event)| (event.time, segment, arrival, event.clone()))
        })
        .collect();
    all.sort_by_key(|(time, segment, arrival, _)| (*time, *segment, *arrival));
    all.into_iter()
        .map(|(_, segment, _, event)| (segment, event))
        .collect()
}

fn naive_keeps(event: &Event, filter: &Filter<'_>, needle: Option<&str>) -> bool {
    filter.start.is_none_or(|start| event.time >= start)
        && filter.end.is_none_or(|end| event.time <= end)
        && filter
            .groups
            .is_none_or(|accept| accept(&event.from_app, event.data_type))
        && needle.is_none_or(|needle| {
            event
                .content
                .to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase())
        })
        && (filter.include_deleted || !event.deleted)
}

#[test]
fn events_read_back_in_time_order() {
    let events = events(1, 300);
    let segment = build(&events);
    assert_eq!(segment.meta(), b"meta");
    assert_eq!(segment.row_count(), 300);
    let expected = merged(std::slice::from_ref(&events));
    for (row, (_, event)) in expected.iter().enumerate() {
        assert_eq!(&segment.event(row as u32).unwrap(), event);
    }
    let rows: u64 = segment
        .classes()
        .unwrap()
        .iter()
        .map(|class| class.rows)
        .sum();
    assert_eq!(rows, 300);
}

#[test]
fn selections_agree_with_a_naive_evaluation() {
    let parts = vec![events(2, 400), events(3, 250), Vec::new(), events(4, 90)];
    let segments: Vec<Segment> = parts.iter().map(|events| build(events)).collect();
    let segment_refs: Vec<&Segment> = segments.iter().collect();
    let all = merged(&parts);
    let only_files = |app: &str, data_type: i32| app != "org.demo" && data_type == 1;
    let matcher = TextMatcher::new("SYSTEM32").unwrap();
    let slash = TextMatcher::new("e/sys").unwrap();
    let cases: Vec<(Filter<'_>, Option<&str>)> = vec![
        (Filter::default(), None),
        (
            Filter {
                include_deleted: true,
                ..Filter::default()
            },
            None,
        ),
        (
            Filter {
                start: Some(1_600_000_000 + 3_600 * 7 * 5),
                end: Some(1_600_000_000 + 3_600 * 7 * 20),
                include_deleted: true,
                ..Filter::default()
            },
            None,
        ),
        (
            Filter {
                groups: Some(&only_files),
                ..Filter::default()
            },
            None,
        ),
        (
            Filter {
                text: Some(&matcher),
                ..Filter::default()
            },
            Some("SYSTEM32"),
        ),
        (
            // A match across the directory and the file name.
            Filter {
                text: Some(&slash),
                include_deleted: true,
                ..Filter::default()
            },
            Some("e/sys"),
        ),
    ];
    for (filter, needle) in cases {
        let selection = Selection::new(&segment_refs, &filter).unwrap();
        let expected: Vec<&(usize, Event)> = all
            .iter()
            .filter(|(_, event)| naive_keeps(event, &filter, needle))
            .collect();
        assert_eq!(selection.total(), expected.len() as u64);
        let resolve = |rows: Vec<(usize, u32)>| -> Vec<(usize, Event)> {
            rows.into_iter()
                .map(|(segment, row)| (segment, segments[segment].event(row).unwrap()))
                .collect()
        };
        for (skip, limit) in [
            (0, 7),
            (3, 50),
            (expected.len() as u64 / 2, 33),
            (expected.len() as u64, 5),
        ] {
            let page = resolve(selection.page(skip, limit, true).unwrap());
            let wanted: Vec<(usize, Event)> = expected
                .iter()
                .skip(skip as usize)
                .take(limit as usize)
                .map(|item| (*item).clone())
                .collect();
            assert_eq!(page, wanted, "ascending page {skip}+{limit}");
            let page = resolve(selection.page(skip, limit, false).unwrap());
            let wanted: Vec<(usize, Event)> = expected
                .iter()
                .rev()
                .skip(skip as usize)
                .take(limit as usize)
                .map(|item| (*item).clone())
                .collect();
            assert_eq!(page, wanted, "descending page {skip}+{limit}");
        }
        let mut walked = Vec::new();
        selection
            .visit(true, &mut |segment, row| {
                walked.push((segment, row));
                Ok(ControlFlow::Continue(()))
            })
            .unwrap();
        let everything: Vec<(usize, Event)> = expected.iter().map(|item| (*item).clone()).collect();
        assert_eq!(resolve(walked), everything);
        let mut backwards = Vec::new();
        selection
            .visit(false, &mut |segment, row| {
                backwards.push((segment, row));
                Ok(ControlFlow::Continue(()))
            })
            .unwrap();
        let reversed: Vec<(usize, Event)> = everything.iter().rev().cloned().collect();
        assert_eq!(resolve(backwards), reversed);
        for (unit, offset) in [
            (BucketUnit::Day, 8),
            (BucketUnit::Hour, -5),
            (BucketUnit::Year, 0),
        ] {
            let mut naive = std::collections::BTreeMap::new();
            for (_, event) in &expected {
                if let Some(key) = bucket_key(event.time, offset, unit) {
                    *naive.entry(key).or_insert(0u64) += 1;
                }
            }
            assert_eq!(
                selection.buckets(unit, offset).unwrap(),
                naive.into_iter().collect::<Vec<_>>()
            );
        }
    }

    let mut groups = std::collections::BTreeMap::new();
    for (_, event) in &all {
        *groups
            .entry((event.from_app.clone(), event.data_type))
            .or_insert(0u64) += 1;
    }
    let groups: Vec<(String, i32, u64)> = groups
        .into_iter()
        .map(|((app, data_type), rows)| (app, data_type, rows))
        .collect();
    assert_eq!(group_counts(&segment_refs).unwrap(), groups);
    let times: Vec<i64> = all.iter().map(|(_, event)| event.time).collect();
    assert_eq!(
        time_range(&segment_refs).unwrap(),
        Some((*times.iter().min().unwrap(), *times.iter().max().unwrap()))
    );
}

#[test]
fn an_empty_segment_answers_empty() {
    let segment = build(&[]);
    let selection = Selection::new(&[&segment], &Filter::default()).unwrap();
    assert_eq!(selection.total(), 0);
    assert_eq!(selection.page(0, 10, false).unwrap(), Vec::new());
    assert_eq!(time_range(&[&segment]).unwrap(), None);
    assert_eq!(group_counts(&[&segment]).unwrap(), Vec::new());
}

#[test]
fn damaged_segments_fail_their_check() {
    let events = events(5, 50);
    let mut builder = SegmentBuilder::new(Vec::new());
    for event in &events {
        builder
            .push(&EventFields {
                time: event.time,
                from_app: &event.from_app,
                data_type: event.data_type,
                tl_flag: &event.tl_flag,
                tid: &event.tid,
                deleted: event.deleted,
                oid: &event.oid,
                content: &event.content,
                extra: &event.extra,
            })
            .unwrap();
    }
    let bytes = builder.finish(&|| false).unwrap().to_bytes().unwrap();
    let spans = crate::file::ColumnFile::from_bytes(bytes.clone(), &KIND)
        .unwrap()
        .section_spans();
    // The first and last byte of every section, a header byte and a table
    // byte: opening or the full check fails.
    let mut places: Vec<usize> = spans
        .iter()
        .flat_map(|&(offset, len)| [offset, offset + len - 1])
        .collect();
    places.extend([20, bytes.len() - 5]);
    for at in places {
        let mut damaged = bytes.clone();
        damaged[at] ^= 0x5A;
        let checked = Segment::from_bytes(damaged).and_then(|segment| segment.verify());
        assert!(checked.is_err(), "byte {at}");
    }
}
