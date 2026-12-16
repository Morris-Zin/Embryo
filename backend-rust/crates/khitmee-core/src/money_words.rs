//! ERPNext `frappe.utils.data.money_in_words` for English sessions.

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

const ONES: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];

fn international_scales() -> [(u128, &'static str); 9] {
    [
        (10u128.pow(27), "octillion"),
        (10u128.pow(24), "septillion"),
        (10u128.pow(21), "sextillion"),
        (10u128.pow(18), "quintillion"),
        (10u128.pow(15), "quadrillion"),
        (10u128.pow(12), "trillion"),
        (10u128.pow(9), "billion"),
        (10u128.pow(6), "million"),
        (10u128.pow(3), "thousand"),
    ]
}

fn indian_scales() -> [(u128, &'static str); 3] {
    [
        (10u128.pow(7), "crore"),
        (10u128.pow(5), "lakh"),
        (10u128.pow(3), "thousand"),
    ]
}

fn words_under_100(n: u128) -> String {
    if n < 20 {
        return ONES[n as usize].to_string();
    }
    let ten = (n / 10) * 10;
    let unit = n % 10;
    let ten_word = match ten {
        20 => "twenty",
        30 => "thirty",
        40 => "forty",
        50 => "fifty",
        60 => "sixty",
        70 => "seventy",
        80 => "eighty",
        90 => "ninety",
        _ => unreachable!(),
    };
    if unit == 0 {
        ten_word.to_string()
    } else {
        format!("{ten_word}-{}", ONES[unit as usize])
    }
}

fn cardinal_with_scales(n: u128, scales: &[(u128, &'static str)]) -> String {
    if n < 100 {
        return words_under_100(n);
    }
    if n < 1000 {
        let hundreds = n / 100;
        let rest = n % 100;
        let mut out = format!("{} hundred", ONES[hundreds as usize]);
        if rest != 0 {
            out.push_str(" and ");
            out.push_str(&words_under_100(rest));
        }
        return out;
    }
    for &(scale, name) in scales {
        if n >= scale {
            let quotient = n / scale;
            let rest = n % scale;
            let mut out = cardinal_with_scales(quotient, scales);
            out.push(' ');
            out.push_str(name);
            if rest != 0 {
                out.push_str(if rest < 100 { " and " } else { ", " });
                out.push_str(&cardinal_with_scales(rest, scales));
            }
            return out;
        }
    }
    unreachable!()
}

/// `frappe.utils.data.in_words` for `en` / `en_IN` before `.title()`.
pub fn number_in_words_en(integer: u128, in_million: bool) -> String {
    if integer == 0 {
        return "zero".to_string();
    }
    let use_indian = !in_million && integer < 10_000_000_000;
    let raw = if use_indian {
        cardinal_with_scales(integer, &indian_scales())
    } else {
        cardinal_with_scales(integer, &international_scales())
    };
    raw.replace('-', " ")
}

fn python_title_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut new_word = true;
    for ch in s.chars() {
        if ch.is_ascii_alphabetic() {
            if new_word {
                out.push(ch.to_ascii_uppercase());
            } else {
                out.push(ch.to_ascii_lowercase());
            }
            new_word = false;
        } else {
            out.push(ch);
            new_word = true;
        }
    }
    out
}

pub struct CurrencyWordsSpec<'a> {
    pub main_currency: &'a str,
    pub fraction_currency: Option<&'a str>,
    pub fraction_units: Option<i32>,
    pub in_million: bool,
}

/// English-only `money_in_words(number, main_currency, fraction_currency)`.
pub fn money_in_words_en(number: Decimal, spec: &CurrencyWordsSpec<'_>) -> String {
    if number.is_sign_negative() {
        return String::new();
    }

    let fraction_units = spec.fraction_units.unwrap_or(0);
    let fraction_length = if fraction_units > 0 && spec.fraction_currency.is_some() {
        (fraction_units as f64).log10().ceil() as usize
    } else {
        0
    };
    let number = number.to_f64().unwrap_or(0.0);
    let formatted = format!("{:.*}", fraction_length, number);
    let mut parts = formatted.split('.');
    let main = parts.next().unwrap_or("0");
    let mut fraction = parts.next().unwrap_or("00").to_string();
    if fraction.len() < fraction_length {
        fraction.push_str(&"0".repeat(fraction_length - fraction.len()));
    }

    let main_value = main.parse::<u128>().unwrap_or(0);
    let fraction_value = fraction.parse::<u128>().unwrap_or(0);
    let fraction_scale = 10u128.pow(fraction_length as u32);
    let scaled_fraction_value = if fraction_units > 0 {
        fraction_value * (fraction_units as u128) / fraction_scale
    } else {
        0
    };
    let fraction_words =
        || python_title_ascii(&number_in_words_en(scaled_fraction_value, spec.in_million));

    let main_currency = spec.main_currency;
    let fraction_currency = spec.fraction_currency.unwrap_or("");
    let out = if main == "0" && matches!(fraction.as_str(), "0" | "00" | "000") {
        format!("{main_currency} Zero")
    } else if main == "0" {
        format!("{} {fraction_currency}", fraction_words())
    } else {
        let mut words = if main_currency == "DZD" {
            format!(
                "{} Dinars",
                python_title_ascii(&number_in_words_en(main_value, spec.in_million))
            )
        } else {
            format!(
                "{main_currency} {}",
                python_title_ascii(&number_in_words_en(main_value, spec.in_million))
            )
        };
        if fraction.parse::<u128>().unwrap_or(0) != 0 {
            words.push_str(" and ");
            words.push_str(&fraction_words());
            words.push(' ');
            words.push_str(fraction_currency);
        }
        words
    };

    if main_currency == "DZD" {
        format!("{out}.")
    } else {
        format!("{out} only.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usd() -> CurrencyWordsSpec<'static> {
        CurrencyWordsSpec {
            main_currency: "USD",
            fraction_currency: Some("Cent"),
            fraction_units: Some(100),
            in_million: true,
        }
    }

    #[test]
    fn money_words_cover_cents_zero_fraction_only_and_large_scales() {
        assert_eq!(
            money_in_words_en(Decimal::new(11506, 2), &usd()),
            "USD One Hundred And Fifteen and Six Cent only."
        );
        assert_eq!(money_in_words_en(Decimal::ZERO, &usd()), "USD Zero only.");
        assert_eq!(
            money_in_words_en(Decimal::new(6, 2), &usd()),
            "Six Cent only."
        );
        assert_eq!(
            money_in_words_en(Decimal::new(123456789, 2), &usd()),
            "USD One Million, Two Hundred And Thirty Four Thousand, Five Hundred And Sixty Seven and Eighty Nine Cent only."
        );
    }

    #[test]
    fn money_words_use_indian_grouping_and_python_float_formatting() {
        let indian = CurrencyWordsSpec {
            in_million: false,
            ..usd()
        };
        assert_eq!(
            money_in_words_en(Decimal::new(123456, 0), &indian),
            "USD One Lakh, Twenty Three Thousand, Four Hundred And Fifty Six only."
        );
        assert_eq!(
            money_in_words_en(Decimal::new(2675, 3), &usd()),
            "USD Two and Sixty Seven Cent only."
        );
    }

    #[test]
    fn money_words_use_ceil_fraction_length_like_python() {
        let spec = CurrencyWordsSpec {
            main_currency: "USD",
            fraction_currency: Some("Bit"),
            fraction_units: Some(20),
            in_million: true,
        };
        assert_eq!(money_in_words_en(Decimal::new(15, 1), &spec), "USD One and Ten Bit only.");
    }

    #[test]
    fn indian_overflow_falls_back_to_english_international_words() {
        let indian = CurrencyWordsSpec {
            in_million: false,
            ..usd()
        };
        assert_eq!(
            money_in_words_en(Decimal::new(10_000_000_000i64, 0), &indian),
            "USD Ten Billion only."
        );
    }
}
