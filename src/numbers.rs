#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Number {
    Integer(i64),
    Real(f64),
}

impl Number {
    fn value(self) -> Value {
        match self {
            Self::Integer(value) => Value::Integer(value),
            Self::Real(value) => Value::Float(value),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Exactness {
    Default,
    Exact,
    Inexact,
}

pub(crate) fn looks_numeric(token: &str) -> bool {
    if token.starts_with('#') {
        return true;
    }
    let unsigned = token.strip_prefix(['+', '-']).unwrap_or(token);
    let mantissa = unsigned.strip_prefix('.').unwrap_or(unsigned);
    mantissa.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || (unsigned.len() < token.len()
            && (unsigned.eq_ignore_ascii_case("i") || special_real(token).is_some()))
}

fn prefixes(mut token: &str, default_radix: u32) -> Option<(&str, u32, Exactness)> {
    let mut radix = None;
    let mut exactness = Exactness::Default;
    while let Some(prefix) = token.strip_prefix('#') {
        let marker = prefix.as_bytes().first()?.to_ascii_lowercase();
        match marker {
            b'b' | b'o' | b'd' | b'x' if radix.is_none() => {
                radix = Some(match marker {
                    b'b' => 2,
                    b'o' => 8,
                    b'd' => 10,
                    _ => 16,
                });
            }
            b'e' | b'i' if exactness == Exactness::Default => {
                exactness = if marker == b'e' {
                    Exactness::Exact
                } else {
                    Exactness::Inexact
                };
            }
            _ => return None,
        }
        token = &prefix[1..];
    }
    Some((token, radix.unwrap_or(default_radix), exactness))
}

pub(crate) fn parse(token: &str, default_radix: u32) -> Option<Number> {
    if default_radix == 10
        && let Ok(value) = token.parse::<i64>()
    {
        return Some(Number::Integer(value));
    }
    let (token, radix, exactness) = prefixes(token, default_radix)?;
    if exactness != Exactness::Exact
        && let Some(value) = special_real(token)
    {
        return Some(Number::Real(value));
    }
    if let Some((numerator, denominator)) = token.split_once('/') {
        return ratio(numerator, denominator, radix, exactness);
    }
    if let Ok(value) = i64::from_str_radix(token, radix) {
        if exactness == Exactness::Inexact {
            let real = if value == 0 && token.starts_with('-') {
                -0.0
            } else {
                value as f64
            };
            return Some(Number::Real(real));
        }
        return Some(Number::Integer(value));
    }
    if radix == 10
        && looks_numeric(token)
        && let Some(decimal) = decimal(token, exactness)
    {
        return Some(decimal);
    }
    if exactness == Exactness::Inexact {
        return inexact_integer(token, radix).map(Number::Real);
    }
    None
}

fn special_real(token: &str) -> Option<f64> {
    if token.eq_ignore_ascii_case("+inf.0") {
        Some(f64::INFINITY)
    } else if token.eq_ignore_ascii_case("-inf.0") {
        Some(f64::NEG_INFINITY)
    } else if token.eq_ignore_ascii_case("+nan.0") {
        Some(f64::NAN)
    } else if token.eq_ignore_ascii_case("-nan.0") {
        Some(-f64::NAN)
    } else {
        None
    }
}

fn ratio(numerator: &str, denominator: &str, radix: u32, exactness: Exactness) -> Option<Number> {
    if denominator.starts_with(['+', '-']) {
        return None;
    }
    if let (Ok(n), Ok(d)) = (
        i128::from_str_radix(numerator, radix),
        i128::from_str_radix(denominator, radix),
    ) {
        if d == 0 {
            return None;
        }
        if exactness != Exactness::Inexact && n % d == 0 {
            return i64::try_from(n / d).ok().map(Number::Integer);
        }
    }
    if exactness == Exactness::Exact {
        return None;
    }
    let numerator = inexact_integer(numerator, radix)?;
    let denominator = inexact_integer(denominator, radix)?;
    (denominator != 0.0 && denominator.is_finite() && numerator.is_finite())
        .then(|| Number::Real(numerator / denominator))
}

fn inexact_integer(token: &str, radix: u32) -> Option<f64> {
    let mut digits = token.strip_prefix(['+', '-']).unwrap_or(token).chars();
    let first = f64::from(digits.next()?.to_digit(radix)?);
    let radix = f64::from(radix);
    let value = digits.try_fold(first, |value, digit| {
        Some(value.mul_add(radix, f64::from(digit.to_digit(radix as u32)?)))
    })?;
    Some(if token.starts_with('-') {
        -value
    } else {
        value
    })
}

fn decimal(token: &str, exactness: Exactness) -> Option<Number> {
    let marker = token.find(['e', 'E', 's', 'S', 'f', 'F', 'd', 'D', 'l', 'L']);
    if !token.contains('.') && marker.is_none() && exactness != Exactness::Inexact {
        return None;
    }
    let (mantissa, exponent) = match marker {
        Some(index) => (&token[..index], &token[index + 1..]),
        None => (token, "0"),
    };
    if exactness == Exactness::Exact {
        return exact_decimal(mantissa, exponent).map(Number::Integer);
    }
    let converted;
    let token = if marker.is_some() {
        converted = format!("{mantissa}e{exponent}");
        &converted
    } else {
        token
    };
    token.parse::<f64>().ok().map(Number::Real)
}

fn exact_decimal(mantissa: &str, exponent: &str) -> Option<i64> {
    let digits = mantissa.strip_prefix(['-', '+']).unwrap_or(mantissa);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let digits = format!("{whole}{fraction}");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut scale = exponent
        .parse::<i64>()
        .ok()?
        .saturating_sub(fraction.len() as i64);
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some(0);
    }
    let trailing = digits
        .bytes()
        .rev()
        .take_while(|&digit| digit == b'0')
        .count();
    let shifted = usize::try_from(scale.unsigned_abs()).ok()?.min(trailing);
    let digits = if scale < 0 {
        scale += shifted as i64;
        &digits[..digits.len() - shifted]
    } else {
        digits
    };
    let scale = u32::try_from(scale).ok()?;
    let value = digits
        .parse::<i128>()
        .ok()?
        .checked_mul(10_i128.checked_pow(scale)?)?;
    let value = if mantissa.starts_with('-') {
        -value
    } else {
        value
    };
    i64::try_from(value).ok()
}
use std::cmp::Ordering;

use crate::{
    Error, Result,
    primitives::{Primitive, arity, number, numeric, overflow, text},
    vm::{Engine, Value},
};

pub(crate) fn is_operation(primitive: Primitive) -> bool {
    (Primitive::ExactIntegerP as usize..=Primitive::StringToNumber as usize)
        .contains(&(primitive as usize))
}

pub(crate) fn eqv(a: Value, b: Value) -> bool {
    match (a, b) {
        (Value::Float(a), Value::Float(b)) => {
            a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
        }
        _ => a == b,
    }
}

pub(crate) fn compare(a: Value, b: Value) -> Result<Option<Ordering>> {
    let order = match (a, b) {
        (Value::Integer(a), Value::Integer(b)) => Some(a.cmp(&b)),
        (Value::Integer(a), Value::Float(b)) => compare_int_real(a, b),
        (Value::Float(a), Value::Integer(b)) => compare_int_real(b, a).map(Ordering::reverse),
        (Value::Float(a), Value::Float(b)) => a.partial_cmp(&b),
        _ => return Err(numeric()),
    };
    Ok(order)
}

fn compare_int_real(a: i64, b: f64) -> Option<Ordering> {
    if b.is_nan() {
        return None;
    }
    let order = i128::from(a).cmp(&(b as i128));
    Some(if order == Ordering::Equal {
        // The wide integer comparison also covers floats outside the i64
        // range, including infinities. Only an equal truncated value can
        // have a fractional tie to resolve.
        0.0.partial_cmp(&b.fract()).unwrap_or(Ordering::Equal)
    } else {
        order
    })
}

fn exact(value: Value) -> Result<Value> {
    if let Value::Integer(_) = value {
        return Ok(value);
    }
    let real = finite_integer(value)?;
    i64::try_from(real as i128)
        .map(Value::Integer)
        .map_err(|_| Error::new("number outside the exact integer range"))
}

pub(crate) fn finite_integer(value: Value) -> Result<f64> {
    let value = number(value)?;
    if value.is_finite() && value.fract() == 0.0 {
        Ok(value)
    } else {
        Err(Error::new("expected a finite integer"))
    }
}

pub(crate) fn inexact_remainder(a: Value, b: Value, floor: bool) -> Result<Value> {
    let a = finite_integer(a)?;
    let b = finite_integer(b)?;
    if b == 0.0 {
        return Err(overflow());
    }
    let mut r = a % b;
    if floor && r != 0.0 && r.is_sign_negative() != b.is_sign_negative() {
        r += b;
    }
    Ok(Value::Float(r))
}

pub(crate) fn integer_division(a: Value, b: Value, floor: bool) -> Result<(Value, Value)> {
    if let (Value::Integer(a), Value::Integer(b)) = (a, b) {
        let mut q = a.checked_div(b).ok_or_else(overflow)?;
        let mut r = a % b;
        if floor && r != 0 && (r < 0) != (b < 0) {
            q -= 1;
            r += b;
        }
        return Ok((Value::Integer(q), Value::Integer(r)));
    }
    let a = finite_integer(a)?;
    let b = finite_integer(b)?;
    if b == 0.0 {
        return Err(overflow());
    }
    let mut r = a % b;
    let mut q = ((a - r) / b).round();
    if floor && r != 0.0 && r.is_sign_negative() != b.is_sign_negative() {
        r += b;
        q -= 1.0;
    }
    if !q.is_finite() {
        return Err(overflow());
    }
    Ok((Value::Float(q), Value::Float(r)))
}

fn radix(args: &[Value]) -> Result<u32> {
    match args {
        [] => Ok(10),
        [Value::Integer(radix @ (2 | 8 | 10 | 16))] => Ok(*radix as u32),
        [_] => Err(Error::new("radix must be 2, 8, 10 or 16")),
        _ => Err(arity()),
    }
}

fn format_number(vm: &Engine, value: Value, radix: u32) -> Result<String> {
    if radix == 10 {
        number(value)?;
        return vm.write(value);
    }
    let value = value.as_integer()?;
    let n = value.unsigned_abs();
    let sign = if value < 0 { "-" } else { "" };
    Ok(match radix {
        2 => format!("{sign}{n:b}"),
        8 => format!("{sign}{n:o}"),
        16 => format!("{sign}{n:x}"),
        _ => unreachable!(),
    })
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn gcd_real(mut a: f64, mut b: f64) -> f64 {
    while b != 0.0 {
        (a, b) = (b, a % b);
    }
    a
}

fn gcd_or_lcm(args: &[Value], lcm: bool) -> Result<Value> {
    let initial = if lcm { 1 } else { 0 };
    if args.iter().all(|v| matches!(v, Value::Integer(_))) {
        if lcm && args.contains(&Value::Integer(0)) {
            return Ok(Value::Integer(0));
        }
        let result = args.iter().try_fold(initial, |acc, &value| {
            let magnitude = u128::from(value.as_integer()?.unsigned_abs());
            let divisor = gcd(acc, magnitude);
            if lcm {
                (acc / divisor).checked_mul(magnitude).ok_or_else(overflow)
            } else {
                Ok(divisor)
            }
        })?;
        return i64::try_from(result)
            .map(Value::Integer)
            .map_err(|_| overflow());
    }
    let magnitudes = args
        .iter()
        .map(|&value| finite_integer(value).map(f64::abs))
        .collect::<Result<Vec<_>>>()?;
    if lcm && magnitudes.contains(&0.0) {
        return Ok(Value::Float(0.0));
    }
    let result = magnitudes.iter().try_fold(initial as f64, |acc, &value| {
        let divisor = gcd_real(acc, value);
        let result = if lcm {
            (acc / divisor) * value
        } else {
            divisor
        };
        if result.is_finite() {
            Ok(result)
        } else {
            Err(overflow())
        }
    })?;
    Ok(Value::Float(result))
}

fn exponentiate(base: Value, exponent: Value) -> Result<Value> {
    if let (Value::Integer(base), Value::Integer(exponent)) = (base, exponent) {
        match (base, exponent) {
            (1, _) | (_, 0) => return Ok(Value::Integer(1)),
            (-1, _) => return Ok(Value::Integer(if exponent % 2 == 0 { 1 } else { -1 })),
            (0, n) if n > 0 => return Ok(Value::Integer(0)),
            (0, _) => return Err(overflow()),
            (_, n) if n >= 0 => {
                return u32::try_from(n)
                    .ok()
                    .and_then(|n| base.checked_pow(n))
                    .map(Value::Integer)
                    .ok_or_else(overflow);
            }
            _ => {}
        }
    }
    Ok(Value::Float(number(base)?.powf(number(exponent)?)))
}

fn ratio_part(value: Value, denominator: bool) -> Result<Value> {
    if let Value::Integer(_) = value {
        return Ok(if denominator {
            Value::Integer(1)
        } else {
            value
        });
    }
    let number = number(value)?;
    if !number.is_finite() {
        return Err(Error::new("expected a finite real number"));
    }
    if number.fract() == 0.0 {
        return Ok(Value::Float(if denominator { 1.0 } else { number }));
    }
    let bits = number.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1 << 52) - 1);
    let (significand, scale) = if exponent == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1 << 52), exponent - 1075)
    };
    let zeros = significand.trailing_zeros();
    let value = if denominator {
        2.0_f64.powi(-(scale + zeros as i32))
    } else {
        ((significand >> zeros) as f64).copysign(number)
    };
    if value.is_finite() {
        Ok(Value::Float(value))
    } else {
        Err(Error::new("denominator outside the representable range"))
    }
}

