//! The public 68060 timing API of m68k 0.17 still compiles and gives the
//! same values: the classifier, the register masks and the timing state.

use m68k::core::timing_060::reg_masks_060;
use m68k::core::timing_060::{
    F_BRANCH, F_DBCC, F_DEFINES_CCR, F_EA_INDEXED, F_READS_MEM, F_USES_CCR_LATE, Info060,
    Oep060Timing, OepClass, PendingHead060, classify_060_opcode, info_060,
};

#[test]
fn downstream_constructs_the_timing_state() {
    let timing = Oep060Timing {
        branch_cache: Default::default(),
        pending_head: None,
    };
    assert_eq!(timing, Oep060Timing::default());
    let head = PendingHead060 {
        def_mask: 0,
        defines_ccr: false,
        accessed_mem: false,
        head_cached: false,
    };
    assert_eq!(head, PendingHead060::default());
}

#[test]
fn info060_is_a_u16_with_the_original_flags() {
    let info = Info060(0u16);
    assert_eq!(info.class(), OepClass::PoepSoep);
    assert_eq!(info.cycles(), 0);
    assert_eq!(
        (F_BRANCH, F_DBCC, F_DEFINES_CCR, F_USES_CCR_LATE),
        (1 << 7, 1 << 8, 1 << 10, 1 << 11)
    );
    assert_eq!((F_EA_INDEXED, F_READS_MEM), (1 << 12, 1 << 14));
}

/// Values of e3e1671 (the classifier of m68k 0.17).
#[test]
fn the_classifier_gives_the_original_values() {
    let cases: [(u16, u16, (u16, u16)); 8] = [
        (0x7000, 0x0404, (0x0000, 0x0001)), // MOVEQ #0,D0
        (0xD081, 0x0404, (0x0003, 0x0001)), // ADD.L D1,D0
        (0x48E7, 0xC20A, (0xFFFF, 0xFFFF)), // MOVEM.L list,-(A7)
        (0x51C8, 0x098D, (0x0100, 0x0100)), // DBRA D0
        (0x6600, 0x089D, (0xFFFF, 0xFFFF)), // BNE
        (0x2030, 0x5404, (0xFFFF, 0x0001)), // MOVE.L (d8,A0,Xn),D0
        (0xE390, 0x0C05, (0x0001, 0x0001)), // ROXL.L #1,D0
        (0xF200, 0x2205, (0xFFFF, 0xFFFF)), // FPU general
    ];
    for (op, info, masks) in cases {
        assert_eq!(classify_060_opcode(op), Info060(info), "{op:#06x}");
        assert_eq!(info_060(op), Info060(info), "{op:#06x}");
        assert_eq!(reg_masks_060(op), masks, "{op:#06x}");
    }
    assert_eq!(info_060(0x48E7).class(), OepClass::PoepUntilLast);
    assert!(info_060(0x51C8).has(F_DBCC));
}

/// FNV-1a over every opcode's entry and masks, from e3e1671.
#[test]
fn the_whole_table_is_unchanged() {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for op in 0..=u16::MAX {
        let (used, defined) = reg_masks_060(op);
        for value in [info_060(op).0, used, defined] {
            hash = (hash ^ u64::from(value)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    assert_eq!(hash, 0xdef3_4723_3086_750e);
}
