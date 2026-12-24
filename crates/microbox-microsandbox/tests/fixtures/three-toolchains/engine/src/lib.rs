//! CRC-32 as a shared library for Python.

pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 * (crc & 1))
        })
    })
}

/// # Safety
///
/// `data` points to `length` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn engine_crc32(data: *const u8, length: usize) -> u32 {
    // SAFETY: the caller's promise.
    crc32(unsafe { std::slice::from_raw_parts(data, length) })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_check_value_of_crc_32() {
        assert_eq!(super::crc32(b"123456789"), 0xCBF4_3926);
    }
}
