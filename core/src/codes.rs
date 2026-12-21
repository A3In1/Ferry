//! P8.2: one-time codes in incoming texts. The phone runs this on each text and sends a Code
//! event when it finds one; every computer then offers Copy.
//!
//! A code is 4 to 8 digits, or 4 to 8 letters and digits with at least one digit, in a text
//! that also contains a code keyword (a short list per language). Phone numbers, amounts,
//! dates, times and long numbers are skipped. When several candidates qualify, the one nearest
//! a keyword wins.

/// Words that mark a text as carrying a code, lower case (English, Spanish, Portuguese,
/// French, German, Italian, Dutch, Hindi, Indonesian).
const KEYWORDS: &[&str] = &[
    "code",
    "otp",
    "passcode",
    "pin",
    "verification",
    "verify",
    "one-time",
    "one time",
    "security",
    "login",
    "log in",
    "sign in",
    "sign-in",
    "2fa",
    "authentication",
    "código",
    "codigo",
    "clave",
    "verificación",
    "verificacion",
    "contraseña",
    "senha",
    "verificação",
    "verificacao",
    "vérification",
    "mot de passe",
    "bestätigungscode",
    "bestatigungscode",
    "sicherheitscode",
    "kennwort",
    "codice",
    "verifica",
    "verificatie",
    "toegangscode",
    "कोड",
    "ओटीपी",
    "kode",
    "verifikasi",
];

/// The code in `text`, if it carries one.
pub fn extract(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let keyword_at: Vec<usize> = KEYWORDS
        .iter()
        .flat_map(|k| lower.match_indices(k).map(|(i, _)| i))
        .collect();
    if keyword_at.is_empty() {
        return None;
    }
    // candidates: runs of letters and digits, with their byte offset
    let mut best: Option<(usize, String)> = None;
    let bytes: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < bytes.len() {
        let (start, c) = bytes[i];
        if !c.is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < bytes.len() && (bytes[j].1.is_ascii_alphanumeric() || is_joiner(&bytes, j)) {
            j += 1;
        }
        let end = bytes.get(j).map_or(text.len(), |b| b.0);
        let raw = &text[start..end];
        let before = if i > 0 { Some(bytes[i - 1].1) } else { None };
        let after = bytes.get(j).map(|b| b.1);
        if let Some(code) = candidate(raw, before, after) {
            let dist = keyword_at
                .iter()
                .map(|&k| k.abs_diff(start))
                .min()
                .unwrap_or(usize::MAX);
            if best.as_ref().is_none_or(|(d, _)| dist < *d) {
                best = Some((dist, code));
            }
        }
        i = j.max(i + 1);
    }
    best.map(|(_, c)| c)
}

/// A dash or space inside a digit group ("123-456", "123 456") joins it into one code.
fn is_joiner(chars: &[(usize, char)], j: usize) -> bool {
    let c = chars[j].1;
    (c == '-' || c == ' ')
        && j > 0
        && j + 1 < chars.len()
        && chars[j - 1].1.is_ascii_digit()
        && chars[j + 1].1.is_ascii_digit()
        // only one joiner, splitting the code into two halves of 3 or 4
        && group_len(chars, j, -1) >= 3
        && group_len(chars, j, 1) >= 3
        && group_len(chars, j, -1) + group_len(chars, j, 1) <= 8
}

fn group_len(chars: &[(usize, char)], j: usize, dir: isize) -> usize {
    let mut n = 0;
    let mut k = j as isize + dir;
    while k >= 0 && (k as usize) < chars.len() && chars[k as usize].1.is_ascii_digit() {
        n += 1;
        k += dir;
    }
    n
}

fn candidate(raw: &str, before: Option<char>, after: Option<char>) -> Option<String> {
    let code: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let digits = code.chars().filter(char::is_ascii_digit).count();
    if !(4..=8).contains(&code.len()) || digits == 0 {
        return None;
    }
    // amounts, phone numbers, times and dates
    if matches!(
        before,
        Some('$' | '€' | '£' | '₹' | '+' | '#' | ':' | '/' | '.')
    ) || matches!(after, Some(':' | '/' | '%'))
    {
        return None;
    }
    let letters = code.len() - digits;
    if letters > 0 {
        // mixed codes must be upper case or all-caps-with-digits ("G-123456" style is handled
        // as digits); words like "2fa" or "abc1" in plain prose are not codes
        if code.chars().any(|c| c.is_ascii_lowercase()) || digits < 2 {
            return None;
        }
    }
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_codes() {
        let cases = [
            ("Your verification code is 482913.", Some("482913")),
            ("G-123456 is your Google verification code.", Some("123456")),
            ("Use 7731 to sign in. Don't share it.", Some("7731")),
            (
                "Your OTP for txn of Rs. 2,500 at AMAZON is 918273. Valid 10 mins.",
                Some("918273"),
            ),
            ("Tu código de verificación es 5521", Some("5521")),
            ("Votre code: 843 921", Some("843921")),
            ("Ihr Bestätigungscode lautet 66104", Some("66104")),
            ("Your login code: AB12CD", Some("AB12CD")),
            ("आपका ओटीपी 4821 है", Some("4821")),
        ];
        for (text, want) in cases {
            assert_eq!(extract(text).as_deref(), want, "{text}");
        }
    }

    #[test]
    fn skips_non_codes() {
        let cases = [
            "See you at 1830 near the station",            // no keyword
            "Call me on +4915112345678 about the code",    // a phone number
            "Your code expires at 10:30",                  // a time only
            "Paid $2500 with code applied",                // an amount
            "Enter the code we emailed you",               // no code at all
            "Order 123456789 shipped, tracking code soon", // 9 digits
            "Use promo code summer to save",               // letters only
        ];
        for text in cases {
            assert_eq!(extract(text), None, "{text}");
        }
    }

    #[test]
    fn nearest_to_the_keyword_wins() {
        let t = "Ref 5555. Your code is 1234. Call 0000 for help";
        assert_eq!(extract(t).as_deref(), Some("1234"));
    }
}
