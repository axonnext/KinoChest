use super::*;
use crate::Core::resources;

#[test]
fn range_work_respects_real_grants_and_keeps_every_row_in_order() {
    resources::worker_limit();
    for count in [0, 1, 63, 64, 65, 8192, 32767, 32768] {
        for width in [0, 1, 2, 4, usize::MAX] {
            let parts = map_ranges(count, width, |part| {
                assert!(!part.is_empty());
                part
            });
            let max = width.min(MAX_WORKERS).min(count / 32);
            if count == 0 {
                assert!(parts.is_empty());
            } else if max < 2 {
                assert_eq!(parts.len(), 1);
                assert_eq!(parts[0], 0..count);
            } else {
                assert!(parts.len() <= max * 4);
            }
            assert!(parts.into_iter().flatten().eq(0..count));
        }
    }
    let held = Lease::take(MAX_WORKERS);
    let nested = map_ranges(32768, MAX_WORKERS, |part| part.len());
    if held.is_some() {
        assert_eq!(nested, [32768]);
    }
}

#[test]
fn a_live_helper_grant_reduces_queue_headroom_until_it_is_released() {
    resources::worker_limit();
    let _active = resources::activity();
    let held = Lease::take(3);
    let count = held.as_ref().map_or(0, |lease| lease.slots.count);
    assert!(reserved_helpers() >= count);
    // Other tests may also have work in flight. This caller's grant is
    // a guaranteed lower bound on the amount the queue must deduct.
    assert!(resources::queue_limit(8, 1) <= 8 - count);
    drop(held);
    assert!(!COORDINATING.get());
}

#[test]
fn adaptive_batches_probe_back_off_and_retry_without_timing_the_test_machine() {
    assert_eq!(Pace::new(8, 31).limit, 1);
    assert_eq!(Pace::new(8, 48).limit, 3);
    assert_eq!(Pace::new(0, 4096).limit, 1);
    let mut pace = Pace::new(usize::MAX, 4096);
    assert_eq!((pace.limit, pace.width), (MAX_WORKERS, 1));
    pace.observe(1, Duration::from_micros(200));
    assert_eq!(pace.width, 2);
    // Another job temporarily using the helpers should not bias this sample.
    pace.observe(1, Duration::from_millis(10));
    assert_eq!(pace.width, 2);
    let fast = Duration::from_micros(60);
    pace.observe(2, Duration::from_micros(100));
    assert_eq!(pace.width, 4);
    pace.observe(4, fast);
    assert_eq!(pace.width, 8);
    pace.observe(8, Duration::from_micros(150));
    assert_eq!(pace.width, 4);
    for _ in 0..3 {
        pace.observe(4, fast);
        assert_eq!(pace.width, 4);
    }
    pace.observe(4, fast);
    assert_eq!(pace.width, 8);
    // No improvement with twice as many workers. Keep the cheaper width.
    pace.observe(8, fast);
    assert_eq!(pace.width, 4);
}

#[test]
fn a_two_reader_drive_must_beat_one_reader_to_keep_the_helper() {
    for count in [32, 33, 47] {
        assert_eq!(Pace::new(2, count).width, 2);
    }
    for count in [48, 64, 8192] {
        for (cost, expected) in [(60, 2), (98, 1), (100, 1), (180, 1)] {
            let mut pace = Pace::new(2, count);
            assert_eq!(pace.request(8), 1);
            pace.observe(1, Duration::from_micros(100));
            assert_eq!(pace.request(8), 2);
            pace.observe(2, Duration::from_micros(cost));
            for _ in 0..4 {
                assert_eq!(pace.request(8), expected);
                pace.observe(
                    expected,
                    Duration::from_micros(if expected == 1 { 100 } else { cost }),
                );
            }
            assert_eq!(pace.request(8), 2);
        }
    }
}

#[test]
fn drive_probes_use_the_full_machine_budget_even_between_doublings() {
    for ceiling in 2..MAX_WORKERS {
        let mut pace = Pace::new(MAX_WORKERS, 8192);
        assert_eq!(pace.request(ceiling), 1);
        pace.observe(1, Duration::from_micros(240));
        let mut previous_width = 1;
        loop {
            let width = pace.request(ceiling);
            assert_eq!(width, (previous_width * 2).min(ceiling));
            pace.observe(width, Duration::from_micros(240 / width as u64));
            if width == ceiling {
                break;
            }
            previous_width = width;
        }
        assert_eq!(pace.request(ceiling), ceiling);
        let baseline = pace.previous;
        // Contention is different from an actual drop in the machine budget.
        pace.observe(ceiling - 1, Duration::from_secs(1));
        assert_eq!(pace.previous, baseline);
        pace.observe(ceiling, Duration::from_millis(1));
        let reduced = ceiling / 2;
        for _ in 0..3 {
            assert_eq!(pace.request(ceiling), reduced);
            pace.observe(reduced, Duration::from_micros(100));
        }
        assert_eq!(pace.request(ceiling), reduced);
        pace.observe(reduced, Duration::from_micros(100));
        assert!(pace.request(ceiling) > reduced);
    }
}

