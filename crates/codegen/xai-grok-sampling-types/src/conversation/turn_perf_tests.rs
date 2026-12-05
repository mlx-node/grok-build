// mlx-node fork: per-turn perf totals over every model call.
use super::*;

fn call(ttft: f64, prefill_tps: f64, decode_tps: f64, prefill: u32, cached: u32) -> TurnPerf {
    TurnPerf {
        ttft_ms: Some(ttft),
        prefill_tokens_per_second: Some(prefill_tps),
        decode_tokens_per_second: Some(decode_tps),
        prefill_input_tokens: Some(prefill),
        cached_prefix_tokens: Some(cached),
        prefill_ms: None,
        prefill_tokens: None,
        prefill_calls: None,
    }
}

fn measured_call(
    ttft: f64,
    prefill_ms: f64,
    prefill_tokens: u32,
    decode_tps: f64,
    prefill_input: u32,
    cached: u32,
) -> TurnPerf {
    TurnPerf {
        ttft_ms: Some(ttft),
        prefill_tokens_per_second: Some(f64::from(prefill_tokens) / (prefill_ms / 1000.0)),
        decode_tokens_per_second: Some(decode_tps),
        prefill_input_tokens: Some(prefill_input),
        cached_prefix_tokens: Some(cached),
        prefill_ms: Some(prefill_ms),
        prefill_tokens: Some(prefill_tokens),
        prefill_calls: None,
    }
}

fn close(a: Option<f64>, b: f64) {
    let a = a.expect("value present");
    assert!((a - b).abs() < 1e-9, "{a} != {b}");
}

#[test]
fn two_calls_are_time_and_token_weighted() {
    let mut totals = TurnPerfTotals::default();
    // 2000 ms at 1000 tok/s = 2000 work tokens; 100 intervals at 50 tok/s = 2 s.
    totals.add_call(Some(&call(2000.0, 1000.0, 50.0, 2000, 100)), 101);
    // 500 ms at 200 tok/s = 100 work tokens; 300 intervals at 100 tok/s = 3 s.
    totals.add_call(Some(&call(500.0, 200.0, 100.0, 100, 4000)), 301);
    let perf = totals.finish().expect("perf");
    close(perf.ttft_ms, 2000.0);
    close(perf.prefill_ms, 2500.0);
    // 2100 work tokens / 2.5 s.
    close(perf.prefill_tokens_per_second, 840.0);
    close(perf.prefill_work_tokens(), 2100.0);
    // 400 intervals / 5 s.
    close(perf.decode_tokens_per_second, 80.0);
    assert_eq!(perf.prefill_input_tokens, Some(2100));
    assert_eq!(perf.cached_prefix_tokens, Some(4100));
    assert_eq!(perf.prefill_tokens, None);
    assert_eq!(perf.prefill_calls, None);
}

#[test]
fn first_call_ttft_wins_even_when_unreported() {
    let mut totals = TurnPerfTotals::default();
    totals.add_call(
        Some(&TurnPerf {
            decode_tokens_per_second: Some(40.0),
            ..Default::default()
        }),
        10,
    );
    totals.add_call(Some(&call(300.0, 1000.0, 40.0, 300, 0)), 10);
    let perf = totals.finish().expect("perf");
    assert_eq!(perf.ttft_ms, None);
    close(perf.prefill_ms, 300.0);
    close(perf.prefill_tokens_per_second, 1000.0);
}

#[test]
fn calls_missing_fields_are_skipped_per_field() {
    let mut totals = TurnPerfTotals::default();
    totals.add_call(Some(&call(1000.0, 600.0, 50.0, 600, 0)), 50);
    // ttft without a prefill rate, no counts, no decode rate.
    totals.add_call(
        Some(&TurnPerf {
            ttft_ms: Some(9000.0),
            ..Default::default()
        }),
        500,
    );
    // Unreported perf entirely.
    totals.add_call(None, 70);
    // Decode rate with zero output tokens.
    totals.add_call(
        Some(&TurnPerf {
            decode_tokens_per_second: Some(1.0),
            ..Default::default()
        }),
        0,
    );
    let perf = totals.finish().expect("perf");
    close(perf.ttft_ms, 1000.0);
    close(perf.prefill_ms, 1000.0);
    close(perf.prefill_tokens_per_second, 600.0);
    close(perf.decode_tokens_per_second, 50.0);
    assert_eq!(perf.prefill_input_tokens, Some(600));
    assert_eq!(perf.cached_prefix_tokens, Some(0));
}

