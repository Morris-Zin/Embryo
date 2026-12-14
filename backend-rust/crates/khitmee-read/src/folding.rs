//! Exact ERPNext `item_search.py::fold_text` + `search.py::_fold_search_text`
//! Unicode normalization and text folding, plus MariaDB LIKE escaping.
//!
//! Guarantees byte-for-byte parity on ASCII, accented Latin, Japanese kana,
//! Myanmar Unicode (including Myanmar digits `၀-၉` -> `0-9` and combining marks),
//! and Unicode casefolding (`ß` -> `ss`, `ς` -> `σ`).

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

/// Exact text folding matching `khitmee_ops.api.search._fold_search_text`:
/// - ASCII fast path: `to_ascii_lowercase()` (identical to Python `str.casefold()` on ASCII).
/// - Non-ASCII path:
///   1. Unicode NFKD decomposition.
///   2. Katakana (`U+30A1..=U+30F6`) -> Hiragana (`code - 0x60`).
///   3. Small Kana -> Full-size Hiragana.
///   4. Strip Unicode combining marks (`canonical_combining_class(ch) != 0`).
///   5. Fold Unicode decimal digits (e.g., Myanmar `၀-၉` U+1040..=U+1049) -> ASCII `'0'..='9'`.
///   6. Full Unicode casefold (`ß`/`ẞ` -> `"ss"`, `ς` -> `'σ'`, plus `ch.to_lowercase()`).
pub fn fold_text(input: &str) -> String {
    if input.is_ascii() {
        return input.to_ascii_lowercase();
    }

    let mut out = String::with_capacity(input.len());
    for raw_ch in input.nfkd() {
        if raw_ch.is_ascii() {
            out.push(raw_ch.to_ascii_lowercase());
            continue;
        }
        if canonical_combining_class(raw_ch) != 0 {
            continue;
        }
        let ch = fold_kana(raw_ch);
        if let Some(ascii_digit) = fold_unicode_decimal_digit(ch) {
            out.push(ascii_digit);
            continue;
        }
        push_casefolded(&mut out, ch);
    }
    out
}

/// Escape a string for MariaDB `LIKE ... ESCAPE '!'` patterns.
/// Exact match to `khitmee_ops.api.search._escape_like`.
pub fn escape_like(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '!' => out.push_str("!!"),
            '%' => out.push_str("!%"),
            '_' => out.push_str("!_"),
            other => out.push(other),
        }
    }
    out
}

/// Convert Katakana (`ァ..ヶ`) to Hiragana (`ぁ..ゖ`), then normalize small Hiragana to full-size.
#[inline]
fn fold_kana(ch: char) -> char {
    let cp = ch as u32;
    let hiragana = if (0x30A1..=0x30F6).contains(&cp) {
        // SAFETY: subtracting 0x60 from 0x30A1..=0x30F6 lands in 0x3041..=0x3096, all valid chars.
        char::from_u32(cp - 0x60).unwrap_or(ch)
    } else {
        ch
    };
    match hiragana {
        'ぁ' => 'あ',
        'ぃ' => 'い',
        'ぅ' => 'う',
        'ぇ' => 'え',
        'ぉ' => 'お',
        'っ' => 'つ',
        'ゃ' => 'や',
        'ゅ' => 'ゆ',
        'ょ' => 'よ',
        'ゎ' => 'わ',
        'ゕ' => 'か',
        'ゖ' => 'け',
        other => other,
    }
}

/// Fold Unicode `Nd` (Decimal_Number) digits from any script to ASCII `'0'..='9'`.
/// Includes Myanmar (`၀-၉`, `U+1040..=U+1049`), Myanmar Shan (`U+1090..=U+1099`),
/// Thai, Lao, Khmer, Devanagari, Arabic-Indic, Bengali, Tibetan, and all standard BMP/SMP `Nd` blocks.
#[inline]
fn fold_unicode_decimal_digit(ch: char) -> Option<char> {
    let cp = ch as u32;
    if cp <= 0x007F {
        return None;
    }
    // Contiguous 10-digit Unicode Nd zero codepoints (BMP + common SMP).
    const ZERO_BASES: &[u32] = &[
        0x0660, // Arabic-Indic
        0x06F0, // Extended Arabic-Indic
        0x07C0, // NKo
        0x0966, // Devanagari
        0x09E6, // Bengali
        0x0A66, // Gurmukhi
        0x0AE6, // Gujarati
        0x0B66, // Oriya
        0x0BE6, // Tamil
        0x0C66, // Telugu
        0x0CE6, // Kannada
        0x0D66, // Malayalam
        0x0DE6, // Sinhala Lith
        0x0E50, // Thai
        0x0ED0, // Lao
        0x0F20, // Tibetan
        0x1040, // Myanmar (၀-၉)
        0x1090, // Myanmar Shan
        0x17E0, // Khmer
        0x1810, // Mongolian
        0x1946, // Limbu
        0x19D0, // New Tai Lue
        0x1A80, // Tai Tham Hora
        0x1A90, // Tai Tham Tham
        0x1B50, // Balinese
        0x1BB0, // Sundanese
        0x1C40, // Lepcha
        0x1C50, // Ol Chiki
        0xA620, // Vai
        0xA8D0, // Saurashtra
        0xA900, // Kayah Li
        0xA9D0, // Javanese
        0xA9F0, // Myanmar Tai Laing
        0xAA50, // Cham
        0xABF0, // Meetei Mayek
        0xFF10, // Fullwidth (also covered by NFKD)
        0x104A0, // Osmanya
        0x11066, // Brahmi
        0x110F0, // Sora Sompeng
        0x11136, // Chakma
        0x111D0, // Sharada
        0x112F0, // Khudawadi
        0x11450, // Newa
        0x114D0, // Tirhuta
        0x11650, // Modi
        0x116C0, // Takri
        0x11730, // Ahom
        0x118E0, // Warang Citi
        0x11C50, // Bhaiksuki
        0x11D50, // Masaram Gondi
        0x11DA0, // Gunjala Gondi
        0x16A60, // Mro
        0x16B50, // Pahawh Hmong
        0x1D7CE, // Mathematical Bold
        0x1D7D8, // Mathematical Double-Struck
        0x1D7E2, // Mathematical Sans-Serif
        0x1D7EC, // Mathematical Sans-Serif Bold
        0x1D7F6, // Mathematical Monospace
        0x1E950, // Adlam
    ];

    // Binary search on sorted ZERO_BASES for O(log N) lookup.
    let idx = ZERO_BASES.partition_point(|&base| base <= cp);
    if idx > 0 {
        let base = ZERO_BASES[idx - 1];
        let offset = cp - base;
        if offset < 10 {
            return Some((b'0' + offset as u8) as char);
        }
    }
    None
}