#[test]
fn changing_machine_budget_discards_unreachable_timings_and_keeps_drive_caps() {
    let mut pace = Pace::new(6, 8192);
    for (budget, expected) in [
        (8, 1),
        (8, 2),
        (8, 4),
        (8, 6),
        (3, 3),
        (1, 1),
        (5, 2),
        (5, 4),
        (5, 5),
        (8, 6),
    ] {
        let width = pace.request(budget);
        assert_eq!(width, expected);
        pace.observe(width, Duration::from_micros(420 / width as u64));
    }
    assert_eq!(pace.request(0), 1);
    assert_eq!(pace.previous, None);
    let mut optical = Pace::new(1, 8192);
    assert_eq!(optical.request(usize::MAX), 1);
}

#[test]
fn short_or_busy_reads_do_not_replace_a_complete_timing() {
    resources::worker_limit();
    let mut pace = Pace::new(8, 8192);
    let mut rows = &[0_u8; 15][..];
    let count = pace
        .read(&mut rows, |window, _| Some(window.len()))
        .unwrap();
    assert_eq!(count, 15);
    assert!(rows.is_empty());
    assert!(pace.previous.is_none());
    pace.observe(1, Duration::from_micros(100));
    let baseline = pace.previous;
    pace.observe(1, Duration::from_secs(2));
    assert_eq!(pace.previous, baseline);
}

#[test]
fn file_verification_stops_at_a_failed_window_and_keeps_a_ragged_tail() {
    resources::worker_limit();
    let rows: Vec<usize> = (0..1031).collect();
    for limit in [0, 1, 2, 3, 8, usize::MAX] {
        let visits: Vec<_> = rows.iter().map(|_| AtomicUsize::new(0)).collect();
        assert!(verify_files(&rows, limit, |_: &mut (), piece| {
            assert!(!piece.is_empty() && piece.len() <= 128);
            assert!(piece.windows(2).all(|ab| ab[1] == ab[0] + 1));
            for &i in piece {
                visits[i].fetch_add(1, Ordering::Relaxed);
            }
            true
        }));
        assert!(visits.iter().all(|n| n.load(Ordering::Relaxed) == 1));
        for bad in [0, 15, 16, 47, 128, 629, 1030] {
            assert!(!verify_files(&rows, limit, |_: &mut (), piece| {
                assert!(*piece.last().unwrap() < bad + 128);
                !piece.contains(&bad)
            }));
        }
    }
    assert!(verify_files::<usize, ()>(&[], 8, |_, _| panic!(
        "empty input"
    )));
}

#[test]
fn early_search_keeps_the_iterator_local_and_stops_at_the_first_matching_window() {
    resources::worker_limit();
    let total = ROW_BATCH * 3 + 93;
    for target in [0, 63, 64, 64 + ROW_BATCH, total - 1, total] {
        let mut fetched = 0;
        let inspected = AtomicUsize::new(0);
        let rows = (0..total).inspect(|_| fetched += 1);
        assert_eq!(
            any(rows, 256, |i| {
                inspected.fetch_add(1, Ordering::Relaxed);
                i == target
            }),
            target < total
        );
        let max = if target < 64 {
            target + 1
        } else {
            64 + ((target - 64) / ROW_BATCH + 1) * ROW_BATCH
        };
        assert!(fetched <= total.min(max));
        if target >= total {
            assert_eq!(inspected.into_inner(), total);
        }
    }
}

#[test]
fn uneven_parallel_partitions_keep_every_input_and_the_first_error_in_order() {
    for len in [0, 1, 31, 32, 63, 64, 127, 128, 129, 515] {
        let rows: Vec<usize> = (0..len).collect();
        let transform = |&n: &usize| if n % 13 == 7 { Err(n) } else { Ok(n * 3) };
        let expected: Vec<_> = rows.iter().map(transform).collect();
        assert_eq!(map(&rows, transform), expected);
        for width in [0, 1, 2, 3, 8, usize::MAX] {
            assert_eq!(map_limit(&rows, width, transform), expected);
        }
        let owned = rows.iter().map(|n| Box::new(*n)).collect();
        assert_eq!(map_owned(owned, |n| transform(&n)), expected);
    }
}

