use std::time::{Duration, Instant};
use zara_stock_checker::monitor::{
    compute_adaptive_delay_secs, compute_next_delay_secs, not_found_cooldown_secs,
    AdaptiveScheduler, ItemScheduleInput, LatencyEstimator, SchedulerDecision, StockTracker,
    MAX_BACKOFF_SECS,
};
use zara_stock_checker::zara::{
    build_ajax_url, extract_store_id, format_price_for_url, is_size_m, parse_akamai_meta_refresh,
    parse_product_json, FetchError, SizeAvailability, SizeInfo, ZaraClient,
};

const SAMPLE_URL_TR: &str = "https://www.zara.com/tr/tr/sample-jacket-p0001001.html?v1=999";

#[test]
fn size_m_matching_handles_edge_cases_strictly() {
    assert!(is_size_m("M"));
    assert!(is_size_m("m"));
    assert!(is_size_m(" M "));
    assert!(!is_size_m("M/L"));
    assert!(!is_size_m("S-M"));
    assert!(!is_size_m("XS"));
    assert!(!is_size_m("XXL"));
    assert!(!is_size_m(""));
}

#[test]
fn formats_prices_for_multiple_zara_regions() {
    assert_eq!(
        format_price_for_url(Some(429000), "https://www.zara.com/tr/tr/item.html"),
        "4.290,00 TL"
    );
    assert_eq!(
        format_price_for_url(Some(12990), "https://www.zara.com/us/en/item.html"),
        "$129.90"
    );
    assert_eq!(
        format_price_for_url(Some(7999), "https://www.zara.com/uk/en/item.html"),
        "£79.99"
    );
    assert_eq!(
        format_price_for_url(Some(8995), "https://www.zara.com/es/en/item.html"),
        "89,95 €"
    );
    assert_eq!(
        format_price_for_url(Some(129995), "https://www.zara.com/es/en/item.html"),
        "1.299,95 €"
    );
}

#[test]
fn fetch_error_localized_messages_switch_between_tr_and_en() {
    let err = FetchError::RateLimitedOrBlocked {
        status: 429,
        detail: "limit".to_string(),
    };
    assert!(err.display_localized("tr").contains("429"));
    assert!(err.display_localized("en").contains("HTTP 429"));
    assert!(err.display_localized("en").contains("backoff"));
}

