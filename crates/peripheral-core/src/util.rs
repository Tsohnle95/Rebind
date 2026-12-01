//! Stable small hashes used for local identity tokens and evidence
//! fingerprints. Not cryptographic: these values never authenticate anything,
//! they only keep portable profiles and evidence free of serial numbers and
//! host paths.

/// FNV-1a 64-bit. The algorithm is fixed by this function body so a stored
/// token keeps its meaning across releases and platforms.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Lowercase hex fingerprint, truncated to `chars` hex characters (max 16).
pub fn fingerprint(bytes: &[u8], chars: usize) -> String {
    let chars = chars.clamp(4, 16);
    let full = format!("{:016x}", fnv1a64(bytes));
    full[..chars].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_matches_reference_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x85944171f73967e8);
    }

    #[test]
    fn fingerprint_length_is_bounded() {
        assert_eq!(fingerprint(b"device", 2).len(), 4);
        assert_eq!(fingerprint(b"device", 99).len(), 16);
    }
}