#[test]
fn nested_work_uses_the_caller_when_its_helper_budget_is_taken() {
    // Other tests can hold permits too. Request only the slots we actually
    // reserved, so no global reset, sleep or exclusive test process is needed.
    let held = Lease::take(MAX_WORKERS);
    let width = held.as_ref().map_or(1, |lease| lease.slots.count + 1);
    assert!(width <= MAX_WORKERS);
    let outer = thread::current().id();
    let rows: Vec<_> = (0..265).collect();
    let result = map_limit(&rows, width, |&n| {
        assert_eq!(thread::current().id(), outer);
        assert!(Lease::take(width).is_none());
        n
    });
    assert_eq!(result, rows);
    drop(held);

    // Jobs can also be nested from an actual helper. The nested calls must
    // complete even if the parent was granted all the available permits.
    let nested = map_limit(&rows, MAX_WORKERS, |&n| {
        if n % 64 == 0 {
            return map_limit(&rows, MAX_WORKERS, |&m| m + n)[0];
        }
        n
    });
    assert_eq!(nested, rows);
}

#[test]
fn slow_first_reader_does_not_hold_the_rest_of_its_window() {
    let pool = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let rows: Vec<_> = (0..32).collect();
    let (send, recv) = std::sync::mpsc::channel();
    let recv = Mutex::new(recv);
    let pieces = read_pieces(&rows, 2);
    let result = distribute(
        &pool,
        pieces,
        &mut test_slots(&AtomicUsize::new(0), 1),
        |piece| {
            if piece[0] == 0 {
                // Wait for the other reader to reach a file that would have
                // belonged to this reader with two fixed halves.
                recv.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
            } else if piece.contains(&12) {
                send.send(()).unwrap();
            }
            piece
        },
    );
    assert_eq!(result.concat(), rows);
    for width in 2..=MAX_WORKERS {
        for size in 8..=16 {
            let rows: Vec<_> = (0..width * size).collect();
            let pieces = read_pieces(&rows, width);
            assert!(pieces.len() > width && pieces.len() <= width * 4);
            assert!(pieces.iter().all(|piece| piece.len() <= 4));
            assert_eq!(pieces.concat(), rows);
        }
    }
}

#[test]
fn ordered_reads_are_lazy_bounded_and_keep_the_tail_in_input_order() {
    resources::worker_limit();
    let rows: Vec<usize> = (0..1031).collect();
    let cancel = AtomicBool::new(false);
    for width in [1, 2, 3, 8] {
        let reads = AtomicUsize::new(0);
        let prepare = |&n: &usize| {
            reads.fetch_add(1, Ordering::Relaxed);
            if n % 13 == 0 {
                thread::yield_now();
            }
            n
        };
        {
            let mut iter = ordered(&rows, width, &cancel, &prepare);
            assert_eq!(reads.load(Ordering::Relaxed), 0);
            for &n in &rows {
                assert_eq!(iter.next(), Some(n));
                assert!(reads.load(Ordering::Relaxed) <= n + 16 * width);
            }
            assert_eq!(iter.next(), None);
        }
        assert_eq!(reads.load(Ordering::Relaxed), rows.len());
    }
}

#[test]
fn cancellation_discards_buffered_reads_and_stops_scheduling() {
    let rows: Vec<_> = (0..257).collect();
    for width in [1, 2, 8] {
        let cancel = AtomicBool::new(false);
        let reads = AtomicUsize::new(0);
        let prepare = |&n: &usize| {
            reads.fetch_add(1, Ordering::Relaxed);
            n
        };
        {
            let mut iter = ordered(&rows, width, &cancel, &prepare);
            assert_eq!(iter.next(), Some(0));
            let before = reads.load(Ordering::Relaxed);
            cancel.store(true, Ordering::Relaxed);
            assert_eq!(iter.next(), None);
            assert_eq!(ordered(&rows, width, &cancel, &prepare).next(), None);
            assert_eq!(reads.load(Ordering::Relaxed), before);
        }
    }
}

#[test]
fn cancellation_inside_the_first_read_discards_even_a_single_item() {
    for (len, width) in [(1, 8), (128, 1), (128, 8)] {
        let rows: Vec<_> = (0..len).collect();
        let cancel = AtomicBool::new(false);
        let prepare = |&n: &usize| {
            if n == 0 {
                cancel.store(true, Ordering::Relaxed);
            }
            n
        };
        {
            assert_eq!(ordered(&rows, width, &cancel, &prepare).next(), None);
        }
    }
}

#[test]
fn a_single_pool_reuses_workers_preserves_borrows_and_recovers_after_panics() {
    let pool = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let caller = thread::current().id();
    let rows = [String::from("A"), String::from("B")];
    let used = AtomicUsize::new(0);
    let run = || {
        distribute(
            &pool,
            rows.iter().collect(),
            &mut test_slots(&used, 1),
            |s| {
                let thread = thread::current().id();
                if thread != caller {
                    assert!(Lease::take(MAX_WORKERS).is_none());
                }
                (thread, s.as_str())
            },
        )
    };
    let first = run();
    assert_eq!(first[0], (caller, "A"));
    assert_ne!(first[1].0, caller);
    assert_eq!(first[1].1, "B");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        distribute(&pool, vec![0, 1], &mut test_slots(&used, 1), |n| {
            assert_eq!(n, 0)
        });
    }));
    assert!(result.is_err());
    assert_eq!(used.load(Ordering::Relaxed), 0);
    for _ in 0..20 {
        assert_eq!(run(), first);
    }
}

