//! What JavaScript did for the TypeScript build, where Rust differs: number to text,
//! string lengths and cuts in UTF-16 units. Answers keep their exact text across the port.

/// `String(x)` for a number: no `.0` on integers, exponents past 1e21 and below 1e-6.
pub fn num(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.abs() >= 1e21 || x.abs() < 1e-6 {
        let text = format!("{x:e}");
        return match text.split_once('e') {
            Some((mantissa, exp)) if !exp.starts_with('-') => format!("{mantissa}e+{exp}"),
            _ => text,
        };
    }
    format!("{x}")
}

/// `s.length`: UTF-16 code units.
pub fn units(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// The longest start of `s` within `n` UTF-16 units (`s.slice(0, n)` without half a character).
pub fn slice_units(s: &str, n: usize) -> &str {
    let mut used = 0;
    for (at, c) in s.char_indices() {
        used += c.len_utf16();
        if used > n {
            return &s[..at];
        }
    }
    s
}

/// `s.length > n ? `${s.slice(0, n - 1)}…` : s`: a cut that says it is one.
pub fn cut(s: &str, n: usize) -> String {
    if units(s) > n {
        format!("{}…", slice_units(s, n.saturating_sub(1)))
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_and_cuts_text_in_utf16_units() {
        assert_eq!(units("aé😀"), 4);
        assert_eq!(slice_units("ab😀c", 3), "ab");
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(cut("abcd", 4), "abcd");
        assert_eq!(num(8.0), "8");
        assert_eq!(num(12.5), "12.5");
    }
}
