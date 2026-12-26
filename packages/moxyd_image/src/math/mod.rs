use std::ops::{Add, Div};

/// Largest 8-bit and 16-bit sample, in the type that they are calculated in.
pub const MAX_8: u32 = u8::MAX as u32;
pub const MAX_16: u32 = u16::MAX as u32;

/// `a / b`, rounded to the nearest whole number.
pub fn div_round<T>(a: T, b: T) -> T
where
    T: Copy + Add<Output = T> + Div<Output = T> + From<u8>,
{
    (a + b / T::from(2)) / b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_to_the_nearest_number() {
        assert_eq!([4u32, 5, 6, 7].map(|a| div_round(a, 4)), [1, 1, 2, 2]);
        assert_eq!([4u64, 5, 7, 8].map(|a| div_round(a, 5)), [1, 1, 1, 2]);
        assert_eq!(div_round(0u32, 1), 0);
    }
}