#[test]
fn uneven_local_work_returns_once_in_order_and_accepts_only_on_the_caller() {
    resources::worker_limit();
    let caller = thread::current().id();
    let result = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let end = ROW_BATCH * 2 + 113;
    project(
        (0..end).filter(|i| i % 3 != 0),
        64,
        |i| {
            if i % 97 == 1 {
                thread::yield_now();
            }
            i
        },
        |value| {
            assert_eq!(thread::current().id(), caller);
            result.borrow_mut().push(value);
        },
    );
    assert_eq!(
        *result.borrow(),
        (0..end).filter(|i| i % 3 != 0).collect::<Vec<_>>()
    );
}

#[test]
fn contiguous_file_checks_include_boundaries_and_reject_any_failed_group() {
    resources::worker_limit();
    let rows: Vec<usize> = (0..1031).collect();
    for width in [0, 1, 2, 5, 8, usize::MAX] {
        let checked = AtomicUsize::new(0);
        assert!(all_limit(&rows, width, |piece| {
            assert!(piece.windows(2).all(|w| w[0] + 1 == w[1]));
            checked.fetch_add(piece.len(), Ordering::Relaxed);
            true
        }));
        assert_eq!(checked.load(Ordering::Relaxed), rows.len());
        for bad in [0, 127, 128, 515, 1030] {
            assert!(!all_limit(&rows, width, |piece| !piece.contains(&bad)));
        }
    }
    assert!(all_limit::<u8>(&[], 8, |_| panic!("empty input")));
}

#[test]
fn concurrent_owned_and_borrowed_batches_make_progress_without_duplicate_work() {
    resources::worker_limit();
    let rows: Vec<usize> = (0..4099).collect();
    thread::scope(|scope| {
        for n in 1..=8 {
            let rows = &rows;
            scope.spawn(move || {
                let _activity = resources::activity();
                for _ in 0..4 {
                    let owned = map_limit(rows, n, |i| Box::new(i + n));
                    assert_eq!(map_owned_limit(owned, n, |v| *v - n), *rows);
                }
            });
        }
    });
}

#[test]
fn small_requests_share_available_helpers_and_handle_a_lower_budget() {
    let used = AtomicUsize::new(0);
    assert_eq!(reserve(&used, 7, 1), 1);
    assert_eq!(reserve(&used, 7, 1), 1);
    assert_eq!(reserve(&used, 7, 3), 3);
    assert_eq!(reserve(&used, 2, 1), 0);
    assert_eq!(reserve(&used, 7, 7), 2);
    assert_eq!(reserve(&used, 7, 1), 0);
    used.fetch_sub(5, Ordering::Relaxed);
    assert_eq!(reserve(&used, 3, 4), 1);
    assert_eq!(used.load(Ordering::Relaxed), 3);
}

#[test]
fn concurrent_one_helper_requests_respect_one_total_capacity() {
    let used = AtomicUsize::new(0);
    let start = std::sync::Barrier::new(10);
    let finish = std::sync::Barrier::new(10);
    let grants = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..10 {
            scope.spawn(|| {
                start.wait();
                let n = reserve(&used, 4, 1);
                grants.fetch_add(n, Ordering::Relaxed);
                finish.wait();
                used.fetch_sub(n, Ordering::Relaxed);
            });
        }
    });
    assert_eq!(grants.load(Ordering::Relaxed), 4);
    assert_eq!(used.load(Ordering::Relaxed), 0);
}

#[test]
fn sorting_keeps_non_clone_rows_and_stable_ties_across_worker_boundaries() {
    struct Row(i32, usize);
    resources::worker_limit();
    for size in [
        0, 1, 1023, 2047, 2048, 2049, 4095, 4096, 4097, 6151, 8192, 13117,
    ] {
        let mut rows: Vec<_> = (0..size).map(|n| Row(((n * 197) % 17) as i32, n)).collect();
        let mut expected: Vec<_> = rows.iter().map(|r| (r.0, r.1)).collect();
        expected.sort_by_key(|r| std::cmp::Reverse(r.0));
        for _ in 0..2 {
            sort_by(&mut rows, |a, b| b.0.cmp(&a.0));
            assert_eq!(
                rows.iter().map(|r| (r.0, r.1)).collect::<Vec<_>>(),
                expected
            );
        }
    }
}

