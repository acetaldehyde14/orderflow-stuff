//! Map CME Globex futures and options roots onto the parent ES / NQ future.

const MONTH_CODES: &[u8] = b"FGHJKMNQUVXZ";

/// Parent equity-index future root for a Databento `asset`, `raw_symbol`, or `underlying`.
///
/// Quarterly options and futures use `ES` / `NQ`. Weekly, EOM, and weekday serials use
/// product codes such as `EW1`, `E1A`, `QN`, `QNE`, and `Q1A`.
pub fn parent_future_root(token: &str) -> Option<&'static str> {
    let symbol = first_symbol(token)?;
    if family_match(&symbol, "ES") || es_weekly_root(&symbol) {
        return Some("ES");
    }
    if family_match(&symbol, "NQ") || nq_weekly_root(&symbol) {
        return Some("NQ");
    }
    None
}

/// True when `token` belongs to the requested parent future root.
pub fn matches_parent_root(token: &str, root: &str) -> bool {
    parent_future_root(token).is_some_and(|parent| parent.eq_ignore_ascii_case(root))
        || token.eq_ignore_ascii_case(root)
}

fn first_symbol(token: &str) -> Option<String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let symbol = trimmed
        .split(|c: char| c.is_whitespace() || c == '-')
        .next()
        .unwrap_or(trimmed);
    Some(symbol.to_ascii_uppercase())
}

fn family_match(symbol: &str, root: &str) -> bool {
    if !symbol.starts_with(root) {
        return false;
    }
    rest_is_contract(&symbol[root.len()..])
}

fn es_weekly_root(symbol: &str) -> bool {
    prefixed_root(symbol, "EW") || weekday_serial(symbol, b'E')
}

fn nq_weekly_root(symbol: &str) -> bool {
    prefixed_root(symbol, "QNE") || prefixed_root(symbol, "QN") || weekday_serial(symbol, b'Q')
}

fn prefixed_root(symbol: &str, prefix: &str) -> bool {
    if !symbol.starts_with(prefix) {
        return false;
    }
    rest_is_contract(&symbol[prefix.len()..])
}

fn weekday_serial(symbol: &str, lead: u8) -> bool {
    let bytes = symbol.as_bytes();
    if bytes.len() < 3 || bytes[0] != lead {
        return false;
    }
    if !(b'1'..=b'5').contains(&bytes[1]) {
        return false;
    }
    if !(b'A'..=b'D').contains(&bytes[2]) {
        return false;
    }
    rest_is_contract(&symbol[3..])
}

fn rest_is_contract(rest: &str) -> bool {
    if rest.is_empty() {
        return true;
    }
    let bytes = rest.as_bytes();
    if bytes[0].is_ascii_digit() {
        return bytes.iter().all(|b| b.is_ascii_digit())
            || (bytes.len() >= 2
                && bytes[0].is_ascii_digit()
                && MONTH_CODES.contains(&bytes[1])
                && bytes[2..].iter().all(|b| b.is_ascii_digit()));
    }
    MONTH_CODES.contains(&bytes[0]) && bytes[1..].iter().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_es_weekly_eom_and_serial_roots() {
        for token in [
            "ES",
            "ESZ6",
            "EW",
            "EW1",
            "EW2",
            "EW3",
            "EW4",
            "EW1Z6",
            "E1A",
            "E2B",
            "E3C",
            "E4D",
            "E5A",
            "E1AZ6 C6100",
        ] {
            assert_eq!(parent_future_root(token), Some("ES"), "{token}");
        }
    }

    #[test]
    fn maps_nq_weekly_eom_and_serial_roots() {
        for token in [
            "NQ",
            "NQZ6",
            "QN",
            "QNE",
            "QN1",
            "QN2",
            "QN3",
            "QN4",
            "QN5",
            "QNEZ6",
            "Q1A",
            "Q2B",
            "Q3C",
            "Q4D",
            "Q5A",
            "QN1Z6 C22150",
        ] {
            assert_eq!(parent_future_root(token), Some("NQ"), "{token}");
        }
    }

    #[test]
    fn does_not_cross_map_es_and_nq() {
        assert!(!matches_parent_root("QN1", "ES"));
        assert!(!matches_parent_root("EW1", "NQ"));
        assert_eq!(parent_future_root("CLZ6"), None);
    }
}
