//! Boundary tests for the checked `ContractErrorCode` conversions.
//! The generated module is not wired into the crate, so it is included by path.
extern crate alloc;

#[path = "../src/generated/errors.rs"]
#[allow(dead_code)]
mod errors;

use errors::ContractErrorCode;

#[test]
fn rejects_zero_and_unknown_codes() {
    assert_eq!(ContractErrorCode::from_code(0), None);
    assert_eq!(ContractErrorCode::try_from(0u32), Err(0));
    assert_eq!(ContractErrorCode::try_from(0i64), Err(0));
}

#[test]
fn rejects_u32_max_and_i64_max() {
    assert_eq!(ContractErrorCode::try_from(u32::MAX), Err(u32::MAX));
    assert_eq!(ContractErrorCode::try_from(i64::MAX), Err(i64::MAX));
}

#[test]
fn rejects_negative_and_overflowing_i64() {
    assert_eq!(ContractErrorCode::try_from(-1i64), Err(-1));
    let over = u32::MAX as i64 + 1;
    assert_eq!(ContractErrorCode::try_from(over), Err(over));
}

#[test]
fn round_trips_every_known_code() {
    for e in ContractErrorCode::ALL {
        assert_eq!(ContractErrorCode::try_from(e.code()), Ok(e));
        assert_eq!(ContractErrorCode::try_from(e.code() as i64), Ok(e));
        assert!(e.describe().contains(e.name()));
    }
}