/// Push full Unicode casefolded representation of `ch`, matching Python's `str.casefold()`
/// after NFKD + combining-mark stripping.
#[inline]
fn push_casefolded(out: &mut String, ch: char) {
    match ch {
        'ß' | 'ẞ' => out.push_str("ss"),
        'ς' => out.push('σ'),
        // Cherokee lowercase additions (CaseFolding.txt)
        '\u{13F8}'..='\u{13FD}' => {
            if let Some(mapped) = char::from_u32((ch as u32) - 8) {
                out.push(mapped);
            } else {
                out.push(ch);
            }
        }
        // Kelvin sign / Angstrom sign / etc. are already decomposed by NFKD,
        // and `to_lowercase()` handles all remaining Unicode letters cleanly.
        other => {
            for lower in other.to_lowercase() {
                if canonical_combining_class(lower) == 0 {
                    out.push(lower);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_fast_path_lowercases_and_preserves_wildcards() {
        assert_eq!(fold_text("ASCII Mixer 123"), "ascii mixer 123");
        assert_eq!(fold_text("KM-00001"), "km-00001");
        assert_eq!(fold_text("10% under_score!"), "10% under_score!");
    }

    #[test]
    fn latin_diacritics_and_casefold_match_python() {
        assert_eq!(fold_text("Éclair"), "eclair");
        assert_eq!(fold_text("İstanbul"), "istanbul");
        assert_eq!(fold_text("Straße"), "strasse");
        assert_eq!(fold_text("GROẞ"), "gross");
        assert_eq!(fold_text("Café Ñoño Ümlaut"), "cafe nono umlaut");
        assert_eq!(fold_text("ΌΣΟΣ"), "οσοσ");
    }

    #[test]
    fn myanmar_unicode_and_digits_fold_deterministically_and_idempotently() {
        assert_eq!(fold_text("၀၁၂၃၄၅၆၇၈၉"), "0123456789");
        assert_eq!(fold_text("KM-၀၀၃၂၇"), "km-00327");

        let fixture = "Phsar Select Baby Care 00327 မြန်မာ";
        let folded_fixture = fold_text(fixture);
        assert!(folded_fixture.contains("phsar select baby care 00327"));
        assert!(folded_fixture.contains(&fold_text("မြန်မာ")));
        assert_eq!(fold_text(&folded_fixture), folded_fixture);

        let missing = "မရှိသောကုန်ပစ္စည်း";
        let folded_missing = fold_text(missing);
        assert_eq!(fold_text(&folded_missing), folded_missing);
        assert!(!folded_fixture.contains(&folded_missing));
    }

    #[test]
    fn kana_and_fullwidth_fold_correctly() {
        assert_eq!(fold_text("カタカナ"), "かたかな");
        assert_eq!(fold_text("ァィゥェォッャュョ"), "あいうえおつやゆよ");
        assert_eq!(fold_text("ガパ"), "かは");
        assert_eq!(fold_text("ＡＢＣ１２３"), "abc123");
    }

    #[test]
    fn unicode_fold_idempotence_corpus() {
        let mut corpus: Vec<String> = (0x80u32..0x180)
            .chain(0x300..0x380)
            .chain((0x1F300..0x1F380).step_by(7))
            .chain(0x1000..0x1050)
            .filter_map(char::from_u32)
            .map(|c| c.to_string())
            .collect();
        corpus.extend([
            "ß".to_string(),
            "İstanbul".to_string(),
            "é𝄞\u{fdd0}".to_string(),
            "Phsar Select Baby Care 00327 မြန်မာ".to_string(),
            "မရှိသောကုန်ပစ္စည်း".to_string(),
        ]);
        for text in corpus {
            let folded = fold_text(&text);
            assert_eq!(
                fold_text(&folded),
                folded,
                "fold_text not idempotent for {text:?} -> {folded:?}"
            );
        }
    }

    #[test]
    fn escape_like_matches_python() {
        assert_eq!(escape_like("10% off_item!"), "10!% off!_item!!");
        assert_eq!(escape_like("plain"), "plain");
    }
}
