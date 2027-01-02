use super::LiquidationScratch;

#[test]
fn try_with_capacity_reserves_every_buffer() {
    let scratch = LiquidationScratch::try_with_capacity(8, 32, 4).unwrap();
    assert!(scratch.positions_buf.capacity() >= 8);
    assert!(scratch.ranked_buf.capacity() >= 8);
    assert!(scratch.intents_buf.capacity() >= 32);
    assert!(scratch.due_accounts_buf.capacity() >= 4);
    assert!(scratch.saved_qty_buf.capacity() >= 8);
    assert!(scratch.adl_candidates.capacity() >= 4);
    assert!(scratch.adl_order_buf.capacity() >= 4);
    assert!(scratch.adl_keys_buf.capacity() >= 4);
    assert!(scratch.adl_matches_buf.capacity() >= 4);
    assert!(scratch.pro_rata_legs_buf.capacity() >= 8);
    assert!(scratch.pro_rata_levels_buf.capacity() >= 32);
    assert!(scratch.pro_rata_contexts_buf.capacity() >= 8);
    assert!(scratch.depth_cursors_buf.capacity() >= 8);
    assert!(scratch.euclid_frames_buf.capacity() >= 192);
    assert!(scratch.euclid_queries_buf.capacity() >= 256);
}

#[test]
fn try_with_capacity_reports_overflow_in_every_argument() {
    assert!(LiquidationScratch::try_with_capacity(usize::MAX, 0, 0).is_err());
    assert!(LiquidationScratch::try_with_capacity(0, usize::MAX, 0).is_err());
    assert!(LiquidationScratch::try_with_capacity(0, 0, usize::MAX).is_err());
}
