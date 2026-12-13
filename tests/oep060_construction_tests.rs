//! Callers outside the crate construct the public 68060 timing state from
//! its two public fields. The other CPU models keep their timing state
//! elsewhere, so this construction must keep compiling.

use m68k::core::timing_060::Oep060Timing;

#[test]
fn oep060_timing_is_constructible_from_its_public_fields() {
    let timing = Oep060Timing {
        branch_cache: Default::default(),
        pending_head: None,
    };
    assert_eq!(timing, Oep060Timing::default());
}
