use code_editor::{
    current_peak_memory_bytes, judge, nearest_rank_p99, Budget, EditorConfig, EditorError,
    MeasurementSample,
};

#[test]
fn measurement_judge_rejects_over_budget_and_empty() {
    let cfg = EditorConfig::default();
    let budget: Budget = cfg.budget();

    // Nearest-rank p99 formula verification
    let hundred: Vec<u64> = (1..=100).collect();
    assert_eq!(nearest_rank_p99(&hundred).unwrap(), (99, 99));
    let thousand: Vec<u64> = (1..=1000).collect();
    assert_eq!(nearest_rank_p99(&thousand).unwrap(), (990, 990));
    let one_oh_one: Vec<u64> = (1..=101).collect();
    assert_eq!(nearest_rank_p99(&one_oh_one).unwrap(), (100, 100));

    assert!(matches!(
        nearest_rank_p99(&[]),
        Err(EditorError::BudgetExceeded(_))
    ));

    // Exact boundary passes
    let exact = MeasurementSample {
        label: "exact-boundary".to_string(),
        open_ms: budget.open_ms,
        warmup_edits_us: vec![50_000; 10],
        edit_samples_us: vec![budget.edit_p99_us; 1000],
        max_stall_us: budget.max_stall_ms * 1000,
        peak_bytes: budget.peak_bytes,
        frame_ack_us: Some(vec![budget.input_present_p99_us; 100]),
        require_frame_ack: true,
    };
    let j = judge(&exact, &budget).expect("exact boundary sample must pass");
    assert_eq!(j.p99_rank_1_based, 990);
    assert_eq!(j.p99_us, budget.edit_p99_us);

    // Empty sample stream rejected
    let mut empty = exact.clone();
    empty.edit_samples_us.clear();
    assert!(matches!(
        judge(&empty, &budget),
        Err(EditorError::BudgetExceeded(_))
    ));

    // Over-budget open_ms rejected
    let mut slow_open = exact.clone();
    slow_open.open_ms = budget.open_ms + 1;
    assert!(matches!(
        judge(&slow_open, &budget),
        Err(EditorError::BudgetExceeded(_))
    ));

    // Over-budget edit p99 rejected
    let mut slow_p99 = exact.clone();
    slow_p99.edit_samples_us = vec![budget.edit_p99_us + 1; 1000];
    assert!(matches!(
        judge(&slow_p99, &budget),
        Err(EditorError::BudgetExceeded(_))
    ));

    // Stall-only breach where p99 is well within budget (990 at 1000 us, 10 at 150_000 us -> p99=1000, max=150_000 > 100_000)
    let mut stall_only = exact.clone();
    stall_only.edit_samples_us = vec![1_000; 990];
    stall_only.edit_samples_us.extend(vec![150_000; 10]);
    stall_only.max_stall_us = 150_000;
    assert!(matches!(
        judge(&stall_only, &budget),
        Err(EditorError::BudgetExceeded(_))
    ));

    // Zero or over-budget peak_bytes rejected
    let mut zero_mem = exact.clone();
    zero_mem.peak_bytes = 0;
    assert!(matches!(
        judge(&zero_mem, &budget),
        Err(EditorError::BudgetExceeded(_))
    ));
    let mut over_mem = exact.clone();
    over_mem.peak_bytes = budget.peak_bytes + 1;
    assert!(matches!(
        judge(&over_mem, &budget),
        Err(EditorError::BudgetExceeded(_))
    ));

    // Missing / empty / over-budget frame_ack when require_frame_ack=true
    let mut no_ack = exact.clone();
    no_ack.frame_ack_us = None;
    assert!(matches!(
        judge(&no_ack, &budget),
        Err(EditorError::BudgetExceeded(_))
    ));
    let mut empty_ack = exact.clone();
    empty_ack.frame_ack_us = Some(Vec::new());
    assert!(matches!(
        judge(&empty_ack, &budget),
        Err(EditorError::BudgetExceeded(_))
    ));
    let mut slow_ack = exact.clone();
    slow_ack.frame_ack_us = Some(vec![budget.input_present_p99_us + 1; 100]);
    assert!(matches!(
        judge(&slow_ack, &budget),
        Err(EditorError::BudgetExceeded(_))
    ));

    // Overflowed u64::MAX max_stall_ms budget must fail via checked_mul, never wrap
    let mut overflow_budget = budget;
    overflow_budget.max_stall_ms = u64::MAX;
    assert!(matches!(
        judge(&exact, &overflow_budget),
        Err(EditorError::BudgetExceeded(_))
    ));

    // Overflowed sample metric rejected
    let mut overflow_sample = exact;
    overflow_sample.max_stall_us = u64::MAX;
    assert!(matches!(
        judge(&overflow_sample, &budget),
        Err(EditorError::BudgetExceeded(_))
    ));

    // Real process peak memory API returns positive working set
    let mem = current_peak_memory_bytes().expect("peak memory query must succeed");
    assert!(mem > 0);
}
