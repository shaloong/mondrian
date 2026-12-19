/// Parse an exact, case-insensitive 32-byte identity without accepting signs or prefixes.
/// Callers that own a canonical spelling (such as cache filenames) enforce it separately.
pub fn parse_sha256_hex(encoded: &str) -> Option<[u8; 32]> {
    let mut digest = [0; 32];
    if encoded.len() != digest.len() * 2 {
        return None;
    }
    for (byte, pair) in digest.iter_mut().zip(encoded.as_bytes().chunks_exact(2)) {
        let high = char::from(pair[0]).to_digit(16)?;
        let low = char::from(pair[1]).to_digit(16)?;
        *byte = ((high << 4) | low) as u8;
    }
    Some(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exact_hex_pairs_including_leading_zeroes() {
        assert_eq!(parse_sha256_hex(&"07".repeat(32)), Some([7; 32]));
        assert_eq!(parse_sha256_hex(&"Fa".repeat(32)), Some([0xfa; 32]));
        assert_eq!(parse_sha256_hex("07"), None);
        assert_eq!(parse_sha256_hex(&"00".repeat(33)), None);
        assert_eq!(parse_sha256_hex(&"+f".repeat(32)), None);
        assert_eq!(parse_sha256_hex(&format!("aé{}", "0".repeat(61))), None);
    }
}
