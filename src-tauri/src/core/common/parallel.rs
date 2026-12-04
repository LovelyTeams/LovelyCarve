//! Reading for a list of items on several threads.

use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::Mutex;

/// Most threads that read at once.
const MAX_THREADS: usize = 8;

/// What `work` makes of every item, in the order of `items`.
///
/// The threads take the items one after the other, so that a file that holds
/// what is read for them is read from front to back. `start` makes what a thread
/// keeps from one item to the next.
pub fn map_in_order<T: Sync, S, R: Send>(
    items: &[T],
    start: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, &T) -> R + Sync,
) -> Vec<R> {
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_THREADS)
        .min(items.len());
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(items.len()));
    let run = || {
        let mut kept = start();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                break;
            };
            let result = work(&mut kept, item);
            results.lock().push((index, result));
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(run);
        }
        run();
    });
    let mut results = results.into_inner();
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_are_in_the_order_of_the_items() {
        let items: Vec<u64> = (0..1000).collect();
        let squares = map_in_order(
            &items,
            || 0u64,
            |taken, item| {
                *taken += 1;
                (*taken > 0, item * item)
            },
        );
        let expected: Vec<(bool, u64)> = items.iter().map(|item| (true, item * item)).collect();
        assert_eq!(squares, expected);
        assert!(map_in_order(&[] as &[u64], || (), |(), item| *item).is_empty());
    }
}
