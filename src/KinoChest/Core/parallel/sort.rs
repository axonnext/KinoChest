//! Stable ordering for large lists. Compare borrowed records on workers,
//! move the records themselves on the caller, once their order is known.
use super::{MAX_WORKERS, Team};
use crate::Core::resources;
use std::cmp::Ordering;

const RUN: usize = 2048;
// Limit the work under one grant even for multi-million-row lists. Each
// worker initially sorts at most 128 KiB of row indices.
const MAX_RUN: usize = 16 * RUN;

// A newly scanned list is often already ordered. Check a short prefix
// before scheduling work, then share the remaining adjacent pairs.
// Every piece borrows its last row from the next piece. The boundary
// comparison belongs to exactly one worker, even between windows.
fn in_order<T: Sync>(rows: &[T], compare: &(impl Fn(&T, &T) -> Ordering + Sync)) -> bool {
    let ordered = |a: &T, b: &T| compare(a, b) != Ordering::Greater;
    let prefix = rows.len().min(64);
    if !rows[..prefix].is_sorted_by(ordered) {
        return false;
    }
    const PAIRS: usize = MAX_RUN * MAX_WORKERS;
    for start in (prefix..rows.len()).step_by(PAIRS) {
        let count = PAIRS.min(rows.len() - start);
        let window = &rows[start - 1..start + count];
        let Some(mut team) = Team::take(count / RUN) else {
            if !window.is_sorted_by(ordered) {
                return false;
            }
            continue;
        };
        let size = super::piece_size(count, team.width());
        if !super::check_ranges(
            &team.pool,
            &mut team.lease.slots,
            count,
            size,
            &|_: &mut (), range| window[range.start..=range.end].is_sorted_by(ordered),
        ) {
            return false;
        }
    }
    true
}

pub(crate) fn sort_by<T: Sync>(rows: &mut [T], compare: impl Fn(&T, &T) -> Ordering + Sync) {
    let n = rows.len();
    if n < RUN * 2 {
        rows.sort_by(compare);
        return;
    }
    // A scan or a refresh often hands us the exact order we need.
    if in_order(rows, &compare) {
        return;
    }
    // A temporary shortage of helpers at the start of a long sort need
    // not determine its entire schedule. Nested and single-worker sorts
    // can avoid the additional indices altogether.
    // Compact indices halve both tables on 64-bit systems. Keep the
    // native stable sort for lists beyond their representable range.
    if n > u32::MAX as usize
        || super::nested()
        || (resources::local_limit() == 1 && (n < MAX_RUN * 2 || resources::last_limit() == 1))
    {
        rows.sort_by(compare);
        return;
    }
    let width = (n / RUN).min(resources::last_limit()).max(2);
    let chunk = n.div_ceil(width).min(MAX_RUN);
    let mut order = index_order(n, chunk, Team::take, |a, b| compare(&rows[a], &rows[b]));
    // order[destination] is the original row to place there. Follow each
    // cycle and mark the positions as fixed, without cloning a record.
    for start in 0..n {
        let mut pos = start;
        while order[pos] as usize != start {
            let next = std::mem::replace(&mut order[pos], pos as u32) as usize;
            rows.swap(pos, next);
            pos = next;
        }
        order[pos] = pos as u32;
    }
}

// Finish a bounded group before asking for the next grant. If another
// operation has taken the spare workers, the caller can finish this group
// itself without disturbing earlier runs or falling back to sorting records.
fn process<T: Send>(
    mut pieces: impl ExactSizeIterator<Item = T>,
    acquire: &mut impl FnMut(usize) -> Option<Team>,
    job: impl Fn(T) + Sync,
) {
    while pieces.len() != 0 {
        let count = pieces.len().min(MAX_WORKERS);
        let group = pieces.by_ref().take(count);
        if let Some(team) = acquire(count) {
            team.run(group.collect(), &job);
        } else {
            group.for_each(&job);
        }
    }
}

fn index_order(
    len: usize,
    chunk: usize,
    mut acquire: impl FnMut(usize) -> Option<Team>,
    compare: impl Fn(usize, usize) -> Ordering + Sync,
) -> Vec<u32> {
    let mut order: Vec<_> =
        (0..u32::try_from(len).expect("row count checked before sorting")).collect();
    let compare = |a: u32, b: u32| compare(a as usize, b as usize);
    process(order.chunks_mut(chunk), &mut acquire, |part| {
        part.sort_by(|&a, &b| compare(a, b));
    });

    // Merge adjacent runs in parallel. Even the final merge is split into
    // pieces. Keep equal keys in their original order across every split.
    let mut scratch = Vec::new();
    let mut run = chunk;
    while run < len {
        // An updated shelf can have changes inside just one run. If all
        // boundaries are ordered, there is no need for another index table.
        if (run..len)
            .step_by(run)
            .all(|i| compare(order[i - 1], order[i]) != Ordering::Greater)
        {
            break;
        }
        if scratch.is_empty() {
            scratch.resize(len, 0);
        }
        let mut jobs = Vec::with_capacity(len.div_ceil(chunk));
        for (source, dest) in order.chunks(run * 2).zip(scratch.chunks_mut(run * 2)) {
            let (mut left, mut right) = source.split_at(run.min(source.len()));
            for output in dest.chunks_mut(chunk) {
                let k = output.len();
                let take = left_count(left, right, k, &compare);
                let (a, tail_a) = left.split_at(take);
                let (b, tail_b) = right.split_at(k - take);
                jobs.push((a, b, output));
                left = tail_a;
                right = tail_b;
            }
        }
        process(jobs.into_iter(), &mut acquire, |(a, b, out)| {
            merge(a, b, out, &compare);
        });
        std::mem::swap(&mut order, &mut scratch);
        run *= 2;
    }
    order
}

