use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

/// A reader instance that records which instance served a read.
struct Instance(usize);

fn counting_pool(reopens: &Arc<AtomicUsize>, fail: bool) -> ReaderPool<Instance> {
    let reopens = Arc::clone(reopens);
    ReaderPool::new(Instance(0), move || {
        let id = reopens.fetch_add(1, Ordering::SeqCst) + 1;
        anyhow::ensure!(!fail, "source changed");
        Ok(Instance(id))
    })
}

/// Hold `holders` instances at once, then let them go.
fn hold_instances(pool: &ReaderPool<Instance>, holders: usize) -> Vec<usize> {
    let barrier = Barrier::new(holders);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..holders)
            .map(|_| {
                scope.spawn(|| {
                    pool.with(|instance| {
                        barrier.wait();
                        instance.0
                    })
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("reader thread"))
            .collect()
    })
}

#[test]
fn a_free_first_instance_is_used_without_reopening() {
    let reopens = Arc::new(AtomicUsize::new(0));
    let pool = counting_pool(&reopens, false);
    for _ in 0..3 {
        assert_eq!(pool.with(|instance| instance.0), 0);
    }
    assert_eq!(reopens.load(Ordering::SeqCst), 0);
    assert_eq!(pool.open_instances(), 1);
}

#[test]
fn busy_instances_open_more_up_to_the_limit() {
    let reopens = Arc::new(AtomicUsize::new(0));
    let pool = counting_pool(&reopens, false);
    let mut served = hold_instances(&pool, MAX_READERS);
    served.sort_unstable();
    assert_eq!(served, (0..MAX_READERS).collect::<Vec<_>>());
    assert_eq!(reopens.load(Ordering::SeqCst), MAX_READERS - 1);
    // Opened instances are reused, not reopened.
    hold_instances(&pool, MAX_READERS);
    assert_eq!(reopens.load(Ordering::SeqCst), MAX_READERS - 1);
    assert_eq!(pool.open_instances(), MAX_READERS);
}

#[test]
fn a_failed_reopen_is_not_retried_and_reads_wait_for_an_open_instance() {
    let reopens = Arc::new(AtomicUsize::new(0));
    let pool = counting_pool(&reopens, true);
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            pool.with(|instance| {
                assert_eq!(instance.0, 0);
                barrier.wait();
                // Give the other reader time to try every slot.
                std::thread::sleep(std::time::Duration::from_millis(50));
            })
        });
        barrier.wait();
        assert_eq!(pool.with(|instance| instance.0), 0);
    });
    assert_eq!(reopens.load(Ordering::SeqCst), 1);
    assert_eq!(pool.open_instances(), 1);
}

#[test]
fn a_single_pool_never_reopens() {
    let pool = ReaderPool::single(Instance(7));
    let mut served = hold_instances_single(&pool);
    served.sort_unstable();
    assert_eq!(served, vec![7, 7]);
    assert_eq!(pool.peek(|instance| instance.0), 7);
}

/// Two readers of a one-instance pool take turns.
fn hold_instances_single(pool: &ReaderPool<Instance>) -> Vec<usize> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| pool.with(|instance| instance.0)))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("reader thread"))
            .collect()
    })
}
