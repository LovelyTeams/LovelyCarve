use std::sync::Arc;

use super::*;
use crate::core::common::error::{code_of, ErrorCode};

const CUSTOM: &[u8] = include_bytes!("../../../../test_data/evtx/custom.evtx");
const CUSTOM_WINDOWS: &str = include_str!("../../../../test_data/evtx/custom.windows.jsonl");
const CLASSIC: &[u8] = include_bytes!("../../../../test_data/evtx/classic.evtx");
const CLASSIC_WINDOWS: &str = include_str!("../../../../test_data/evtx/classic.windows.jsonl");

fn open(bytes: &[u8]) -> EvtxLog {
    EvtxLog::open(Arc::from(bytes.to_vec().into_boxed_slice())).expect("fixture opens")
}

/// What Windows' own XML says of each event: record ID, event ID, level,
/// provider and keywords.
fn windows_fields(jsonl: &str) -> Vec<(u64, Option<u32>, Option<u8>, Option<String>, u64)> {
    jsonl
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let event: serde_json::Value = serde_json::from_str(line).expect("oracle line is JSON");
            let text = |key: &str| event[key].as_str().map(str::to_owned);
            (
                text("event_record_id")
                    .and_then(|id| id.parse().ok())
                    .unwrap_or_default(),
                text("event_id").and_then(|id| id.parse().ok()),
                text("level").and_then(|level| level.parse().ok()),
                text("provider"),
                text("keywords")
                    .and_then(|keywords| {
                        u64::from_str_radix(keywords.trim_start_matches("0x"), 16).ok()
                    })
                    .unwrap_or_default(),
            )
        })
        .collect()
}

fn indexed_fields(log: &EvtxLog) -> Vec<(u64, Option<u32>, Option<u8>, Option<String>, u64)> {
    log.entries
        .iter()
        .filter(|entry| !entry.recovered())
        .map(|entry| {
            (
                entry.record_id,
                entry.event_id,
                entry.level,
                log.provider_name(entry).map(str::to_owned),
                entry.keywords,
            )
        })
        .collect()
}

#[test]
fn index_matches_what_windows_reports() {
    for (bytes, oracle) in [(CUSTOM, CUSTOM_WINDOWS), (CLASSIC, CLASSIC_WINDOWS)] {
        let log = open(bytes);
        assert_eq!(indexed_fields(&log), windows_fields(oracle));
        assert_eq!(log.digest().failed, 0);
        assert_eq!(log.digest().warnings, Vec::<String>::new());
    }
}

/// Compares the index of every `<name>.evtx` in `EVTX_ORACLE_DIR` with
/// Windows' own XML for its events in `<name>.xml` (one `Event` element per
/// event, as `Get-WinEvent -Path <name>.evtx -Oldest | % ToXml` writes them).
/// Without the variable there is nothing to compare.
#[test]
fn index_matches_windows_on_external_logs() {
    let Some(directory) = std::env::var_os("EVTX_ORACLE_DIR") else {
        return;
    };
    let mut compared = 0usize;
    for entry in std::fs::read_dir(directory).expect("oracle directory lists") {
        let path = entry.expect("oracle entry").path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("evtx") {
            continue;
        }
        let rendered = std::fs::read_to_string(path.with_extension("xml"))
            .expect("Windows rendering beside the log");
        let mut expected: Vec<_> = rendered
            .split("<Event ")
            .skip(1)
            .map(|event| {
                let event =
                    super::xml::parse(&format!("<Event {event}")).expect("Windows XML parses");
                let summary = super::xml::system_summary(&event);
                (
                    summary.record_id.unwrap_or_default(),
                    summary.event_id,
                    summary.level,
                    summary.provider,
                    summary.keywords.unwrap_or_default(),
                )
            })
            .collect();
        let log = open(&std::fs::read(&path).expect("log reads"));
        let mut indexed = indexed_fields(&log);
        expected.sort();
        indexed.sort();
        assert_eq!(indexed.len(), expected.len(), "{}", path.display());
        for (ours, windows) in indexed.iter().zip(&expected) {
            assert_eq!(ours, windows, "{}", path.display());
        }
        compared += expected.len();
    }
    assert!(compared > 0, "EVTX_ORACLE_DIR holds no .evtx with its .xml");
}

#[test]
fn digest_counts_the_log() {
    let log = open(CUSTOM);
    let digest = log.digest();
    assert_eq!(digest.records, 137);
    assert_eq!(digest.version, "3.2");
    assert_eq!(digest.chunks, 1);
    assert!(digest.header_checksum_ok);
    assert_eq!(
        digest
            .providers
            .first()
            .map(|provider| provider.name.as_str()),
        Some("MtaTest-Provider")
    );
    assert_eq!(
        digest.levels.iter().map(|level| level.count).sum::<u64>(),
        137
    );
    assert!(digest.first_time <= digest.last_time);
    assert_eq!(
        digest.channels,
        vec!["MtaTest-Provider/Operational".to_owned()]
    );
}

