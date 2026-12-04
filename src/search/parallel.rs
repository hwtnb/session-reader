//! Reads of items in their order, on a few threads, a bounded number of them
//! ahead of the one being used.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;

/// What the threads share. A worker takes the next item itself, so an item
/// is read only once a worker is free and the window allows it.
#[derive(Default)]
struct State {
    /// The next item to read.
    next: usize,
    /// Items before this one may be read.
    allowed: usize,
    /// Reads in progress.
    running: usize,
    /// No read is to start until the results already read are used.
    paused: bool,
    stopped: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // The lock is never held while reading, so a read that panics
        // leaves the state whole.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The next item to read, once one may be read; none when reading is over.
    fn take(&self, len: usize) -> Option<usize> {
        let mut state = self.lock();
        loop {
            if state.stopped || state.next >= len {
                return None;
            }
            if !state.paused && state.next < state.allowed {
                break;
            }
            state = self.wait(state);
        }
        let index = state.next;
        state.next += 1;
        state.running += 1;
        Some(index)
    }

    fn stop(&self) {
        self.lock().stopped = true;
        self.changed.notify_all();
    }
}

/// A read in progress, which ends when this is dropped.
struct Running<'a>(&'a Shared);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.running -= 1;
        // A read that panicked sends nothing: stop the others, so that the
        // panic comes out when the threads are joined.
        if thread::panicking() {
            state.stopped = true;
        }
        drop(state);
        self.0.changed.notify_all();
    }
}

/// Read `items` on up to `workers` threads, and hand their results to
/// `consume` in order. Reads still in progress when it returns are waited for.
pub(super) fn ordered<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    read: impl Fn(&T) -> R + Sync,
    consume: impl FnOnce(&mut Reads<'_, T, R>),
) {
    let shared = Shared::default();
    let (done, results) = mpsc::channel();
    thread::scope(|scope| {
        let (shared, read) = (&shared, &read);
        let started = (0..workers.min(items.len()))
            .filter(|_| {
                let done = done.clone();
                let work = move || {
                    while let Some(index) = shared.take(items.len()) {
                        let running = Running(shared);
                        let result = read(&items[index]);
                        // Before the read counts as ended, so that `settle`
                        // finds its result.
                        let _ = done.send((index, result));
                        drop(running);
                    }
                };
                thread::Builder::new().spawn_scoped(scope, work).is_ok()
            })
            .count();
        // Only the workers send, so the results end if they all stop.
        drop(done);
        let mut reads = Reads {
            items,
            read,
            shared,
            results,
            early: HashMap::new(),
            head: 0,
            workers: started,
        };
        consume(&mut reads);
    });
}

/// The results of the reads, handed out in the order of the items.
pub(super) struct Reads<'s, T, R> {
    items: &'s [T],
    read: &'s (dyn Fn(&T) -> R + Sync),
    shared: &'s Shared,
    results: mpsc::Receiver<(usize, R)>,
    /// Results that came before their turn.
    early: HashMap<usize, R>,
    /// The next item to hand out.
    head: usize,
    /// Threads reading; with none, items are read when they are handed out.
    workers: usize,
}

impl<T, R> Reads<'_, T, R> {
    pub fn workers(&self) -> usize {
        self.workers
    }

    /// The next item's index and result. `window` items from it on may be
    /// read meanwhile.
    pub fn next(&mut self, window: usize) -> Option<(usize, R)> {
        let index = self.head;
        let item = self.items.get(index)?;
        self.head += 1;
        if self.workers == 0 {
            return Some((index, (self.read)(item)));
        }
        {
            let mut state = self.shared.lock();
            // The results read before a pause are used up.
            if state.paused && index >= state.next {
                state.paused = false;
            }
            state.allowed = index + window.max(1);
        }
        self.shared.changed.notify_all();
        let result = match self.early.remove(&index) {
            Some(result) => result,
            None => loop {
                let (done, result) = self.results.recv().expect("a read ended without a result");
                if done == index {
                    break result;
                }
                self.early.insert(done, result);
            },
        };
        Some((index, result))
    }

    /// Wait for the reads in progress, and start no more until the results
    /// already read have been handed out. Tells whether reads run on other
    /// threads at all.
    pub fn settle(&mut self) -> bool {
        if self.workers == 0 {
            return false;
        }
        let mut state = self.shared.lock();
        state.paused = true;
        while state.running > 0 {
            state = self.shared.wait(state);
        }
        drop(state);
        self.early.extend(self.results.try_iter());
        true
    }

    /// Read an item on this thread.
    pub fn read_here(&self, index: usize) -> R {
        (self.read)(&self.items[index])
    }
}

impl<T, R> Drop for Reads<'_, T, R> {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::ordered;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    #[test]
    fn a_slow_first_item_does_not_hold_up_the_next_or_unbound_the_window() {
        let (send, received) = mpsc::channel();
        let received = Mutex::new(received);
        let items: Vec<_> = (0..24).collect();
        let visited = Mutex::new(Vec::new());
        ordered(
            &items,
            2,
            |&i| {
                visited.lock().unwrap().push(i);
                if i == 0 {
                    received
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                } else if i == 5 {
                    send.send(()).unwrap();
                }
                i
            },
            |reads| assert_eq!(reads.next(8), Some((0, 0))),
        );
        assert!(visited.into_inner().unwrap().into_iter().all(|i| i < 8));
    }

    #[test]
    fn a_later_item_can_finish_before_the_first() {
        let (sent, received) = mpsc::channel();
        let received = Mutex::new(received);
        let completed = Mutex::new(Vec::new());
        let mut handed = Vec::new();
        ordered(
            &["first", "second"],
            2,
            |&item| {
                if item == "first" {
                    received
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                    completed.lock().unwrap().push(item);
                } else {
                    completed.lock().unwrap().push(item);
                    sent.send(()).unwrap();
                }
                item
            },
            |reads| {
                while let Some((_, item)) = reads.next(8) {
                    handed.push(item);
                }
            },
        );
        assert_eq!(*completed.lock().unwrap(), ["second", "first"]);
        assert_eq!(handed, ["first", "second"]);
    }

    #[test]
    fn settling_waits_for_reads_in_progress_and_starts_none_until_results_are_used() {
        let started = AtomicUsize::new(0);
        let items: Vec<_> = (0..12).collect();
        ordered(
            &items,
            2,
            |&i| {
                started.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(2));
                i
            },
            |reads| {
                assert_eq!(reads.next(6), Some((0, 0)));
                assert!(reads.settle());
                let read = started.load(Ordering::SeqCst);
                assert!(read <= 6);
                for i in 1..read {
                    assert_eq!(reads.next(6), Some((i, i)));
                    assert_eq!(started.load(Ordering::SeqCst), read);
                }
                for i in read..items.len() {
                    assert_eq!(reads.next(6), Some((i, i)));
                }
                assert_eq!(reads.next(6), None);
            },
        );
    }

    #[test]
    fn without_threads_items_are_read_when_handed_out() {
        let main = std::thread::current().id();
        ordered(
            &[0, 1],
            0,
            |&i| {
                assert_eq!(std::thread::current().id(), main);
                i
            },
            |reads| {
                assert!(!reads.settle());
                assert_eq!(reads.next(4), Some((0, 0)));
                assert_eq!(reads.read_here(1), 1);
            },
        );
    }
}
