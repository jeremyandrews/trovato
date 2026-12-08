//! Locale conventions for visitor input and display.
use crate::{Currency, Money};
use std::fmt;

#[derive(Clone, Copy)]
enum Position {
    Before,
    BeforeSpace,
    AfterSpace,
}
struct Locale {
    decimal: char,
    group: char,
    position: Position,
}
impl Locale {
    fn for_tag(tag: &str) -> Self {
        use Position::*;
        const LOCALES: &[(&str, char, char, Position)] = &[
            ("en", '.', ',', Before),
            ("en-GB", '.', ',', Before),
            ("it", ',', '.', AfterSpace),
            ("de", ',', '.', AfterSpace),
            ("de-CH", '.', '’', BeforeSpace),
            ("fr", ',', ' ', AfterSpace),
            ("es", ',', '.', AfterSpace),
            ("nl", ',', '.', BeforeSpace),
            ("pt", ',', ' ', AfterSpace),
            ("pt-BR", ',', '.', BeforeSpace),
            ("ja", '.', ',', Before),
        ];
        let lookup = |tag: &str| LOCALES.iter().find(|row| row.0.eq_ignore_ascii_case(tag));
        let &(_, decimal, group, position) = lookup(tag)
            .or_else(|| {
                tag.split_once('-')
                    .and_then(|(language, _)| lookup(language))
            })
            .unwrap_or(&("en", '.', ',', Before));
        Self {
            decimal,
            group,
            position,
        }
    }
}
fn symbol(currency: Currency) -> &'static str {
    match currency.code() {
        "EUR" => "€",
        "USD" => "$",
        "GBP" => "£",
        "JPY" => "¥",
        code => code,
    }
}
/// Formats all fraction digits, including trailing zeros.
pub fn format(money: Money, locale: &str) -> String {
    let locale = Locale::for_tag(locale);
    let magnitude = money.amount_minor.unsigned_abs();
    let digits = usize::from(money.currency.exponent());
    let scale = 10u64.pow(u32::from(money.currency.exponent()));
    let whole = (magnitude / scale).to_string();
    let mut number = String::new();
    for (index, digit) in whole.char_indices() {
        if index != 0 && (whole.len() - index).is_multiple_of(3) {
            number.push(locale.group);
        }
        number.push(digit);
    }
    if digits > 0 {
        number.push(locale.decimal);
        number.push_str(&format!("{:0digits$}", magnitude % scale));
    }
    let sign = if money.is_negative() { "-" } else { "" };
    let unit = symbol(money.currency);
    match locale.position {
        Position::Before => format!("{sign}{unit}{number}"),
        Position::BeforeSpace => format!("{sign}{unit} {number}"),
        Position::AfterSpace => format!("{sign}{number} {unit}"),
    }
}
/// Why visitor input cannot be represented as money.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseError {
    /// Invalid digits, sign, currency marker or grouping.
    InvalidAmount,
    /// The currency cannot represent this many fraction digits.
    ExcessPrecision,
    /// Outside the signed minor unit range.
    Overflow,
}
impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidAmount => "invalid money amount",
            Self::ExcessPrecision => "too many fraction digits",
            Self::Overflow => "amount exceeds minor unit range",
        })
    }
}
impl std::error::Error for ParseError {}
/// Reads a signed local amount with an optional matching symbol or code.
/// Rejects excess fraction digits, including trailing zeros.
pub fn parse(input: &str, currency: Currency, locale: &str) -> Result<Money, ParseError> {
    let locale = Locale::for_tag(locale);
    let input = input.trim();
    let negative = input.starts_with('-');
    let mut number = input.strip_prefix('-').unwrap_or(input);
    for marker in [currency.code(), symbol(currency)] {
        if let Some(rest) = number
            .strip_prefix(marker)
            .or_else(|| number.strip_suffix(marker))
        {
            number = rest.trim();
            break;
        }
    }
    let (whole, fraction) = match number.split_once(locale.decimal) {
        Some((_, "")) => return Err(ParseError::InvalidAmount),
        pair => pair.unwrap_or((number, "")),
    };
    let precision = usize::from(currency.exponent());
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParseError::InvalidAmount);
    }
    if fraction.len() > precision {
        return Err(ParseError::ExcessPrecision);
    }
    let mut amount = 0i64;
    let mut append = |b: u8| {
        let digit = i64::from(b - b'0');
        amount = amount
            .checked_mul(10)
            .and_then(|n| {
                if negative {
                    n.checked_sub(digit)
                } else {
                    n.checked_add(digit)
                }
            })
            .ok_or(ParseError::Overflow)?;
        Ok(())
    };
    let grouped = whole.contains(locale.group);
    for (i, group) in whole.split(locale.group).enumerate() {
        if group.is_empty()
            || (grouped && (group.len() > 3 || (i > 0 && group.len() != 3)))
            || !group.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(ParseError::InvalidAmount);
        }
        for b in group.bytes() {
            append(b)?;
        }
    }
    for b in fraction
        .bytes()
        .chain(std::iter::repeat_n(b'0', precision - fraction.len()))
    {
        append(b)?;
    }
    Ok(Money {
        amount_minor: amount,
        currency,
    })
}
