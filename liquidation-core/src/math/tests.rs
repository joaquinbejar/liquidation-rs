use super::*;
use crate::types::LiquidationError;

#[test]
fn u256_mul_and_div_boundaries() {
    let p = U256::mul_u128(u128::MAX, u128::MAX);
    let (q, r) = p.div_rem_u128(u128::MAX).unwrap();
    assert_eq!(q, U256::from_u128(u128::MAX));
    assert_eq!(r, 0);

    let (q2, r2) = p.div_rem_u256(U256::from_u128(u128::MAX - 1)).unwrap();
    assert_eq!(q2, U256 { lo: 0, hi: 1 });
    assert_eq!(r2, U256::ONE);
    let recomposed = q2
        .mul_u256_u128(u128::MAX - 1)
        .unwrap()
        .checked_add(r2)
        .unwrap();
    assert_eq!(recomposed, p);
}

#[test]
fn i256_half_to_even_and_floor_up() {
    // 5 / 2 = 2.5 -> 2 (even); 7 / 2 = 3.5 -> 4 (even)
    assert_eq!(mul_div_i128(5, 1, 2, RoundingMode::HalfToEven).unwrap(), 2);
    assert_eq!(mul_div_i128(7, 1, 2, RoundingMode::HalfToEven).unwrap(), 4);
    // -5 / 2 = -2.5 -> -2; -7 / 2 = -3.5 -> -4
    assert_eq!(
        mul_div_i128(-5, 1, 2, RoundingMode::HalfToEven).unwrap(),
        -2
    );
    assert_eq!(
        mul_div_i128(-7, 1, 2, RoundingMode::HalfToEven).unwrap(),
        -4
    );

    // Floor / Up on negative values
    assert_eq!(mul_div_i128(-7, 1, 2, RoundingMode::Floor).unwrap(), -4);
    assert_eq!(mul_div_i128(-7, 1, 2, RoundingMode::Up).unwrap(), -3);
    assert_eq!(
        mul_div_i128(-7, 1, 2, RoundingMode::TowardZero).unwrap(),
        -3
    );
}

#[test]
fn i256_wide_i128_min_boundaries() {
    // Exact wide cancel: (i128::MIN * 2) / -2 == i128::MIN (exceeds i128::MAX positively if sign positive)
    let exact = mul_div_i128(i128::MIN, 2, 2, RoundingMode::Floor).unwrap();
    assert_eq!(exact, i128::MIN);
    assert_eq!(
        mul_div_i128(i128::MIN, -1, 1, RoundingMode::TowardZero),
        Err(LiquidationError::ArithmeticOverflow)
    );
}

#[test]
fn tick_rounding_exact() {
    // 101 / 1 with tick_size 5 -> floor = 100, ceil = 105
    assert_eq!(
        floor_to_tick(U256::from_u128(101), U256::ONE, 5).unwrap(),
        100
    );
    assert_eq!(
        ceil_to_tick(U256::from_u128(101), U256::ONE, 5).unwrap(),
        105
    );
    // Exact multiple stays identical under both
    assert_eq!(
        floor_to_tick(U256::from_u128(100), U256::ONE, 5).unwrap(),
        100
    );
    assert_eq!(
        ceil_to_tick(U256::from_u128(100), U256::ONE, 5).unwrap(),
        100
    );
}
