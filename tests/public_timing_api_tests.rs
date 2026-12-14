//! The public timing API that callers outside the crate use: these items
//! must stay constructible and importable.

use m68k::core::timing_040::{
    CYC_040_BRANCH_NOT_TAKEN, CYC_040_BRANCH_TAKEN, CYC_040_CACHE_OP, CYC_040_DBCC_EXPIRED,
    CYC_040_DBCC_TAKEN, CYC_040_FLOW_MIN,
};
use m68k::core::timing_060::Oep060Timing;

#[test]
fn oep060_timing_is_constructible_from_its_public_fields() {
    let timing = Oep060Timing {
        branch_cache: Default::default(),
        pending_head: None,
    };
    assert_eq!(timing, Oep060Timing::default());
}

#[test]
fn legacy_68040_constants_keep_their_values() {
    assert_eq!(
        [
            CYC_040_BRANCH_TAKEN,
            CYC_040_BRANCH_NOT_TAKEN,
            CYC_040_DBCC_TAKEN,
            CYC_040_DBCC_EXPIRED,
            CYC_040_FLOW_MIN,
            CYC_040_CACHE_OP,
        ],
        [3, 2, 3, 3, 4, 12]
    );
}
