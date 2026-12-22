//! Search messages in the same turns and candidate order as show and list.

// Every variant of an enum is named where one is matched, so adding a variant
// shows each place that has to decide about it.
#![warn(clippy::wildcard_enum_match_arm)]

mod candidates;
mod matching;
mod parallel;
mod report;

use std::thread;

use clap::Args;

use crate::error::{self, Error, Result};
use crate::event::{Detail, Earlier};
use crate::session::Session;
use crate::store::{Discovery, Index, IndexFailure, Older, Stores, Window};
use crate::text::norm;
use crate::{ListFilters, Outcome, Scope};

use candidates::{Candidate, Gaps};
use matching::Hits;
use parallel::Reads;
use report::{Report, Scanned};

#[derive(Args)]
pub struct SearchArgs {
    /// Phrase to find in a single message
    query: String,
    #[command(flatten)]
    scope: Scope,
    #[command(flatten)]
    filters: ListFilters,
    /// Stop after this many matching sessions; 0 for all
    #[arg(long, default_value_t = 20)]
    limit: usize,
}

pub fn run(args: &SearchArgs, stores: &Stores) -> Outcome {
    let wanted = norm(&args.query);
    if wanted.is_empty() {
        return Err(Error::EmptyQuery);
    }
    let since = args.filters.since();
    // Older Claude transcripts still tell which sessions have copies.
    let window = Window {
        since,
        older: Older::KeepUnread,
    };
    let Discovery {
        sessions,
        blocked,
        failures,
    } = stores.discover(args.scope.tool, args.scope.all, window);
    let mut index_failed = false;
    let mut summaries = None;
    for failure in failures {
        match failure.index {
            // Without the index, a session can be missing from anywhere.
            Index::Codex => {
                error::warn(&failure);
                index_failed = true;
            }
            Index::AntigravitySummaries => summaries = Some(failure),
        }
    }
    let (candidates, gaps) = candidates::prepare(sessions, &blocked, &args.filters, since)?;
    let report = scan_all(stores, &candidates, &wanted, args.limit);
    let unseen = warn_unseen(&report, gaps, summaries);
    Ok(report.finish(&args.query, candidates.len(), index_failed || unseen))
}

fn scan(stores: &Stores, session: &Session, wanted: &str) -> Result<Scanned> {
    let log = stores.locate_log(session)?;
    let conversation = stores.read(session.tool(), &log, Detail::Messages)?;
    let gaps = conversation
        .earlier
        .iter()
        .filter_map(|earlier| match earlier {
            Earlier::Incomplete(reason) => Some(format!("earlier history is incomplete: {reason}")),
            Earlier::Continues { .. } => None,
        })
        .collect();
    let hits = Hits::find(&conversation.entries, wanted);
    Ok(Scanned { log, hits, gaps })
}

/// Read the candidates in order until `limit` of them match.
fn scan_all<'a>(
    stores: &Stores,
    candidates: &'a [Candidate],
    wanted: &str,
    limit: usize,
) -> Report<'a> {
    // Bound both live conversations and speculative reads.
    let workers = thread::available_parallelism().map_or(1, |n| n.get().min(4));
    let mut report = Report::new(limit);
    let read = |candidate: &Candidate| scan(stores, &candidate.session, wanted);
    parallel::ordered(candidates, workers, read, |reads| {
        loop {
            let window = read_ahead(reads.workers(), limit, report.examined(), report.matched());
            let Some((index, result)) = next_retried(reads, window) else {
                break;
            };
            report.add(&candidates[index], result);
            if report.limit_reached() {
                break;
            }
        }
    });
    report
}

/// How many candidates may be read from the one to report on. Reading
/// further ahead keeps the workers busy past a slow transcript, but the reads
/// in progress when `--limit` is reached are waited for. So while nothing
/// matches, the window grows one by one with the candidates examined; without
/// a limit, the scan reads every candidate anyway.
fn read_ahead(workers: usize, limit: usize, examined: usize, matched: usize) -> usize {
    let (base, widest) = (workers * 4, workers * 64);
    if limit == 0 {
        widest
    } else if matched > 0 {
        base
    } else {
        examined.clamp(base, widest)
    }
}

/// The next result, read again if this process had run out of file
/// descriptors: once the other reads are done, with the descriptors a
/// sequential read has.
fn next_retried<T, R>(
    reads: &mut Reads<'_, T, Result<R>>,
    window: usize,
) -> Option<(usize, Result<R>)> {
    let (index, result) = reads.next(window)?;
    if matches!(result, Err(Error::OpenFileLimit(_))) && reads.settle() {
        return Some((index, reads.read_here(index)));
    }
    Some((index, result))
}

/// Warn about what the search could not look at before it stopped, and tell
/// whether any of it could have held a match.
fn warn_unseen(report: &Report, gaps: Gaps, summaries: Option<IndexFailure>) -> bool {
    let reached = |at| report.reached(at);
    let mut incomplete = gaps.unknown_cwd.is_some_and(reached);
    if let Some(failure) = summaries
        && gaps.first_antigravity.is_some_and(reached)
    {
        error::warn(failure);
    }
    for (place, at) in gaps.unreadable {
        if reached(at) {
            error::warn(format_args!(
                "cannot read {}; the search may be incomplete",
                place.display()
            ));
            incomplete = true;
        }
    }
    incomplete
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use super::{Error, next_retried, parallel, read_ahead};

    #[test]
    fn the_window_grows_with_the_candidates_examined_until_one_matches() {
        assert_eq!(read_ahead(4, 0, 0, 0), 256);
        assert_eq!(read_ahead(4, 20, 0, 0), 16);
        assert_eq!(read_ahead(4, 20, 16, 0), 16);
        assert_eq!(read_ahead(4, 20, 17, 0), 17);
        assert_eq!(read_ahead(4, 20, 100, 0), 100);
        assert_eq!(read_ahead(4, 20, 1000, 0), 256);
        assert_eq!(read_ahead(4, 20, 100, 1), 16);
        assert_eq!(read_ahead(1, 1, 3, 0), 4);
    }

    #[test]
    fn only_descriptor_failures_are_read_again_when_no_other_read_runs() {
        let main = thread::current().id();
        let visits = Mutex::new([0; 6]);
        let running = AtomicUsize::new(0);
        let mut handed = Vec::new();
        parallel::ordered(
            &[0, 1, 2, 3, 4, 5],
            2,
            |&i| {
                running.fetch_add(1, Ordering::SeqCst);
                let visit = {
                    let mut visits = visits.lock().unwrap();
                    visits[i] += 1;
                    visits[i]
                };
                if visit == 2 {
                    assert_eq!(thread::current().id(), main);
                    assert_eq!(running.load(Ordering::SeqCst), 1);
                }
                running.fetch_sub(1, Ordering::SeqCst);
                if matches!(i, 1 | 3) && visit == 1 {
                    return Err(Error::OpenFileLimit("log".into()));
                }
                Ok(i)
            },
            |reads| {
                while let Some((index, result)) = next_retried(reads, 8) {
                    assert_eq!(result.unwrap(), index);
                    handed.push(index);
                }
            },
        );
        assert_eq!(handed, [0, 1, 2, 3, 4, 5]);
        assert_eq!(visits.into_inner().unwrap(), [1, 2, 1, 2, 1, 1]);
    }
}