#[test]
fn invalid_url_and_corrupt_json_fail_gracefully() {
    assert!(build_ajax_url("not-a-url", None).is_err());
    assert!(parse_product_json("", SAMPLE_URL_TR).is_err());
    assert!(parse_product_json("<html>Access Denied</html>", SAMPLE_URL_TR).is_err());
    assert!(parse_product_json("{}", SAMPLE_URL_TR).is_err());
    assert!(parse_product_json(r#"{"product":{"detail":{"colors":[]}}}"#, SAMPLE_URL_TR).is_err());
}

#[test]
fn falls_back_to_first_color_and_size_level_price_when_v1_missing() {
    let json = r#"{
        "product": {
            "id": 123,
            "name": "TEST CEKET",
            "detail": {
                "reference": "0001/001",
                "colors": [{
                    "productId": 999,
                    "name": "Bej",
                    "sizes": [
                        {"name": "M", "availability": "back_soon", "price": 199500}
                    ]
                }]
            }
        }
    }"#;
    let snap = parse_product_json(json, "https://www.zara.com/tr/tr/test-p0001001.html").unwrap();
    assert_eq!(snap.color_name, "Bej");
    assert_eq!(snap.display_reference, "0001/001");
    assert_eq!(snap.price_formatted, "1.995,00 TL");
    assert_eq!(snap.sizes.len(), 1);
    assert!(!snap.sizes[0].is_available);
    assert_eq!(snap.sizes[0].availability, SizeAvailability::BackSoon);
}

#[test]
fn stock_tracker_handles_empty_sizes_and_multi_target_sizes_without_duplicate_spam() {
    let targets = vec!["M".to_string(), "L".to_string()];
    let mut tracker = StockTracker::new();
    let empty_diff = tracker.evaluate(&[], &targets);
    assert!(!empty_diff.trigger_target_red_alert);
    assert!(empty_diff.newly_available_other_sizes.is_empty());

    let mk = |name: &str, av: SizeAvailability| SizeInfo {
        id: None,
        sku: None,
        name: name.to_string(),
        status_key: av.status_key().to_string(),
        status_label: av.label_tr().to_string(),
        is_available: av.is_available(),
        is_target_m: is_size_m(name),
        availability: av,
    };

    // ComingSoon -> LowOnStock triggers alert for M
    let d1 = tracker.evaluate(&[mk("M", SizeAvailability::LowOnStock)], &targets);
    assert!(d1.trigger_target_red_alert);
    assert_eq!(d1.newly_available_target_sizes, vec!["M".to_string()]);

    // LowOnStock -> InStock stays available, no duplicate trigger
    let d2 = tracker.evaluate(&[mk("M", SizeAvailability::InStock)], &targets);
    assert!(!d2.trigger_target_red_alert);
    assert!(d2.target_currently_available);

    // Second target size L comes in stock -> triggers alert for L only
    let d3 = tracker.evaluate(
        &[
            mk("M", SizeAvailability::InStock),
            mk("L", SizeAvailability::InStock),
        ],
        &targets,
    );
    assert!(d3.trigger_target_red_alert);
    assert_eq!(d3.newly_available_target_sizes, vec!["L".to_string()]);
}

#[test]
fn delay_computation_never_overflows_or_drops_below_safe_floor() {
    assert!(compute_next_delay_secs(0, 0) >= 24);
    assert!(compute_next_delay_secs(10_000, 0) <= 720);
    assert!(compute_next_delay_secs(45, u32::MAX) <= MAX_BACKOFF_SECS);
}

#[test]
fn fetch_error_session_reset_policy_matches_block_and_challenge_errors() {
    assert!(FetchError::RateLimitedOrBlocked {
        status: 403,
        detail: "blocked".to_string(),
    }
    .should_reset_session());
    assert!(FetchError::ChallengeFailed("pow failed".to_string()).should_reset_session());
    assert!(!FetchError::Network("timeout".to_string()).should_reset_session());
    assert!(!FetchError::ParseError("bad json".to_string()).should_reset_session());
    assert!(!FetchError::ProductNotFound(404).should_backoff());
    assert!(!FetchError::ProductNotFound(404).should_reset_session());
    assert!(FetchError::ProductNotFound(404)
        .display_localized("en")
        .contains("404"));
}

#[test]
fn stock_tracker_does_not_miss_restock_after_temporary_omission_or_empty_poll() {
    let targets = vec!["M".to_string()];
    let mk = |name: &str, av: SizeAvailability| SizeInfo {
        id: None,
        sku: None,
        name: name.to_string(),
        status_key: av.status_key().to_string(),
        status_label: av.label_tr().to_string(),
        is_available: av.is_available(),
        is_target_m: is_size_m(name),
        availability: av,
    };

    let mut tracker = StockTracker::new();
    let d1 = tracker.evaluate(
        &[
            mk("S", SizeAvailability::OutOfStock),
            mk("M", SizeAvailability::InStock),
        ],
        &targets,
    );
    assert!(d1.trigger_target_red_alert);

    // Empty poll should not corrupt state
    let d_empty = tracker.evaluate(&[], &targets);
    assert!(!d_empty.trigger_target_red_alert);

    // Next poll still has M in stock -> no duplicate spam
    let d_same = tracker.evaluate(
        &[
            mk("S", SizeAvailability::OutOfStock),
            mk("M", SizeAvailability::InStock),
        ],
        &targets,
    );
    assert!(!d_same.trigger_target_red_alert);

    // Zara omits M completely when sold out
    let d_omitted = tracker.evaluate(&[mk("S", SizeAvailability::OutOfStock)], &targets);
    assert!(!d_omitted.target_currently_available);

    // M returns -> MUST trigger red alert again
    let d_restocked = tracker.evaluate(
        &[
            mk("S", SizeAvailability::OutOfStock),
            mk("M", SizeAvailability::LowOnStock),
        ],
        &targets,
    );
    assert!(d_restocked.trigger_target_red_alert);
}

#[test]
fn extract_store_id_and_meta_refresh_handle_edge_cases() {
    let html = r#"<meta http-equiv="refresh"><meta http-equiv="refresh" content="3;url='/tr/tr/x.html?v1=1&amp;ajax=true'">"#;
    assert_eq!(
        parse_akamai_meta_refresh(html),
        Some((3, "/tr/tr/x.html?v1=1&ajax=true".to_string()))
    );

    let payload = format!(
        "{{\"mkSpots\":{{\"html\":\"{}\"}},\"analytics\":{{\"storeId\":\"10701\"}}}}",
        "ğüşıöç".repeat(200)
    );
    assert_eq!(
        extract_store_id(&payload, "https://www.zara.com/tr/tr/test.html").as_deref(),
        Some("10701")
    );
}

#[test]
fn adaptive_delay_and_ewma_congestion_respect_safety_bounds() {
    let mut est = LatencyEstimator::new();
    for _ in 0..5 {
        est.record_success(250);
    }
    let cf_rl = est.record_rate_limit();
    assert!(cf_rl >= 1.35 && cf_rl <= 1.75);

    for _ in 0..40 {
        let d_single = compute_adaptive_delay_secs(45, 0, 1, cf_rl);
        let d_multi = compute_adaptive_delay_secs(45, 0, 5, cf_rl);
        assert!(d_single >= 36);
        assert!(d_multi >= 15);
    }

    assert_eq!(not_found_cooldown_secs(0), 0);
    assert_eq!(not_found_cooldown_secs(1), 300);
    assert_eq!(not_found_cooldown_secs(10), 3600);

    let mut sched = AdaptiveScheduler::new();
    let t0 = Instant::now();
    let item_a = ItemScheduleInput {
        id: "a".to_string(),
        pinned: false,
        is_active_view: false,
        has_target_coming_or_back_soon: false,
        has_any_low_stock: false,
        all_targets_in_stock: false,
    };
    let item_b = ItemScheduleInput {
        id: "b".to_string(),
        pinned: false,
        is_active_view: false,
        has_target_coming_or_back_soon: false,
        has_any_low_stock: false,
        all_targets_in_stock: false,
    };
    sched.record_checked("a", t0, false);
    sched.record_checked("b", t0, true);
    // Item B just had a stock wave change -> Hawkes boost prioritizes it at equal elapsed time
    assert_eq!(
        sched.select_next(&[item_a, item_b], t0 + Duration::from_secs(30)),
        SchedulerDecision::RunNow("b".to_string())
    );
}



/// Optional live integration test. Set `ZARA_TEST_URL` and run:
/// `cargo test -- --ignored live_zara_client_fetches_product`
#[tokio::test]
#[ignore = "requires network access and a live ZARA_TEST_URL"]
async fn live_zara_client_fetches_product() {
    let url = std::env::var("ZARA_TEST_URL").expect("set ZARA_TEST_URL to a live zara.com URL");
    let client = ZaraClient::new().expect("client creation");

    let snap = client
        .fetch_product(&url)
        .await
        .expect("live Zara product fetch should succeed");
    println!("NAME={} REF={} COLOR={} PRICE={:?}", snap.name, snap.display_reference, snap.color_name, snap.price_formatted);
    println!("IMAGES={:#?}", snap.image_urls);
    println!("SIZES={:?}", snap.sizes.iter().map(|s| (&s.name, &s.status_key)).collect::<Vec<_>>());
    assert!(!snap.name.is_empty());
    assert!(!snap.sizes.is_empty());
    assert!(snap
        .image_url
        .as_deref()
        .map(|u| u.starts_with("https://"))
        .unwrap_or(false));
}