#[test]
fn projections_report_the_first_failure_and_never_inspect_a_later_window() {
    resources::worker_limit();
    let end = ROW_BATCH * 3 + 11;
    for fail_at in [0, 31, ROW_BATCH - 1, ROW_BATCH, ROW_BATCH + 19, end - 1] {
        let inspected = AtomicUsize::new(0);
        let caller = thread::current().id();
        let mut accepted = 0;
        let error = try_project(
            0..end,
            32,
            |i| {
                inspected.fetch_max(i, Ordering::Relaxed);
                if i == fail_at {
                    thread::yield_now();
                }
                (i, i >= fail_at)
            },
            |(i, bad)| {
                assert_eq!(thread::current().id(), caller);
                assert_eq!(i, accepted);
                if bad {
                    return Err(std::rc::Rc::new(i));
                }
                accepted += 1;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(*error, fail_at);
        assert_eq!(accepted, fail_at);
        assert_eq!(
            inspected.load(Ordering::Relaxed) / ROW_BATCH,
            fail_at / ROW_BATCH
        );
    }
}

#[test]
fn projections_finish_with_unknown_lengths_and_empty_tails() {
    resources::worker_limit();
    for n in [0, 1, 63, ROW_BATCH, ROW_BATCH * 2, ROW_BATCH * 2 + 17] {
        let mut output = Vec::new();
        let rows = (0..).take_while(|&i| i < n);
        try_project(rows, 0, Box::new, |item| {
            output.push(*item);
            Ok::<(), ()>(())
        })
        .unwrap();
        assert!(output.into_iter().eq(0..n));
    }
}

#[test]
fn sparse_batches_visit_each_row_once_and_deliver_only_matches_in_order() {
    resources::worker_limit();
    let caller = thread::current().id();
    for n in [0, 31, 64, ROW_BATCH - 1, ROW_BATCH, ROW_BATCH * 3 + 77] {
        let input: Vec<_> = (0..n).map(|i| i.to_string()).collect();
        for stride in [1, 113, ROW_BATCH, usize::MAX] {
            let seen: Vec<_> = (0..n).map(|_| AtomicUsize::new(0)).collect();
            let mut result = Vec::new();
            select(
                input.iter().enumerate(),
                64,
                |(i, label)| {
                    seen[i].fetch_add(1, Ordering::Relaxed);
                    (i % stride == 1 || stride == 1).then_some(label.as_str())
                },
                |name| {
                    assert_eq!(thread::current().id(), caller);
                    result.push(name);
                },
            );
            assert!(seen.iter().all(|v| v.load(Ordering::Relaxed) == 1));
            assert!(
                result.into_iter().eq(input
                    .iter()
                    .skip(usize::from(stride != 1))
                    .step_by(stride)
                    .map(String::as_str))
            );
        }
        let mut hits = 0;
        select(
            (0..).take_while(|&i| i < n),
            128,
            |_| None::<String>,
            |_| hits += 1,
        );
        assert_eq!(hits, 0);
    }
}

#[test]
fn disjoint_windows_update_non_sync_rows_once_without_moving_them() {
    resources::worker_limit();
    for len in [
        0,
        1,
        63,
        64,
        127,
        128,
        ROW_BATCH - 1,
        ROW_BATCH,
        2 * ROW_BATCH + 509,
    ] {
        let mut rows: Vec<_> = (0..len).map(|i| (i, Cell::new(0usize))).collect();
        for grain in [0, 64, 511, ROW_BATCH, usize::MAX] {
            for_each_mut(&mut rows, grain, |(index, seen)| {
                assert_eq!(seen.replace(*index + 1), 0);
            });
            for (i, (index, seen)) in rows.iter().enumerate() {
                assert_eq!((*index, seen.replace(0)), (i, i + 1));
            }
        }
    }
}

#[test]
fn nested_in_place_edits_and_small_batches_need_no_helpers() {
    let mut rows = vec![0; ROW_BATCH + 139];
    for_each_mut(&mut rows, 64, |x| {
        let mut inner = [0; 65];
        let here = thread::current().id();
        for_each_mut(&mut inner, 64, |value| {
            assert_eq!(here, thread::current().id());
            *value += 1;
        });
        *x = inner.into_iter().sum::<usize>();
    });
    assert!(rows.iter().all(|v| *v == 65));
}

#[test]
fn uneven_serial_windows_cannot_postpone_the_next_drive_trial_indefinitely() {
    let mut pace = Pace::for_batches(2);
    let mut sample = |width, cost| {
        assert_eq!(pace.request(8), width);
        pace.observe(width, Duration::from_micros(cost));
    };
    sample(1, 100);
    for _ in 0..10 {
        sample(2, 1200);
        // The scanner is already down to one reader. Even a slower last
        // file in each pair must not extend the four-window delay.
        for cost in [100, 500, 100, 500] {
            sample(1, cost);
        }
    }
    sample(2, 60);
    sample(2, 60);
}

#[test]
fn a_short_batch_cannot_erase_a_previous_drive_measurement_or_bind_the_next_stage() {
    let mut pace = Pace::for_batches(8);
    pace.observe(1, Duration::from_micros(120));
    pace.observe(2, Duration::from_micros(60));
    assert_eq!(pace.request(8), 4);
    let previous = pace.previous;
    let cancel = AtomicBool::new(false);
    for n in [0, 1, 15, 16, 31] {
        let rows: Vec<_> = (0..n).collect();
        assert!(pace.ordered(&rows, &cancel, &|&i| i).eq(0..n));
        assert!(pace.verify(&rows, |part| part == rows));
        assert_eq!(pace.previous, previous);
        assert_eq!(pace.request(8), 4);
    }
    // Repeat with less memory available, then start a different stage.
    assert_eq!(pace.request(1), 1);
    assert_eq!(pace.previous, None);
    let mut next = Pace::for_batches(2);
    assert_eq!(next.request(8), 1);
    next.observe(1, Duration::from_micros(120));
    assert_eq!(next.request(8), 2);
}

#[test]
fn consecutive_reads_keep_only_timings_and_drop_unconsumed_results_on_cancellation() {
    let mut pace = Pace::for_batches(8);
    let cancel = AtomicBool::new(false);
    let rows: Vec<_> = (0..1507).collect();
    for (index, batch) in rows.chunks(250).enumerate() {
        let id = |&n: &usize| (index, n);
        let mut results = pace.ordered(batch, &cancel, &id);
        assert_eq!(results.next(), Some((index, batch[0])));
        if index == 1 {
            cancel.store(true, Ordering::Relaxed);
            assert!(results.next().is_none());
            cancel.store(false, Ordering::Relaxed);
        } else {
            assert!(results.eq(batch[1..].iter().map(id)));
        }
    }
    assert!(pace.previous.is_some());
    assert!(!pace.verify(&rows[250..500], |b| !b.contains(&333)));
    assert!(pace.verify(&rows[500..750], |b| b.iter().all(|&n| n >= 500)));
}

#[test]
fn dense_maps_finish_each_window_before_inspecting_the_next() {
    resources::worker_limit();
    let len = 2 * ROW_BATCH + 71;
    let rows: Vec<_> = (0..len).collect();
    for width in [1, 2, 5, usize::MAX] {
        let count = AtomicUsize::new(0);
        let visit = |&i: &usize| {
            assert!(count.load(Ordering::Relaxed) >= i / ROW_BATCH * ROW_BATCH);
            count.fetch_add(1, Ordering::Relaxed);
            Cell::new(i)
        };
        let borrowed = map_limit(&rows, width, visit);
        assert_eq!(count.swap(0, Ordering::Relaxed), len);
        let owned: Vec<_> = rows.iter().copied().map(Cell::new).collect();
        let moved = map_owned_limit(owned, width, |cell| visit(&cell.into_inner()));
        assert_eq!(count.load(Ordering::Relaxed), len);
        assert!(borrowed.into_iter().map(Cell::into_inner).eq(0..len));
        assert!(moved.into_iter().map(Cell::into_inner).eq(0..len));
    }
}

#[test]
fn large_inline_values_reduce_staging_without_removing_worker_slots() {
    assert_eq!(map_window::<(), ()>(), ROW_BATCH);
    assert_eq!(map_window::<u64, u64>(), ROW_BATCH);
    assert_eq!(map_window::<[u8; 512], [u8; 512]>(), 1024);
    assert_eq!(map_window::<(), [u8; 1024]>(), 1024);
    assert_eq!(map_window::<[u8; 8192], [u8; 8192]>(), MAX_WORKERS * 32);
}

#[test]
fn failed_validation_never_starts_a_later_window() {
    let values: Vec<_> = (0..3 * ROW_BATCH + 13).collect();
    for width in [1, 2, 8] {
        for wrong in [0, ROW_BATCH - 1, ROW_BATCH, ROW_BATCH * 2 + 31] {
            let end = (wrong / ROW_BATCH + 1) * ROW_BATCH;
            assert!(!all_limit(&values, width, |part| {
                assert!(part.last().is_some_and(|&i| i < end));
                !part.contains(&wrong)
            }));
        }
    }
}

#[test]
fn panicking_maps_drop_every_input_and_result_and_release_their_grants() {
    struct Record<'a>(usize, &'a AtomicUsize);
    impl Drop for Record<'_> {
        fn drop(&mut self) {
            self.1.fetch_add(1, Ordering::Relaxed);
        }
    }
    resources::worker_limit();
    let len = 3 * ROW_BATCH + 15;
    for failed in [0, ROW_BATCH + 117, len - 1] {
        let dropped = AtomicUsize::new(0);
        let items = (0..len).map(|i| Record(i, &dropped)).collect();
        let result = std::panic::catch_unwind(|| {
            map_owned_limit(items, MAX_WORKERS, |record| {
                assert_ne!(record.0, failed);
                record
            })
        });
        assert!(result.is_err());
        assert_eq!(dropped.load(Ordering::Relaxed), len);
        assert!(!COORDINATING.get());
    }
}