fn rationalize(center: Value, tolerance: Value) -> Result<Value> {
    if let (Value::Integer(center), Value::Integer(tolerance)) = (center, tolerance) {
        let magnitude = center
            .unsigned_abs()
            .saturating_sub(tolerance.unsigned_abs());
        let signed = if center < 0 {
            -i128::from(magnitude)
        } else {
            i128::from(magnitude)
        };
        return Ok(Value::Integer(signed as i64));
    }
    let center = number(center)?;
    let tolerance = number(tolerance)?.abs();
    if !center.is_finite() || tolerance.is_nan() {
        return Err(Error::new("invalid rationalize interval"));
    }
    let magnitude = center.abs();
    if magnitude <= tolerance {
        return Ok(Value::Float(0.0));
    }
    let (mut low, mut high) = (magnitude - tolerance, magnitude + tolerance);
    // The interval's common continued-fraction prefix determines the
    // simplest rational. Stop when it first contains an integer.
    let mut prefix = Vec::new();
    while low != high && low.ceil() > high {
        let integer = low.floor();
        prefix.push(integer);
        (low, high) = ((high - integer).recip(), (low - integer).recip());
        if prefix.len() == 128 || !low.is_finite() {
            return Ok(Value::Float(center));
        }
    }
    let term = if low == high { low } else { low.ceil() };
    let result = prefix
        .into_iter()
        .rev()
        .fold(term, |tail, integer| integer + tail.recip());
    Ok(Value::Float(result.copysign(center)))
}

