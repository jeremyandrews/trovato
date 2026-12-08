# Trovato money

Store the signed count of minor units in a `BIGINT` and the ISO 4217 currency in a `CHAR(3)`. An amount of 125 means €1.25 in EUR and ¥125 in JPY. Keeping both fields together preserves the scale and lets checked arithmetic reject mixed currencies and overflow.

When a percentage becomes money, save the basis points and the rounding rule on the line. A tie can change the line by one minor unit. The rule makes the result reproducible.

```rust
use trovato_money::{Currency, Money, Rate, Rounding, format};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let price = Money { amount_minor: 125, currency: Currency::from_code("EUR")? };
    let tax = price.apply_rate(Rate(2200), Rounding::HalfEven)?;
    assert_eq!(format(tax, "it"), "0,28 €");
    Ok(())
}
```

Currency codes come from ISO 4217 List One. Codes with no defined minor unit use whole units. Locale lookup falls back to the language and then to English. Parsing rejects excess fraction digits.

Allocation splits charges and refunds by largest remainder. The earliest line wins a tie. A zero weight receives zero. Empty weights and a zero total weight return distinct errors.