#[test]
fn filters_order_and_page_the_list() {
    let log = open(CUSTOM);
    let all = log
        .query(&EvtxQuery::default(), 0, 1000)
        .expect("unfiltered query");
    assert_eq!(all.total, 137);
    let times: Vec<_> = all.rows.iter().map(|row| row.time.clone()).collect();
    let mut newest_first = times.clone();
    newest_first.sort_by(|a, b| b.cmp(a));
    assert_eq!(times, newest_first);

    let oldest = log
        .query(
            &EvtxQuery {
                order: EvtxOrder::Oldest,
                ..EvtxQuery::default()
            },
            0,
            5,
        )
        .expect("oldest first");
    assert_eq!(oldest.rows.len(), 5);
    assert_eq!(oldest.rows[0].record_id, 1);

    let event_one = log
        .query(
            &EvtxQuery {
                event_ids: Some("1".into()),
                ..EvtxQuery::default()
            },
            0,
            1000,
        )
        .expect("event ID filter");
    assert!(event_one.total > 0 && event_one.total < 137);
    assert!(event_one.rows.iter().all(|row| row.event_id == Some(1)));

    // The oracle's first event says "Connected to host-001 on port 1001."
    let text = log
        .query(
            &EvtxQuery {
                text: Some("HOST-001".into()),
                ..EvtxQuery::default()
            },
            0,
            1000,
        )
        .expect("text filter");
    assert_eq!(text.total, 1);
    assert_eq!(text.rows[0].record_id, 1);
    assert!(
        text.rows[0].summary.contains("host-001"),
        "{}",
        text.rows[0].summary
    );

    let none = log
        .query(
            &EvtxQuery {
                provider: Some("No-Such-Provider".into()),
                ..EvtxQuery::default()
            },
            0,
            10,
        )
        .expect("unknown provider");
    assert_eq!(none.total, 0);

    let page = log
        .query(&EvtxQuery::default(), 130, 100)
        .expect("last page");
    assert_eq!((page.offset, page.rows.len()), (130, 7));

    let invalid = log.query(
        &EvtxQuery {
            event_ids: Some("1-".into()),
            ..EvtxQuery::default()
        },
        0,
        10,
    );
    assert_eq!(
        invalid.err().and_then(|error| code_of(&error)),
        Some(ErrorCode::InvalidInput)
    );
}

#[test]
fn levels_follow_event_viewer() {
    let log = open(CLASSIC);
    let errors = log
        .query(
            &EvtxQuery {
                levels: vec![EvtxLevelClass::Error],
                ..EvtxQuery::default()
            },
            0,
            10,
        )
        .expect("level filter");
    assert_eq!(
        errors
            .rows
            .iter()
            .map(|row| row.event_id)
            .collect::<Vec<_>>(),
        vec![Some(1002)]
    );
}

#[test]
fn event_renders_in_full() {
    let log = open(CLASSIC);
    let first = log
        .query(
            &EvtxQuery {
                order: EvtxOrder::Oldest,
                ..EvtxQuery::default()
            },
            0,
            1,
        )
        .expect("first event");
    let event = log.event(first.rows[0].index).expect("event detail");
    assert_eq!((event.record_id, event.chunk), (3907, 1));
    assert_eq!(event.file_offset, 4096 + 512);
    assert!(event.xml.contains("MtaTestClassic") && event.xml.contains('\n'));
    let field = |name: &str| {
        event
            .system
            .iter()
            .find(|field| field.name == name)
            .map(|field| field.value.as_str())
    };
    assert_eq!(field("EventID"), Some("1000"));
    assert_eq!(field("EventID.Qualifiers"), Some("0"));
    assert_eq!(event.data_section.as_deref(), Some("EventData"));
    assert!(log.event(u32::MAX).is_err());
}

#[test]
fn damaged_logs_report_instead_of_failing() {
    // A foreign file is refused.
    let error = EvtxLog::open(Arc::from(vec![0u8; 8192].into_boxed_slice()))
        .err()
        .expect("zero-filled file is not a log");
    assert_eq!(code_of(&error), Some(ErrorCode::UnsupportedFormat));

    // A chunk whose magic is gone holds nothing, with a warning.
    let mut bytes = CUSTOM.to_vec();
    bytes[4096] = b'X';
    let log = open(&bytes);
    assert_eq!(log.digest().records, 0);
    assert_eq!(log.digest().warning_count, 1);

    // A truncated chunk keeps the records before the cut.
    let log = open(&CUSTOM[..4096 + 30_000]);
    let digest = log.digest();
    assert!(
        digest.records > 0 && digest.records < 137,
        "{}",
        digest.records
    );
    assert!(digest
        .warnings
        .iter()
        .any(|warning| warning.contains("不完整")));

    // Damaged record bytes never panic, whatever they do to the records.
    let mut bytes = CUSTOM.to_vec();
    for offset in (4096 + 600..4096 + 60_000).step_by(997) {
        bytes[offset] ^= 0x5A;
    }
    let log = open(&bytes);
    let page = log
        .query(&EvtxQuery::default(), 0, 1000)
        .expect("damaged log lists");
    for row in page.rows.iter().take(20) {
        let _event = log.event(row.index);
    }
    let _text = log.query(
        &EvtxQuery {
            text: Some("host".into()),
            ..EvtxQuery::default()
        },
        0,
        10,
    );
}
