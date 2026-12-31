use std::cmp::Ordering;

use serde_json::Number;

const FIRST_FLOAT_WITHOUT_FRACTIONS: f64 = 4_503_599_627_370_496.0;
const FIRST_BEYOND_I128: f64 = 170_141_183_460_469_231_731_687_303_715_884_105_728.0;
const DIGITS_OF_I128: usize = 38;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lexeme {
    Whole(Option<i128>),
    Fraction,
}

fn read_lexeme(text: &str) -> Lexeme {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = [integer, fraction].concat();
    let written = digits.trim_start_matches('0');
    let significant = written.trim_end_matches('0');
    if significant.is_empty() {
        return Lexeme::Whole(Some(0));
    }
    let shift = written.len() as i128 - significant.len() as i128 - fraction.len() as i128;
    let scale = match exponent.parse::<i64>() {
        Ok(exponent) => i128::from(exponent) + shift,
        Err(_) if exponent.starts_with('-') => return Lexeme::Fraction,
        Err(_) => return Lexeme::Whole(None),
    };
    if scale < 0 {
        return Lexeme::Fraction;
    }
    let zeros = usize::try_from(scale)
        .ok()
        .filter(|zeros| zeros + significant.len() <= DIGITS_OF_I128);
    let magnitude = zeros.and_then(|zeros| {
        [significant, &"0".repeat(zeros)]
            .concat()
            .parse::<i128>()
            .ok()
    });
    Lexeme::Whole(magnitude.map(|value| if negative { -value } else { value }))
}

fn whole_number(value: i128) -> Option<Number> {
    i64::try_from(value)
        .map(Number::from)
        .or_else(|_| u64::try_from(value).map(Number::from))
        .ok()
}

pub(crate) fn parse_number(text: &str) -> Option<Number> {
    let number: Number = serde_json::from_str(text).ok()?;
    if !number.is_f64() {
        return Some(number);
    }
    match read_lexeme(text) {
        Lexeme::Whole(Some(value)) => whole_number(value).or(Some(number)),
        Lexeme::Whole(None) | Lexeme::Fraction => Some(number),
    }
}

pub fn exact_number(text: &str) -> Option<Number> {
    let number: Number = serde_json::from_str(text).ok()?;
    let kept = !number.is_f64()
        || match read_lexeme(text) {
            Lexeme::Whole(value) => value.is_some() && whole_value(&number) == value,
            Lexeme::Fraction => whole_value(&number).is_none(),
        };
    kept.then_some(number)
}

fn as_integer(number: &Number) -> Option<i128> {
    number
        .as_i64()
        .map(i128::from)
        .or_else(|| number.as_u64().map(i128::from))
}

fn whole_value(number: &Number) -> Option<i128> {
    as_integer(number).or_else(|| {
        number
            .as_f64()
            .filter(|value| value.fract() == 0.0 && value.abs() < FIRST_BEYOND_I128)
            .map(|value| value as i128)
    })
}

pub fn overflows_integer(number: &Number) -> bool {
    whole_value(number).is_some_and(|value| i64::try_from(value).is_err())
}

pub(crate) fn is_integer(number: &Number, from_text: bool) -> bool {
    if !number.is_f64() {
        return number.is_i64();
    }
    !from_text
        && number.as_f64().is_some_and(|value| {
            value.fract() == 0.0 && value.abs() < FIRST_FLOAT_WITHOUT_FRACTIONS
        })
}

pub(crate) fn canonical_number(number: &Number) -> Number {
    whole_value(number)
        .and_then(whole_number)
        .unwrap_or_else(|| number.clone())
}

fn compare_with_float(whole: i128, float: f64) -> Ordering {
    if float >= FIRST_BEYOND_I128 {
        return Ordering::Less;
    }
    if float < -FIRST_BEYOND_I128 {
        return Ordering::Greater;
    }
    let floor = float.floor();
    let order = whole.cmp(&(floor as i128));
    if order.is_eq() && float > floor {
        Ordering::Less
    } else {
        order
    }
}

pub fn compare_numbers(left: &Number, right: &Number) -> Ordering {
    let float = |number: &Number| number.as_f64().unwrap_or(f64::NAN);
    match (whole_value(left), whole_value(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(left), None) => compare_with_float(left, float(right)),
        (None, Some(right)) => compare_with_float(right, float(left)).reverse(),
        (None, None) => float(left).total_cmp(&float(right)),
    }
}