// How many of the next k entries come from the earlier run? Compare the
// first unused left entry with the last selected right entry. Ties always
// go left, including those spanning a chunk boundary.
fn left_count(a: &[u32], b: &[u32], k: usize, compare: &impl Fn(u32, u32) -> Ordering) -> usize {
    let mut low = k.saturating_sub(b.len());
    let mut high = k.min(a.len());
    while low < high {
        let mid = low + (high - low) / 2;
        if compare(a[mid], b[k - 1 - mid]) == Ordering::Greater {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    low
}

fn merge(mut a: &[u32], mut b: &[u32], out: &mut [u32], compare: &impl Fn(u32, u32) -> Ordering) {
    let mut i = 0;
    while let (Some(&left), Some(&right)) = (a.first(), b.first()) {
        if compare(left, right) == Ordering::Greater {
            out[i] = right;
            b = &b[1..];
        } else {
            out[i] = left;
            a = &a[1..];
        }
        i += 1;
    }
    out[i..].copy_from_slice(if a.is_empty() { b } else { a });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_projection_checks_each_adjacent_pair_once_across_windows() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        resources::worker_limit();
        let len = MAX_RUN * MAX_WORKERS + 64 + RUN * 3 + 17;
        let mut rows: Vec<_> = (0..len).collect();
        let seen = (0..len).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>();
        sort_by(&mut rows, |&i, &j| {
            assert_eq!(j, i + 1);
            seen[j].fetch_add(1, Relaxed);
            (i / 7).cmp(&(j / 7))
        });
        assert!(rows.iter().copied().eq(0..len));
        assert!(seen[1..].iter().all(|count| count.load(Relaxed) == 1));
    }

    #[test]
    fn order_probe_catches_a_single_inversion_on_each_side_of_a_split() {
        let edge = MAX_RUN * MAX_WORKERS + 64;
        let len = edge + 71;
        let mut rows: Vec<_> = (0..len).collect();
        for i in [
            1,
            63,
            64,
            65,
            RUN,
            2 * RUN,
            edge - 1,
            edge,
            edge + 1,
            len - 1,
        ] {
            rows.swap(i - 1, i);
            assert!(!in_order(&rows, &Ord::cmp), "pair ending at {i}");
            rows.swap(i - 1, i);
        }
        for n in [0, 1, 63, 64, 65, len] {
            assert!(in_order(&rows[..n], &Ord::cmp));
        }
    }

    #[test]
    fn stable_partitions_match_a_serial_sort_for_all_widths_and_ragged_tails() {
        let mut seed = 712843_u32;
        for helpers in 1..=7 {
            for len in [17usize, 64, 65, 127, 255, 1024, 4111, 13739] {
                for distinct in [1, 2, 17, u32::MAX] {
                    let values: Vec<_> = (0..len)
                        .map(|_| {
                            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                            (seed >> 3) % distinct
                        })
                        .collect();
                    let mut expected: Vec<_> = (0..len).collect();
                    expected.sort_by_key(|&i| values[i]);
                    let actual = index_order(len, len.div_ceil(helpers + 1), Team::take, |a, b| {
                        values[a].cmp(&values[b])
                    });
                    assert_eq!(
                        actual.into_iter().map(|i| i as usize).collect::<Vec<_>>(),
                        expected,
                        "width {}, length {len}, kinds {distinct}",
                        helpers + 1
                    );
                }
            }
        }
    }

    #[test]
    fn long_sorts_recheck_each_group_and_keep_ties_when_grants_change() {
        let len = MAX_RUN * (MAX_WORKERS + 1) + 19;
        let key = |i: usize| (i * 197) % 31;
        let mut expected: Vec<_> = (0..len).collect();
        expected.sort_by_key(|&i| key(i));
        let mut requests = Vec::new();
        let actual = index_order(
            len,
            MAX_RUN,
            |count| {
                requests.push(count);
                match requests.len() % 3 {
                    0 => Team::take(count),
                    1 => None,
                    _ => Team::take(2.min(count)),
                }
            },
            |i, j| key(i).cmp(&key(j)),
        );
        assert!(actual.into_iter().map(|i| i as usize).eq(expected));
        // Ten runs take two groups, both initially and at each of four
        // merge levels. Neither ordering nor progress depends on a grant.
        assert_eq!(requests, [MAX_WORKERS, 2].repeat(5));
    }

    #[test]
    fn local_disorder_does_not_schedule_an_unnecessary_merge() {
        let len = RUN * 4;
        let mut requests = Vec::new();
        let key = |i: usize| i ^ 1;
        let actual = index_order(
            len,
            RUN,
            |count| {
                requests.push(count);
                None
            },
            |a, b| key(a).cmp(&key(b)),
        );
        assert_eq!(requests, [4]);
        assert!(actual.into_iter().map(|i| i as usize).eq((0..len).map(key)));
    }

    #[test]
    fn merging_handles_empty_runs_and_ties_at_every_split() {
        let a = [0, 1, 2, 3, 4];
        let b = [5, 6, 7, 8, 9];
        let keys = [1, 1, 2, 2, 3, 1, 2, 2, 3, 4];
        let cmp = |i: u32, j: u32| keys[i as usize].cmp(&keys[j as usize]);
        for i in 0..=5 {
            for j in 0..=5 {
                let mut expected: Vec<_> = a[..i].iter().chain(&b[..j]).copied().collect();
                expected.sort_by_key(|&k| keys[k as usize]);
                for k in 0..=i + j {
                    let n = left_count(&a[..i], &b[..j], k, &cmp);
                    let mut out = vec![0; k];
                    merge(&a[..n], &b[..k - n], &mut out, &cmp);
                    assert_eq!(out, expected[..k]);
                }
            }
        }
    }
}
