//! Number encodings of the vertex data: normalised bytes and IEEE 754 halves.

pub(crate) fn u16_le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
pub(crate) fn f32_le(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// nif.xml `normbyte` ("a float in the range -1.0:1.0, stored as a byte"): `b / 255 * 2 - 1`.
pub fn byte_to_float(b: u8) -> f32 {
    f32::from(b) / 255.0 * 2.0 - 1.0
}

/// Inverse of [`byte_to_float`]: clamp to [-1, 1], then `round((f + 1) / 2 * 255)` (midpoints
/// away from zero). Reproduces every byte that went through [`byte_to_float`].
pub fn float_to_byte(f: f32) -> u8 {
    let f = f.clamp(-1.0, 1.0);
    let v = (f + 1.0) / 2.0 * 255.0;
    f64::from(v).round() as u8
}

/// IEEE 754 half to f32.
pub fn half_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from((h >> 10) & 0x1F);
    let mant = u32::from(h & 0x3FF);
    let bits = match (exp, mant) {
        (0, 0) => sign,
        (0, m) => {
            // subnormal: normalize
            let mut e = 127 - 15 + 1;
            let mut m = m;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3FF) << 13)
        }
        (31, m) => sign | 0x7F80_0000 | (m << 13),
        (e, m) => sign | ((e + 127 - 15) << 23) | (m << 13),
    };
    f32::from_bits(bits)
}

/// f32 to IEEE 754 half, round to nearest, ties to even (the `half` crate). Every value a half
/// can hold converts back to the same bits; the terrain UVs (`k / 4096` with k a multiple of
/// 128 / level, and `1 - k / 4096`) are all exactly representable, so no rounding occurs for them.
pub fn f32_to_half(f: f32) -> u16 {
    half::f16::from_f32(f).to_bits()
}