#[test]
fn a_busy_verifier_releases_the_other_ranges_to_the_free_reader() {
    let pool = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let rows: Vec<usize> = (0..32).collect();
    let (send, recv) = std::sync::mpsc::channel();
    let recv = Mutex::new(recv);
    let seen: Vec<_> = rows.iter().map(|_| AtomicUsize::new(0)).collect();
    // Local state need not be Send or Sync, even on a shared pool.
    let check = |state: &mut std::rc::Rc<Cell<usize>>, part: &[usize]| {
        state.set(state.get() + part.len());
        for &index in part {
            assert_eq!(seen[index].fetch_add(1, Ordering::Relaxed), 0);
        }
        if part[0] == 0 {
            recv.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            assert_eq!(state.get(), 4);
        } else if part.last() == Some(&31) {
            assert_eq!(state.get(), 28);
            send.send(()).unwrap();
        }
        true
    };
    assert!(check_parts(
        &pool,
        &mut test_slots(&AtomicUsize::new(0), 1),
        &rows,
        4,
        &check
    ));
    assert!(seen.iter().all(|count| count.load(Ordering::Relaxed) == 1));
}

#[test]
fn failed_verification_leaves_unclaimed_ranges_untouched() {
    let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    for width in 2..=MAX_WORKERS {
        let rows: Vec<usize> = (0..width * 16).collect();
        let calls = AtomicUsize::new(0);
        assert!(!check_parts(
            &pool,
            &mut test_slots(&AtomicUsize::new(0), width - 1),
            &rows,
            4,
            &|_: &mut (), part| {
                assert!(part[0] < width * 4);
                calls.fetch_add(1, Ordering::Relaxed);
                false
            }
        ));
        assert!((1..=width).contains(&calls.into_inner()));
    }
}

