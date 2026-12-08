//! Public contract for plugin money operations.
// A fixture construction failure should fail the test at its source.
#![expect(clippy::expect_used)]

use proptest::prelude::*;
use trovato_money::*;

fn money(amount_minor: i64, code: &str) -> Money {
    Money {
        amount_minor,
        currency: Currency::from_code(code).expect("fixture currency"),
    }
}

const EXAMPLES: &[(&str, [&str; 3])] = &[
    ("en", ["€123,456.78", "¥12,345,678", "KWD12,345.678"]),
    ("en-GB", ["€123,456.78", "¥12,345,678", "KWD12,345.678"]),
    ("it", ["123.456,78 €", "12.345.678 ¥", "12.345,678 KWD"]),
    ("de", ["123.456,78 €", "12.345.678 ¥", "12.345,678 KWD"]),
    ("de-CH", ["€ 123’456.78", "¥ 12’345’678", "KWD 12’345.678"]),
    ("fr", ["123 456,78 €", "12 345 678 ¥", "12 345,678 KWD"]),
    ("es", ["123.456,78 €", "12.345.678 ¥", "12.345,678 KWD"]),
    ("nl", ["€ 123.456,78", "¥ 12.345.678", "KWD 12.345,678"]),
    ("pt", ["123 456,78 €", "12 345 678 ¥", "12 345,678 KWD"]),
    ("pt-BR", ["€ 123.456,78", "¥ 12.345.678", "KWD 12.345,678"]),
    ("ja", ["€123,456.78", "¥12,345,678", "KWD12,345.678"]),
];
#[test]
fn visitors_can_enter_displayed_amounts() {
    for &(locale, examples) in EXAMPLES {
        for (code, expected) in ["EUR", "JPY", "KWD"].into_iter().zip(examples) {
            let m = money(12345678, code);
            assert_eq!(format(m, locale), expected);
            assert_eq!(parse(expected, m.currency, locale), Ok(m));
        }
    }
    let eur = money(-123450, "EUR");
    for input in ["  -EUR 1,234.5  ", "-1,234.50 €", "-1234.5"] {
        assert_eq!(parse(input, eur.currency, "en"), Ok(eur));
    }
    assert_eq!(format(eur, "it-IT"), format(eur, "it"));
    assert_eq!(format(eur, "xx"), format(eur, "en"));
    for (code, expected) in [("USD", "$1.25"), ("GBP", "£1.25"), ("CHF", "CHF1.25")] {
        assert_eq!(format(money(125, code), "en"), expected);
    }
}
#[test]
fn malformed_or_unrepresentable_amounts_are_rejected() {
    for input in [
        "", "  ", "-", "€", "1.2.3", "1,23", "1234,567", "1,,234", ",123", "123,", "1.2,345",
        "1 23", "EUR1€", "$1", "1e3", "+1", "--1",
    ] {
        assert_eq!(
            parse(input, money(0, "EUR").currency, "en"),
            Err(ParseError::InvalidAmount),
            "{input}"
        );
    }
    for (input, code, expected) in [
        ("1.234", "EUR", ParseError::ExcessPrecision),
        ("1.0", "JPY", ParseError::ExcessPrecision),
        ("92233720368547758.08", "EUR", ParseError::Overflow),
        ("-92233720368547758.09", "EUR", ParseError::Overflow),
    ] {
        assert_eq!(parse(input, money(0, code).currency, "en"), Err(expected));
    }
}
#[test]
fn currencies_bound_arithmetic_and_ordering() {
    let a = money(1, "EUR");
    let b = money(1, "USD");
    assert_eq!(a.checked_add(b), Err(MoneyError::CurrencyMismatch));
    assert_eq!(a.checked_sub(b), Err(MoneyError::CurrencyMismatch));
    assert_eq!(a.partial_cmp(&b), None);
    assert!(a > money(0, "EUR"));
    assert!(money(0, "EUR").is_zero());
    assert!(money(-1, "EUR").is_negative());
    assert!(Currency::from_code("ZZZ").is_err());
}
const RULES: [Rounding; 4] = [
    Rounding::HalfEven,
    Rounding::HalfUp,
    Rounding::Down,
    Rounding::Up,
];

