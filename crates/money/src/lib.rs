//! Currency amounts in integer minor units.
mod currencies;
mod locale;
pub use locale::{ParseError, format, parse};
use serde::{Deserialize, Deserializer, Serialize};
use std::{cmp::Ordering, fmt};

/// An active ISO 4217 code from the bundled currency list.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Currency(&'static str, u8);

/// The input was absent from ISO 4217 List One.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownCurrency;
impl fmt::Display for UnknownCurrency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown ISO 4217 currency")
    }
}
impl std::error::Error for UnknownCurrency {}
impl Currency {
    /// Accepts the uppercase code exactly as published.
    pub fn from_code(code: &str) -> Result<Self, UnknownCurrency> {
        currencies::CURRENCIES
            .binary_search_by_key(&code, |&(name, _)| name)
            .ok()
            .and_then(|i| currencies::CURRENCIES.get(i))
            .map(|&(name, exp)| Self(name, exp))
            .ok_or(UnknownCurrency)
    }
    /// Number of fraction digits. Codes without a defined minor unit use whole units.
    pub fn exponent(self) -> u8 {
        self.1
    }
    /// Three letters suitable for a database currency column.
    pub fn code(self) -> &'static str {
        self.0
    }
}
impl Serialize for Currency {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.code())
    }
}
impl<'de> Deserialize<'de> for Currency {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::from_code(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}
/// An amount and its unit of account.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Money {
    /// Signed count of the currency's smallest units.
    pub amount_minor: i64,
    /// Determines the scale and which amounts can be combined.
    pub currency: Currency,
}
impl PartialOrd for Money {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (self.currency == other.currency).then(|| self.amount_minor.cmp(&other.amount_minor))
    }
}
/// A signed rate in basis points. One hundred basis points is one percent.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Rate(pub i64);
/// Store this choice beside any line derived from a percentage.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Rounding {
    /// Nearest, with ties going to the even integer.
    HalfEven,
    /// Nearest, with ties going away from zero.
    HalfUp,
    /// Toward zero.
    Down,
    /// Away from zero.
    Up,
}
/// Why a calculation cannot produce an amount.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MoneyError {
    /// The operands use different currencies.
    CurrencyMismatch,
    /// The result exceeds the signed minor unit range.
    Overflow,
    /// A rate of minus one hundred percent makes inclusive tax undefined.
    UndefinedTax,
}
impl fmt::Display for MoneyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::CurrencyMismatch => "currency mismatch",
            Self::Overflow => "amount exceeds minor unit range",
            Self::UndefinedTax => "inclusive tax is undefined at minus one hundred percent",
        })
    }
}
impl std::error::Error for MoneyError {}
impl Money {
    fn with_amount(self, n: Option<i64>) -> Result<Self, MoneyError> {
        Ok(Self {
            amount_minor: n.ok_or(MoneyError::Overflow)?,
            ..self
        })
    }
    fn same_currency(self, other: Self) -> Result<(), MoneyError> {
        if self.currency == other.currency {
            Ok(())
        } else {
            Err(MoneyError::CurrencyMismatch)
        }
    }
    /// Adds amounts in the same currency.
    pub fn checked_add(self, other: Self) -> Result<Self, MoneyError> {
        self.same_currency(other)?;
        self.with_amount(self.amount_minor.checked_add(other.amount_minor))
    }
    /// Subtracts amounts in the same currency.
    pub fn checked_sub(self, other: Self) -> Result<Self, MoneyError> {
        self.same_currency(other)?;
        self.with_amount(self.amount_minor.checked_sub(other.amount_minor))
    }
    /// Reverses the sign when the result fits.
    pub fn checked_neg(self) -> Result<Self, MoneyError> {
        self.with_amount(self.amount_minor.checked_neg())
    }
    /// Scales the amount by an integer quantity.
    pub fn checked_mul_int(self, n: i64) -> Result<Self, MoneyError> {
        self.with_amount(self.amount_minor.checked_mul(n))
    }
    /// Whether the amount is zero.
    pub fn is_zero(self) -> bool {
        self.amount_minor == 0
    }
    /// Whether the amount is below zero.
    pub fn is_negative(self) -> bool {
        self.amount_minor < 0
    }
    /// The rate's share of this amount, rounded once in minor units.
    pub fn apply_rate(self, rate: Rate, rounding: Rounding) -> Result<Self, MoneyError> {
        self.share(rate, 10000, rounding)
    }
    fn share(self, rate: Rate, denominator: i128, rounding: Rounding) -> Result<Self, MoneyError> {
        if denominator == 0 {
            return Err(MoneyError::UndefinedTax);
        }
        // Both factors are i64, leaving room for sign normalization and rounding.
        let numerator = i128::from(self.amount_minor) * i128::from(rate.0) * denominator.signum();
        let denominator = denominator.abs();
        let quotient = numerator / denominator;
        let remainder = (numerator % denominator).abs();
        let increment = match rounding {
            Rounding::Down => false,
            Rounding::Up => remainder != 0,
            Rounding::HalfUp => 2 * remainder >= denominator,
            Rounding::HalfEven => {
                2 * remainder > denominator || (2 * remainder == denominator && quotient % 2 != 0)
            }
        };
        self.with_amount(i64::try_from(quotient + i128::from(increment) * numerator.signum()).ok())
    }
}
/// Tax already included in gross. Subtract the returned amount to obtain net.
pub fn tax_included_in(gross: Money, rate: Rate, rounding: Rounding) -> Result<Money, MoneyError> {
    let tax = gross.share(rate, 10000 + i128::from(rate.0), rounding)?;
    gross.checked_sub(tax)?;
    Ok(tax)
}
/// Why there is no recipient for an allocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AllocateError {
    /// No lines were supplied.
    EmptyWeights,
    /// Every supplied weight was zero.
    ZeroTotalWeight,
    /// The parts or remainder table exceed available capacity.
    Capacity,
}
impl fmt::Display for AllocateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Capacity => "insufficient allocation capacity",
            Self::EmptyWeights => "no allocation weights",
            Self::ZeroTotalWeight => "all allocation weights are zero",
        })
    }
}
impl std::error::Error for AllocateError {}
/// Splits by largest remainder. Equal remainders go to the lowest index first.
/// Refunds use the same distribution with reversed signs.
///
/// # Errors
/// Returns [`AllocateError::EmptyWeights`] for no lines or
/// [`AllocateError::ZeroTotalWeight`] when every weight is zero, even for a zero amount.
/// Returns [`AllocateError::Capacity`] if the line storage cannot be reserved.
pub fn allocate(money: Money, weights: &[u32]) -> Result<Vec<Money>, AllocateError> {
    if weights.is_empty() {
        return Err(AllocateError::EmptyWeights);
    }
    let total: i128 = weights.iter().copied().map(i128::from).sum();
    if total == 0 {
        return Err(AllocateError::ZeroTotalWeight);
    }
    let mut left = i128::from(money.amount_minor);
    let mut parts = Vec::new();
    let mut remainders = Vec::new();
    parts
        .try_reserve_exact(weights.len())
        .map_err(|_| AllocateError::Capacity)?;
    remainders
        .try_reserve_exact(weights.len())
        .map_err(|_| AllocateError::Capacity)?;
    for (index, &weight) in weights.iter().enumerate() {
        let product = i128::from(money.amount_minor) * i128::from(weight);
        let share = product / total;
        // A nonnegative weight never exceeds total, so share fits in i64.
        parts.push(Money {
            amount_minor: share as i64,
            ..money
        });
        left -= share;
        remainders.push((std::cmp::Reverse((product % total).abs()), index));
    }
    remainders.sort_unstable();
    for (_, index) in remainders.into_iter().take(left.unsigned_abs() as usize) {
        if let Some(part) = parts.get_mut(index) {
            // A nonzero remainder means the truncated share is strictly inside the amount.
            part.amount_minor += money.amount_minor.signum();
        }
    }
    Ok(parts)
}