#[test]
fn decode_total_uses_the_engines_interval_basis() {
    let decode = |tps: f64| TurnPerf {
        decode_tokens_per_second: Some(tps),
        ..Default::default()
    };
    let mut totals = TurnPerfTotals::default();
    // 1 interval at 1 tok/s = 1 s; 100 intervals at 100 tok/s = 1 s.
    totals.add_call(Some(&decode(1.0)), 2);
    totals.add_call(Some(&decode(100.0)), 101);
    // A single token has no decode interval.
    totals.add_call(Some(&decode(0.5)), 1);
    close(
        totals.finish().and_then(|p| p.decode_tokens_per_second),
        50.5,
    );
}

#[test]
fn no_reported_counters_stays_none() {
    let mut totals = TurnPerfTotals::default();
    assert_eq!(totals.finish(), None);
    totals.add_call(None, 12);
    totals.add_call(Some(&TurnPerf::default()), 3);
    assert_eq!(totals.finish(), None);
}

#[test]
fn merge_matches_one_accumulator_across_rounds() {
    let a = call(2000.0, 1000.0, 50.0, 2000, 100);
    let b = call(500.0, 200.0, 100.0, 100, 4000);
    let c = call(800.0, 700.0, 60.0, 560, 4100);
    let mut whole = TurnPerfTotals::default();
    whole.add_call(Some(&a), 100);
    whole.add_call(Some(&b), 300);
    whole.add_call(Some(&c), 30);

    let mut round1 = TurnPerfTotals::default();
    round1.add_call(Some(&a), 100);
    round1.add_call(Some(&b), 300);
    let mut round2 = TurnPerfTotals::default();
    round2.add_call(Some(&c), 30);
    let mut turn = TurnPerfTotals::default();
    turn.merge(&round1);
    turn.merge(&round2);
    assert_eq!(turn.finish(), whole.finish());
    close(turn.finish().and_then(|p| p.ttft_ms), 2000.0);
}