// Choose between adjacent integers by their exact distances to the rational.
fn reference(n: i128, d: i128, rule: Rounding) -> i128 {
    let low = n.div_euclid(d);
    let high = low + i128::from(n.rem_euclid(d) != 0);
    match rule {
        Rounding::Down => {
            if n < 0 {
                high
            } else {
                low
            }
        }
        Rounding::Up => {
            if n < 0 {
                low
            } else {
                high
            }
        }
        _ => match (n - low * d).cmp(&(high * d - n)) {
            std::cmp::Ordering::Less => low,
            std::cmp::Ordering::Greater => high,
            _ if rule == Rounding::HalfEven => {
                if low % 2 == 0 {
                    low
                } else {
                    high
                }
            }
            _ => {
                if n < 0 {
                    low
                } else {
                    high
                }
            }
        },
    }
}
#[test]
fn receipt_tax_is_the_rounded_inclusive_share() {
    assert_eq!(
        tax_included_in(money(i64::MAX, "EUR"), Rate(-5000), Rounding::Down),
        Err(MoneyError::Overflow)
    );
    for bp in [2200, 1000, 500, 400] {
        for gross in 1000..1010 {
            for rule in RULES {
                let m = money(gross, "EUR");
                let tax = tax_included_in(m, Rate(bp), rule).expect("receipt tax");
                assert_eq!(
                    i128::from(tax.amount_minor),
                    reference(i128::from(gross * bp), i128::from(10000 + bp), rule)
                );
                assert_eq!(
                    m.checked_sub(tax).and_then(|net| net.checked_add(tax)),
                    Ok(m)
                );
            }
        }
    }
    assert_eq!(
        tax_included_in(money(1, "EUR"), Rate(-10000), Rounding::Down),
        Err(MoneyError::UndefinedTax)
    );
}
#[test]
fn allocation_requires_a_positive_total_weight() {
    for n in [0, 1, -1] {
        assert_eq!(
            allocate(money(n, "EUR"), &[]),
            Err(AllocateError::EmptyWeights)
        );
        assert_eq!(
            allocate(money(n, "EUR"), &[0, 0]),
            Err(AllocateError::ZeroTotalWeight)
        );
    }
}
#[test]
fn largest_remainders_win_with_earlier_lines_first() {
    assert_eq!(
        allocate(money(1, "EUR"), &[1, 3]),
        Ok(vec![money(0, "EUR"), money(1, "EUR")])
    );
    for sign in [-1, 1] {
        assert_eq!(
            allocate(money(2 * sign, "EUR"), &[0, 1, 1, 2]),
            Ok(vec![
                money(0, "EUR"),
                money(sign, "EUR"),
                money(0, "EUR"),
                money(sign, "EUR")
            ])
        );
    }
}

proptest! {
    #[test]
    fn amounts_round_trip(n in any::<i64>()) {
        for &(locale, _) in EXAMPLES {
            for code in ["JPY", "EUR", "KWD", "CLF", "CHF", "GBP", "USD"] {
                let m = money(n, code);
                prop_assert_eq!(parse(&format(m, locale), m.currency, locale), Ok(m));
            }
        }
    }

    #[test]
    fn arithmetic_matches_checked_integers(a in any::<i64>(), b in any::<i64>()) {
        let m = money(a, "EUR");
        let other = money(b, "EUR");
        for (result, expected) in [
            (m.checked_add(other), a.checked_add(b)),
            (m.checked_sub(other), a.checked_sub(b)),
            (m.checked_mul_int(b), a.checked_mul(b)),
            (m.checked_neg(), a.checked_neg()),
        ] {
            prop_assert_eq!(result.ok(), expected.map(|n| money(n, "EUR")));
        }
    }

    #[test]
    fn rounding_matches_exact_distances(a in any::<i64>(), bp in any::<i64>(), k in -1000i64..1000) {
        for (amount, rate) in [(a, bp), (a, 2200), (4 * k + 1, 5000)] {
            for rule in RULES {
                let expected = reference(i128::from(amount) * i128::from(rate), 10000, rule);
                let result = money(amount, "EUR").apply_rate(Rate(rate), rule);
                prop_assert_eq!(result.ok(), i64::try_from(expected).ok().map(|n| money(n, "EUR")));
            }
        }
    }

    #[test]
    fn weighted_parts_preserve_the_amount(
        n in any::<i64>(),
        weights in prop::collection::vec(0u32..100, 1..32),
    ) {
        let total: i128 = weights.iter().copied().map(i128::from).sum();
        prop_assume!(total > 0);
        let m = money(n, "EUR");
        let parts = allocate(m, &weights)?;
        prop_assert_eq!(parts.len(), weights.len());
        let sum: i128 = parts.iter().map(|p| i128::from(p.amount_minor)).sum();
        prop_assert_eq!(sum, i128::from(n));
        for (part, &weight) in parts.iter().zip(&weights) {
            prop_assert_eq!(part.currency, m.currency);
            let error = i128::from(part.amount_minor) * total - i128::from(n) * i128::from(weight);
            prop_assert!(error.abs() < total);
        }
        if let Some(opposite) = n.checked_neg() {
            for (p, q) in parts.iter().zip(allocate(money(opposite, "EUR"), &weights)?) {
                prop_assert_eq!(i128::from(p.amount_minor), -i128::from(q.amount_minor));
            }
        }
        let equal = allocate(m, &vec![1; weights.len()])?;
        let amounts = equal.iter().map(|p| i128::from(p.amount_minor));
        prop_assert!(amounts.clone().max().expect("positive length")
            - amounts.min().expect("positive length") <= 1);
    }
}