#[test]
fn rejected_or_cancelled_reads_cannot_teach_the_drive_an_incomplete_timing() {
    let rows: Vec<usize> = (0..96).collect();
    let cancel = AtomicBool::new(false);
    let mut pace = Pace::for_batches(8);
    assert!(!pace.verify(&rows, |_| false));
    assert_eq!(pace.previous, None);
    assert_eq!(pace.width, 1);
    let visit = |&i: &usize| {
        if i == 3 {
            cancel.store(true, Ordering::Relaxed);
        }
        i
    };
    assert!(pace.ordered(&rows, &cancel, &visit).next().is_none());
    assert_eq!(pace.previous, None);
    assert_eq!(pace.width, 1);
    cancel.store(false, Ordering::Relaxed);
    assert!(pace.verify(&rows, |_| true));
    assert!(pace.previous.is_some());
}

fn test_slots(used: &AtomicUsize, count: usize) -> Slots<'_> {
    assert_eq!(reserve(used, count, count), count);
    Slots { used, count }
}

#[test]
fn a_finished_helper_returns_its_slot_while_the_caller_is_still_working() {
    // The only pool thread can run the notification only once it has
    // finished its piece. No dependency on processor count or sleep length.
    let pool = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    for checking in [true, false] {
        let used = AtomicUsize::new(0);
        let mut slots = test_slots(&used, 1);
        let (send, recv) = std::sync::mpsc::channel();
        let recv = Mutex::new(recv);
        let work = |index| {
            if index == 0 {
                recv.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
                let other_job = test_slots(&used, 1);
                assert_eq!(used.load(Ordering::Relaxed), 1);
                drop(other_job);
            } else {
                assert_eq!(used.load(Ordering::Relaxed), 1);
                let send = send.clone();
                pool.spawn(move || send.send(()).unwrap());
            }
            index
        };
        if checking {
            assert!(check_parts(
                &pool,
                &mut slots,
                &[0, 1],
                1,
                &|_: &mut (), part| work(part[0]) == part[0]
            ));
        } else {
            assert_eq!(distribute(&pool, vec![0, 1], &mut slots, work), [0, 1]);
        }
        drop(slots);
        assert_eq!(used.into_inner(), 0);
    }
}