pub(crate) fn apply(vm: &mut Engine, primitive: Primitive, args: &[Value]) -> Result<Value> {
    use Primitive::*;
    Ok(match (primitive, args) {
        (ExactIntegerP, [value]) => Value::Boolean(matches!(value, Value::Integer(_))),
        (RealP | ComplexP, [value]) => {
            Value::Boolean(matches!(value, Value::Integer(_) | Value::Float(_)))
        }
        (RationalP, [value]) => Value::Boolean(
            matches!(value, Value::Integer(_))
                || matches!(value, Value::Float(real) if real.is_finite()),
        ),
        (ToExact, [value]) => exact(*value)?,
        (ToInexact, [value]) => Value::Float(number(*value)?),
        (Floor | Ceiling | Truncate | Round, [value]) => match value {
            Value::Integer(_) => *value,
            Value::Float(value) => Value::Float(match primitive {
                Floor => value.floor(),
                Ceiling => value.ceil(),
                Truncate => value.trunc(),
                _ => value.round_ties_even(),
            }),
            _ => return Err(numeric()),
        },
        (Square, [value]) => crate::primitives::arithmetic(Mul, *value, *value)?,
        (Expt, [base, exponent]) => exponentiate(*base, *exponent)?,
        (ExactIntegerSqrt, [value]) => {
            let n = value.as_integer()?;
            if n < 0 {
                return Err(Error::new("expected a nonnegative exact integer"));
            }
            let root = n.isqrt();
            vm.pack_values(&[Value::Integer(root), Value::Integer(n - root * root)])
        }
        (Numerator | Denominator, [value]) => ratio_part(*value, primitive == Denominator)?,
        (Rationalize, [center, tolerance]) => rationalize(*center, *tolerance)?,
        (FloorDiv | TruncateDiv, [a, b]) => {
            let (q, r) = integer_division(*a, *b, primitive == FloorDiv)?;
            vm.pack_values(&[q, r])
        }
        (Gcd | Lcm, _) => gcd_or_lcm(args, primitive == Lcm)?,
        (NumberToString, [value, optional @ ..]) => {
            let text = format_number(vm, *value, radix(optional)?)?;
            vm.allocate(super::vm::Object::Text(text, true))
        }
        (StringToNumber, [value, optional @ ..]) => {
            parse(text(vm, *value)?, radix(optional)?).map_or(Value::Boolean(false), |n| n.value())
        }
        _ => return Err(arity()),
    })
}
