//! The scan kernel of the keyword automaton: a DFA walked by several state
//! machines at once.
//!
//! Every step of a DFA waits for the table lookup of the step before it, one
//! serial chain of loads. A single walk manages about 0.7 GiB/s whatever the
//! number of patterns, and the processor's parallelism goes unused. Here four
//! state machines each walk a quarter of the scan range in lockstep: the four
//! chains do not depend on each other, so the processor fetches for all of
//! them at once, and one core gets through about 3.4 times as much (2.5 GiB/s
//! measured, the same for 1 to 120 patterns and for zero-filled, random and
//! real data).
//!
//! The result is the same, hit for hit, as one walk from start to end:
//!
//! - A lane reports the hits that end inside its own range. It starts from
//!   the initial state `longest pattern - 1` bytes before the range and
//!   reports nothing on that warm-up stretch: a hit that ends inside the
//!   range cannot start before the warm-up does, so the lane sees it whole.
//! - The lanes collect their hits separately and they are joined in lane
//!   order. End positions therefore ascend overall, and several patterns
//!   ending at one position keep the order the automaton gives them, which is
//!   the order of the library's overlapping iterator.

use aho_corasick::automaton::{Automaton, OverlappingState, StateID};
use aho_corasick::dfa::DFA;
use aho_corasick::{Anchored, Input, PatternID};

/// State machines walking in lockstep.
const LANES: usize = 4;
/// A scan range shorter than this is walked by one state machine: the
/// warm-up of the lanes would not pay.
const MIN_INTERLEAVED_BYTES: usize = 1024;

/// A raw hit: its end position in the buffer (exclusive) and its pattern.
pub(super) type RawHit = (usize, PatternID);

/// The hit buffers of the lanes, reused by the caller from window to window.
#[derive(Debug, Default)]
pub(super) struct WalkScratch {
    lanes: [Vec<RawHit>; LANES],
}

/// Append to `out` every hit in `buffer` that ends after `report_after`, in
/// ascending order of end position. Overlapping semantics: every pattern at
/// every position is its own hit.
pub(super) fn find_overlapping(
    dfa: &DFA,
    buffer: &[u8],
    report_after: usize,
    scratch: &mut WalkScratch,
    out: &mut Vec<RawHit>,
) {
    let Ok(start) = dfa.start_state(Anchored::No) else {
        return;
    };
    let warm = dfa.max_pattern_len().saturating_sub(1);
    // No hit that ends after `report_after` starts before this.
    let low = report_after.saturating_sub(warm).min(buffer.len());
    let span = buffer.len() - low;
    if span < MIN_INTERLEAVED_BYTES {
        walk(dfa, start, buffer, low, buffer.len(), report_after, out);
        return;
    }
    let part = span / LANES;
    let bounds: [usize; LANES] = std::array::from_fn(|lane| low + lane * part);
    // The first lane starts cold at `low`; the others warm up first.
    let mut states = [start; LANES];
    for (state, &bound) in states.iter_mut().zip(&bounds).skip(1) {
        *state = buffer[bound.saturating_sub(warm)..bound]
            .iter()
            .fold(start, |state, &byte| {
                dfa.next_state(Anchored::No, state, byte)
            });
    }
    for lane in scratch.lanes.iter_mut() {
        lane.clear();
    }
    let slices: [&[u8]; LANES] = std::array::from_fn(|lane| &buffer[bounds[lane]..][..part]);
    let [lane0, lane1, lane2, lane3] = slices;
    let steps = lane0.iter().zip(lane1).zip(lane2.iter().zip(lane3));
    for (index, ((&byte0, &byte1), (&byte2, &byte3))) in steps.enumerate() {
        let next = [
            dfa.next_state(Anchored::No, states[0], byte0),
            dfa.next_state(Anchored::No, states[1], byte1),
            dfa.next_state(Anchored::No, states[2], byte2),
            dfa.next_state(Anchored::No, states[3], byte3),
        ];
        if dfa.is_match(next[0])
            || dfa.is_match(next[1])
            || dfa.is_match(next[2])
            || dfa.is_match(next[3])
        {
            let lanes = next.iter().zip(&bounds).zip(scratch.lanes.iter_mut());
            for ((&state, &bound), hits) in lanes {
                if dfa.is_match(state) {
                    push_matches(dfa, state, bound + index + 1, hits);
                }
            }
        }
        states = next;
    }
    // The scan starts at `low`, `longest pattern - 1` bytes before
    // `report_after`: a hit that ends before `report_after` was reported by
    // the previous window. With a very long pattern that stretch covers whole
    // lanes, so every lane is filtered, not just the first.
    for lane in &scratch.lanes {
        out.extend(lane.iter().filter(|&&(end, _)| end > report_after));
    }
    // The last lane walks on through what the even split left over.
    walk(
        dfa,
        states[LANES - 1],
        buffer,
        low + LANES * part,
        buffer.len(),
        report_after,
        out,
    );
}

/// The other way to scan what [`find_overlapping`] scans: the library's own
/// overlapping search, which uses its prefilter (memchr for start or rare
/// bytes) to jump to the next candidate whenever the automaton is back in its
/// start state. It reports the same hits in the same order. Where candidate
/// bytes are rare it is several times faster than the walk, where they are
/// dense several times slower.
pub(super) fn find_overlapping_prefiltered(
    dfa: &DFA,
    buffer: &[u8],
    report_after: usize,
    out: &mut Vec<RawHit>,
) {
    let warm = dfa.max_pattern_len().saturating_sub(1);
    let low = report_after.saturating_sub(warm).min(buffer.len());
    let input = Input::new(buffer).span(low..buffer.len());
    let mut state = OverlappingState::start();
    // An unanchored overlapping search is always available on this DFA; if
    // it reports otherwise, the scan stops there.
    while dfa.try_find_overlapping(&input, &mut state).is_ok() {
        let Some(found) = state.get_match() else {
            return;
        };
        if found.end() > report_after {
            out.push((found.end(), found.pattern()));
        }
    }
}

/// One state machine: walk `buffer[from..to]` from `state` and report the
/// hits that end after `report_after`.
fn walk(
    dfa: &DFA,
    mut state: StateID,
    buffer: &[u8],
    from: usize,
    to: usize,
    report_after: usize,
    out: &mut Vec<RawHit>,
) {
    for (offset, &byte) in buffer[from..to].iter().enumerate() {
        state = dfa.next_state(Anchored::No, state, byte);
        let end = from + offset + 1;
        if end > report_after && dfa.is_match(state) {
            push_matches(dfa, state, end, out);
        }
    }
}

/// Record one hit ending at `end` for every pattern of a match state.
fn push_matches(dfa: &DFA, state: StateID, end: usize, out: &mut Vec<RawHit>) {
    for index in 0..dfa.match_len(state) {
        out.push((end, dfa.match_pattern(state, index)));
    }
}

#[cfg(test)]
#[path = "keyword_walk_tests.rs"]
mod tests;
