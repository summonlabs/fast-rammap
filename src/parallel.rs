//! Splits a walk over millions of rows or pages between threads.

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// Calls `work` for each stretch of `part` numbers in `0..len` and returns the results in order.
pub fn map<T: Send>(len: usize, part: usize, work: impl Fn(Range<usize>) -> T + Sync) -> Vec<T> {
    let parts = len.div_ceil(part);
    let next = AtomicUsize::new(0);
    let run = || {
        let mut done = Vec::new();
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            if at >= parts {
                return done;
            }
            done.push((at, work(at * part..((at + 1) * part).min(len))));
        }
    };
    let threads = thread::available_parallelism().map_or(1, usize::from).min(parts);
    let mut done = thread::scope(|scope| {
        // This thread works too, so everything still gets done if no other one can be started.
        let helpers: Vec<_> =
            (1..threads).map_while(|_| thread::Builder::new().spawn_scoped(scope, run).ok()).collect();
        let mut done = run();
        for helper in helpers {
            done.extend(helper.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        }
        done
    });
    done.sort_unstable_by_key(|&(at, _)| at);
    done.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_number_once_and_in_order() {
        for (len, part) in [(0, 5), (1, 5), (5, 5), (1003, 7), (10_000, 1)] {
            let seen: Vec<usize> = map(len, part, |range| range.collect::<Vec<_>>()).concat();
            assert_eq!(seen, (0..len).collect::<Vec<_>>());
        }
    }
}