#[test]
fn a_partial_dispatch_and_a_panicking_check_return_exactly_their_own_slots() {
    let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let used = AtomicUsize::new(0);
    let mut slots = test_slots(&used, 4);
    let unrelated = reserve(&used, 5, 1);
    assert_eq!(unrelated, 1);
    assert_eq!(distribute(&pool, vec![0, 1], &mut slots, |i| i), [0, 1]);
    assert_eq!(used.load(Ordering::Relaxed), 4);
    drop(slots);
    assert_eq!(used.fetch_sub(unrelated, Ordering::Relaxed), 1);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut slots = test_slots(&used, 2);
        check_parts(&pool, &mut slots, &[0, 1, 2], 1, &|_: &mut (), part| {
            assert_ne!(part[0], 1);
            true
        })
    }));
    assert!(result.is_err());
    assert_eq!(used.load(Ordering::Relaxed), 0);
}

#[test]
fn early_hits_limit_staging_and_nested_search_stays_lazy() {
    resources::worker_limit();
    let mut fetched = 0;
    let rows = (0..ROW_BATCH * 2).inspect(|_| fetched += 1);
    assert!(any(rows, 128, |i| i == 64));
    assert!((65..=64 + MAX_WORKERS * 128).contains(&fetched));

    let pool = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    pool.install(|| {
        let mut fetched = 0;
        let rows = (0..).inspect(|_| fetched += 1);
        assert!(any(rows, 128, |i| i == 535));
        assert_eq!(fetched, 536);
        let seen = Cell::new(0);
        let rows = (0..ROW_BATCH).inspect(|_| seen.set(seen.get() + 1));
        project(rows, 128, |i| i, |i| assert_eq!(seen.get(), i + 1));
    });
}

#[test]
fn large_projections_bound_read_ahead_on_failure_and_preserve_sparse_order() {
    resources::worker_limit();
    let window = map_window::<usize, [usize; 160]>();
    assert!(window < ROW_BATCH);
    let mut fetched = 0;
    let rows = (0..ROW_BATCH).inspect(|_| fetched += 1);
    let inspected = AtomicUsize::new(0);
    let err = try_project(
        rows,
        64,
        |i| {
            inspected.fetch_add(1, Ordering::Relaxed);
            [i; 160]
        },
        |row| Err(row[0]),
    );
    assert_eq!(err, Err(0));
    assert!(fetched <= window);
    assert!(inspected.into_inner() <= window);
    let mut accepted = Vec::new();
    select(
        (0..).take_while(|&i| i < window * 3 + 17),
        64,
        |i| (i % 29 == 0).then_some([i; 160]),
        |row| accepted.push(row[0]),
    );
    assert_eq!(
        accepted,
        (0..window * 3 + 17).step_by(29).collect::<Vec<_>>()
    );
}

#[test]
fn cancellation_releases_unread_results_even_if_the_iterator_is_kept() {
    let cancelled = AtomicBool::new(false);
    let input = [0; 160];
    let token = Arc::new(());
    let job = |_: &i32| Arc::clone(&token);
    let mut results = ordered(&input, MAX_WORKERS, &cancelled, &job);
    drop(results.next().unwrap());
    assert!(Arc::strong_count(&token) > 1);
    cancelled.store(true, Ordering::Relaxed);
    assert!(results.next().is_none());
    assert_eq!(Arc::strong_count(&token), 1);
    cancelled.store(false, Ordering::Relaxed);
    assert!(results.next().is_none());
}

#[test]
fn consecutive_read_runs_do_not_prefetch_past_gaps_or_sample_short_runs() {
    let rows: Vec<_> = (0..370).collect();
    let ranges = [0..0, 0..71, 75..76, 80..80, 90..121, 134..246, 260..370];
    let cancel = AtomicBool::new(false);
    for limit in [1, 2, MAX_WORKERS] {
        let high = AtomicUsize::new(0);
        let read = |&i: &usize| {
            high.fetch_max(i, Ordering::Relaxed);
            i
        };
        let spans = ranges.iter().map(|r| &rows[r.clone()]);
        let mut values = ordered_runs(spans, limit, &cancel, &read);
        for range in ranges.iter().filter(|r| !r.is_empty()) {
            for i in range.clone() {
                assert_eq!(values.next(), Some(i));
                assert!(high.load(Ordering::Relaxed) < range.end);
            }
        }
        assert!(values.next().is_none());
    }

    let mut pace = Pace::for_batches(2);
    pace.observe(1, Duration::from_micros(73));
    let previous = pace.previous;
    let short = [&rows[0..31], &rows[40..40], &rows[81..98]];
    assert!(ordered_with(short.into_iter(), &mut pace, &cancel, &|&i| i).eq((0..31).chain(81..98)));
    assert_eq!(pace.previous, previous);
    assert_eq!(pace.width, 2);
    let spans = (0..).map(|i| {
        if i == 4 {
            cancel.store(true, Ordering::Relaxed);
        }
        &rows[..0]
    });
    assert!(
        ordered_runs(spans, 8, &cancel, &|_| panic!("empty run"))
            .next()
            .is_none()
    );
}