#[test]
fn old_turn_perf_without_prefill_ms_round_trips() {
    let old = r#"{"ttft_ms":450.2,"prefill_tokens_per_second":412.5,"decode_tokens_per_second":38.1,"prefill_input_tokens":200,"cached_prefix_tokens":2100}"#;
    let perf: TurnPerf = serde_json::from_str(old).expect("old perf parses");
    assert_eq!(perf.prefill_ms, None);
    assert_eq!(perf.ttft_ms, Some(450.2));
    // Old files fall back to ttft for the prefill time.
    close(perf.prefill_time_ms(), 450.2);
    close(perf.prefill_work_tokens(), 412.5 * 0.4502);
    let json = serde_json::to_string(&perf).expect("serializes");
    assert!(!json.contains("prefill_ms"), "{json}");
    assert_eq!(serde_json::from_str::<TurnPerf>(&json).unwrap(), perf);

    let new = TurnPerf {
        prefill_ms: Some(2500.0),
        ..perf
    };
    let json = serde_json::to_string(&new).expect("serializes");
    assert!(json.contains(r#""prefill_ms":2500.0"#), "{json}");
    assert_eq!(serde_json::from_str::<TurnPerf>(&json).unwrap(), new);
    assert_eq!(
        serde_json::from_str::<TurnPerf>("{}").unwrap(),
        TurnPerf::default()
    );
}

#[test]
fn small_prefill_uses_prefill_ms_then_ttft() {
    let at = |prefill_ms: Option<f64>, ttft: Option<f64>, tps: f64| TurnPerf {
        ttft_ms: ttft,
        prefill_ms,
        prefill_tokens_per_second: Some(tps),
        ..Default::default()
    };
    // 1000 tok/s × 0.5 s = 500 work tokens.
    assert_eq!(
        at(Some(500.0), Some(9000.0), 1000.0).small_prefill(),
        Some((500.0, 500.0))
    );
    // 1000 tok/s × 0.512 s = 512 work tokens: a throughput.
    assert_eq!(at(Some(512.0), None, 1000.0).small_prefill(), None);
    assert_eq!(
        at(None, Some(100.0), 1000.0).small_prefill(),
        Some((100.0, 100.0))
    );
    assert_eq!(at(None, None, 1000.0).small_prefill(), None);
}

#[test]
fn measured_prefill_calls_sum_tokens_ms_and_calls() {
    let mut totals = TurnPerfTotals::default();
    // Call 1: 400 ms TTFT, 300 ms measured prefill, 600 tokens.
    totals.add_call(
        Some(&measured_call(400.0, 300.0, 600, 50.0, 600, 100)),
        101,
    );
    // Call 2: 900 ms TTFT, 700 ms measured prefill, 1400 tokens.
    totals.add_call(
        Some(&measured_call(900.0, 700.0, 1400, 100.0, 1400, 2000)),
        301,
    );
    let perf = totals.finish().expect("perf");
    close(perf.ttft_ms, 400.0);
    close(perf.prefill_ms, 1000.0);
    assert_eq!(perf.prefill_tokens, Some(2000));
    assert_eq!(perf.prefill_calls, Some(2));
    // 2000 tokens / 1.0 s.
    close(perf.prefill_tokens_per_second, 2000.0);
    close(perf.prefill_work_tokens(), 2000.0);
    close(perf.decode_tokens_per_second, 80.0);
    assert_eq!(perf.prefill_input_tokens, Some(2000));
    assert_eq!(perf.cached_prefix_tokens, Some(2100));
}

#[test]
fn mixed_measured_and_unmeasured_never_mix_ttft_in_either_merge_order() {
    let measured_1 = measured_call(450.0, 300.0, 600, 50.0, 600, 100);
    let measured_2 = measured_call(800.0, 700.0, 1400, 100.0, 1400, 2000);
    // Legacy call with large TTFT and rate but no measured prefill pair.
    let legacy = call(5000.0, 900.0, 40.0, 4500, 0);

    // Direct accumulation: measured -> legacy -> measured.
    let mut direct = TurnPerfTotals::default();
    direct.add_call(Some(&measured_1), 101);
    direct.add_call(Some(&legacy), 41);
    direct.add_call(Some(&measured_2), 301);
    let perf = direct.finish().expect("perf");
    close(perf.ttft_ms, 450.0);
    close(perf.prefill_ms, 1000.0);
    assert_eq!(perf.prefill_tokens, Some(2000));
    assert_eq!(perf.prefill_calls, Some(2));
    close(perf.prefill_tokens_per_second, 2000.0);

    // Merge order A: measured round first, legacy round second.
    let mut measured_round = TurnPerfTotals::default();
    measured_round.add_call(Some(&measured_1), 101);
    measured_round.add_call(Some(&measured_2), 301);
    let mut legacy_round = TurnPerfTotals::default();
    legacy_round.add_call(Some(&legacy), 41);

    let mut merged_a = TurnPerfTotals::default();
    merged_a.merge(&measured_round);
    merged_a.merge(&legacy_round);
    let perf_a = merged_a.finish().expect("perf_a");
    close(perf_a.ttft_ms, 450.0);
    close(perf_a.prefill_ms, 1000.0);
    assert_eq!(perf_a.prefill_tokens, Some(2000));
    assert_eq!(perf_a.prefill_calls, Some(2));
    close(perf_a.prefill_tokens_per_second, 2000.0);

    // Merge order B: legacy round first, measured round second.
    let mut merged_b = TurnPerfTotals::default();
    merged_b.merge(&legacy_round);
    merged_b.merge(&measured_round);
    let perf_b = merged_b.finish().expect("perf_b");
    // First call's ttft comes from the legacy round, but prefill totals stay purely measured.
    close(perf_b.ttft_ms, 5000.0);
    close(perf_b.prefill_ms, 1000.0);
    assert_eq!(perf_b.prefill_tokens, Some(2000));
    assert_eq!(perf_b.prefill_calls, Some(2));
    close(perf_b.prefill_tokens_per_second, 2000.0);
}

#[test]
fn invalid_or_unpaired_measured_prefill_is_ignored() {
    let mut totals = TurnPerfTotals::default();
    // Unpaired prefill_ms without prefill_tokens.
    totals.add_call(
        Some(&TurnPerf {
            prefill_ms: Some(250.0),
            ..Default::default()
        }),
        10,
    );
    // Unpaired prefill_tokens without prefill_ms.
    totals.add_call(
        Some(&TurnPerf {
            prefill_tokens: Some(500),
            ..Default::default()
        }),
        10,
    );
    // Zero / negative / non-finite prefill_ms or zero prefill_tokens.
    for (ms, tokens) in [
        (0.0, 500),
        (-10.0, 500),
        (f64::NAN, 500),
        (f64::INFINITY, 500),
        (250.0, 0),
    ] {
        totals.add_call(
            Some(&TurnPerf {
                prefill_ms: Some(ms),
                prefill_tokens: Some(tokens),
                ..Default::default()
            }),
            10,
        );
    }
    assert_eq!(totals.finish(), None);
}

#[test]
fn measured_prefill_serde_round_trip_and_unmeasured_omits_keys() {
    let mut measured_totals = TurnPerfTotals::default();
    measured_totals.add_call(
        Some(&measured_call(500.0, 400.0, 800, 50.0, 800, 1200)),
        101,
    );
    let measured = measured_totals.finish().expect("measured perf");
    let json = serde_json::to_string(&measured).expect("serializes");
    assert!(json.contains(r#""prefill_ms":400.0"#), "{json}");
    assert!(json.contains(r#""prefill_tokens":800"#), "{json}");
    assert!(json.contains(r#""prefill_calls":1"#), "{json}");
    assert_eq!(serde_json::from_str::<TurnPerf>(&json).unwrap(), measured);

    let mut legacy_totals = TurnPerfTotals::default();
    legacy_totals.add_call(Some(&call(500.0, 800.0, 50.0, 400, 1200)), 101);
    let legacy = legacy_totals.finish().expect("legacy perf");
    assert_eq!(legacy.prefill_tokens, None);
    assert_eq!(legacy.prefill_calls, None);
    let legacy_json = serde_json::to_string(&legacy).expect("serializes");
    assert!(legacy_json.contains(r#""prefill_ms":500.0"#), "{legacy_json}");
    assert!(!legacy_json.contains("prefill_tokens\""), "{legacy_json}");
    assert!(!legacy_json.contains("prefill_calls"), "{legacy_json}");
    assert_eq!(
        serde_json::from_str::<TurnPerf>(&legacy_json).unwrap(),
        legacy
    );
}

#[test]
fn prefill_work_tokens_prefers_measured_pair() {
    let perf = TurnPerf {
        prefill_ms: Some(400.0),
        prefill_tokens: Some(300),
        // Even if rate disagrees or is absent, measured pair wins.
        prefill_tokens_per_second: None,
        ..Default::default()
    };
    close(perf.prefill_work_tokens(), 300.0);
    assert_eq!(perf.small_prefill(), Some((300.0, 400.0)));

    let large = TurnPerf {
        prefill_ms: Some(400.0),
        prefill_tokens: Some(600),
        prefill_tokens_per_second: Some(1500.0),
        ..Default::default()
    };
    close(large.prefill_work_tokens(), 600.0);
    assert_eq!(large.small_prefill(), None);
}

#[test]
fn small_prefill_uses_per_call_threshold_for_measured_turns() {
    // Three 200-token measured calls sum to 600 >= 512, but average 200 < 512 per call.
    let mut totals = TurnPerfTotals::default();
    for _ in 0..3 {
        totals.add_call(Some(&measured_call(150.0, 100.0, 200, 50.0, 200, 1000)), 21);
    }
    let three_small = totals.finish().expect("perf");
    assert_eq!(three_small.prefill_tokens, Some(600));
    assert_eq!(three_small.prefill_calls, Some(3));
    close(three_small.prefill_work_tokens(), 600.0);
    assert_eq!(three_small.small_prefill(), Some((600.0, 300.0)));

    // A single 600-token measured call (with prefill_calls = Some(1) or None) is throughput.
    for calls in [Some(1), None, Some(0)] {
        let single_large = TurnPerf {
            prefill_ms: Some(300.0),
            prefill_tokens: Some(600),
            prefill_calls: calls,
            prefill_tokens_per_second: Some(2000.0),
            ..Default::default()
        };
        close(single_large.prefill_work_tokens(), 600.0);
        assert_eq!(
            single_large.small_prefill(),
            None,
            "prefill_calls={calls:?}"
        );
    }

    // Exact per-call boundary: 3 × 512 = 1536 tokens averages 512.0 >= 512 -> throughput.
    let at_boundary = TurnPerf {
        prefill_ms: Some(900.0),
        prefill_tokens: Some(1536),
        prefill_calls: Some(3),
        prefill_tokens_per_second: Some(1536.0 / 0.9),
        ..Default::default()
    };
    close(at_boundary.prefill_work_tokens(), 1536.0);
    assert_eq!(at_boundary.small_prefill(), None);
}
