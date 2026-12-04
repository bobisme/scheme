use std::cmp::Ordering;

use crate::{
    Error, Result, numbers,
    vm::{Engine, Object, Value, bytevectors, sequences},
};

macro_rules! primitives {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Primitive { $($variant,)+ ParameterBody }

        impl Primitive {
            pub(crate) const BINDINGS: &'static [(&'static str, Self)] = &[
                ("call/cc", Self::CallCc),
                $(($name, Self::$variant),)+
            ];

            pub(crate) fn find(name: &str) -> Option<Self> {
                match name {
                    "call/cc" => Some(Self::CallCc),
                    $($name => Some(Self::$variant),)+
                    _ => None,
                }
            }

            pub(crate) fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                    Self::ParameterBody => unreachable!("internal primitive"),
                }
            }
        }
    };
}

primitives! {
    Add => "+", Sub => "-", Mul => "*", Div => "/",
    NumEq => "=", Lt => "<", Le => "<=", Gt => ">", Ge => ">=",
    Mod => "modulo", FloorRem => "floor-remainder", Quot => "quotient",
    Rem => "remainder", FloorQuot => "floor-quotient",
    TruncQuot => "truncate-quotient", TruncRem => "truncate-remainder",
    Zero => "zero?", Positive => "positive?", Negative => "negative?",
    Even => "even?", Odd => "odd?", Abs => "abs", Min => "min", Max => "max",
    Integer => "integer?", Number => "number?", Exact => "exact?", Inexact => "inexact?",
    Boolean => "boolean?", Character => "char?", Symbol => "symbol?", Text => "string?",
    CharToInteger => "char->integer", IntegerToChar => "integer->char",
    Not => "not", Null => "null?", Pair => "pair?", IsList => "list?",
    Cons => "cons", Car => "car", Cdr => "cdr", Caar => "caar", Cadr => "cadr",
    Cdar => "cdar", Cddr => "cddr", Caddr => "caddr", Cadddr => "cadddr",
    SetCar => "set-car!", SetCdr => "set-cdr!", List => "list", Length => "length",
    Reverse => "reverse", Append => "append", ListRef => "list-ref", ListTail => "list-tail",
    MakeList => "make-list", ListSet => "list-set!", ListCopy => "list-copy",
    Member => "member", Memq => "memq", Memv => "memv",
    Assoc => "assoc", Assq => "assq", Assv => "assv",
    Vector => "vector", IsVector => "vector?", MakeVector => "make-vector",
    VectorRef => "vector-ref", VectorSet => "vector-set!", VectorLength => "vector-length",
    VectorToList => "vector->list", ListToVector => "list->vector",
    Eq => "eq?", Eqv => "eqv?", Equal => "equal?", Procedure => "procedure?", Apply => "apply",
    CallCc => "call-with-current-continuation",
    Values => "values", CallWithValues => "call-with-values",
    DynamicWind => "dynamic-wind", MakeParameter => "make-parameter",
    WithExceptionHandler => "with-exception-handler", Raise => "raise",
    RaiseContinuable => "raise-continuable", IsCondition => "error-object?",
    ConditionMessage => "error-object-message", ConditionIrritants => "error-object-irritants",
    FileErrorP => "file-error?",
    StringLength => "string-length", StringRef => "string-ref", StringAppend => "string-append",
    StringToSymbol => "string->symbol", SymbolToString => "symbol->string",
    RaiseError => "error",
    BooleanEq => "boolean=?", SymbolEq => "symbol=?",
    CharEq => "char=?", CharLt => "char<?", CharLe => "char<=?",
    CharGt => "char>?", CharGe => "char>=?",
    StringEq => "string=?", StringLt => "string<?", StringLe => "string<=?",
    StringGt => "string>?", StringGe => "string>=?",
    IsBytevector => "bytevector?", MakeBytevector => "make-bytevector", Bytevector => "bytevector",
    BytevectorLength => "bytevector-length", BytevectorRef => "bytevector-u8-ref",
    BytevectorSet => "bytevector-u8-set!", BytevectorCopy => "bytevector-copy",
    BytevectorCopyInto => "bytevector-copy!", BytevectorAppend => "bytevector-append",
    Utf8ToString => "utf8->string", StringToUtf8 => "string->utf8",
    MakeStringFromChars => "string",
    CurrentInputPort => "current-input-port", CurrentOutputPort => "current-output-port",
    CurrentErrorPort => "current-error-port",
    PortP => "port?", InputPortP => "input-port?", OutputPortP => "output-port?",
    TextualPortP => "textual-port?", BinaryPortP => "binary-port?",
    InputOpenP => "input-port-open?", OutputOpenP => "output-port-open?",
    ClosePort => "close-port", CloseInputPort => "close-input-port", CloseOutputPort => "close-output-port",
    OpenInputString => "open-input-string", OpenOutputString => "open-output-string",
    GetOutputString => "get-output-string", OpenInputBytevector => "open-input-bytevector",
    OpenOutputBytevector => "open-output-bytevector", GetOutputBytevector => "get-output-bytevector",
    Eof => "eof-object", EofP => "eof-object?", ReadErrorP => "read-error?",
    Read => "read", ReadChar => "read-char", PeekChar => "peek-char", ReadLine => "read-line",
    ReadString => "read-string", CharReady => "char-ready?",
    ReadU8 => "read-u8", PeekU8 => "peek-u8", U8Ready => "u8-ready?",
    ReadBytevector => "read-bytevector", ReadBytevectorInto => "read-bytevector!",
    Write => "write", WriteShared => "write-shared", WriteSimple => "write-simple", Display => "display",
    WriteChar => "write-char", WriteString => "write-string", Newline => "newline",
    WriteU8 => "write-u8", WriteBytevector => "write-bytevector", FlushOutputPort => "flush-output-port",
    CallWithPort => "call-with-port",
    ExactIntegerP => "exact-integer?", RealP => "real?", ComplexP => "complex?",
    RationalP => "rational?", ToExact => "exact", ToInexact => "inexact",
    Floor => "floor", Ceiling => "ceiling", Truncate => "truncate", Round => "round",
    Square => "square", Expt => "expt", ExactIntegerSqrt => "exact-integer-sqrt",
    Numerator => "numerator", Denominator => "denominator", Rationalize => "rationalize",
    Gcd => "gcd", Lcm => "lcm", FloorDiv => "floor/", TruncateDiv => "truncate/",
    NumberToString => "number->string", StringToNumber => "string->number",
    Features => "features",
    MakeString => "make-string", StringSet => "string-set!",
    Substring => "substring", StringCopy => "string-copy", StringCopyInto => "string-copy!",
    StringFill => "string-fill!", StringToList => "string->list", ListToString => "list->string",
    StringToVector => "string->vector", VectorToString => "vector->string",
    VectorCopy => "vector-copy", VectorCopyInto => "vector-copy!",
    VectorFill => "vector-fill!", VectorAppend => "vector-append",
    Map => "map", ForEach => "for-each", StringMap => "string-map", StringForEach => "string-for-each",
    VectorMap => "vector-map", VectorForEach => "vector-for-each",
    Caaar => "caaar", Caadr => "caadr", Cadar => "cadar",
    Cdaar => "cdaar", Cdadr => "cdadr", Cddar => "cddar", Cdddr => "cdddr",
    Caaaar => "caaaar", Caaadr => "caaadr", Caadar => "caadar", Caaddr => "caaddr",
    Cadaar => "cadaar", Cadadr => "cadadr", Caddar => "caddar",
    Cdaaar => "cdaaar", Cdaadr => "cdaadr", Cdadar => "cdadar", Cdaddr => "cdaddr",
    Cddaar => "cddaar", Cddadr => "cddadr", Cdddar => "cdddar", Cddddr => "cddddr",
}

impl Primitive {
    pub(crate) fn is_cxr(self) -> bool {
        matches!(self, Self::Caddr | Self::Cadddr)
            || (Self::Caaar as usize..=Self::Cddddr as usize).contains(&(self as usize))
    }
}

pub(crate) fn arity() -> Error {
    Error::new("wrong number of arguments")
}

pub(crate) fn numeric() -> Error {
    Error::new("expected a number")
}

pub(crate) fn overflow() -> Error {
    Error::new("integer overflow or division by zero")
}

pub(crate) fn number(value: Value) -> Result<f64> {
    match value {
        Value::Integer(n) => Ok(n as f64),
        Value::Float(n) => Ok(n),
        _ => Err(numeric()),
    }
}

pub(crate) fn index(value: Value) -> Result<usize> {
    usize::try_from(value.as_integer()?).map_err(|_| Error::new("expected a nonnegative index"))
}

fn ordered<T: Ord>(
    args: &[Value],
    get: impl Fn(Value) -> Result<T>,
    accept: fn(Ordering) -> bool,
) -> Result<Value> {
    if args.len() < 2 {
        return Err(arity());
    }
    let mut previous = get(args[0])?;
    let mut matches = true;
    for &arg in &args[1..] {
        let next = get(arg)?;
        matches &= accept(previous.cmp(&next));
        previous = next;
    }
    Ok(Value::Boolean(matches))
}

fn extended(vm: &mut Engine, primitive: Primitive, args: &[Value]) -> Result<Value> {
    use Primitive::*;
    let accept = match primitive {
        operation if numbers::is_operation(operation) => {
            return numbers::apply(vm, operation, args);
        }
        operation if sequences::is_operation(operation) => {
            return sequences::apply(vm, operation, args);
        }
        BooleanEq | SymbolEq | CharEq | StringEq => Ordering::is_eq,
        CharLt | StringLt => Ordering::is_lt,
        CharLe | StringLe => Ordering::is_le,
        CharGt | StringGt => Ordering::is_gt,
        CharGe | StringGe => Ordering::is_ge,
        MakeStringFromChars => {
            let string = args
                .iter()
                .map(|value| match value {
                    Value::Character(c) => Ok(*c),
                    _ => Err(Error::new("expected a character")),
                })
                .collect::<Result<String>>()?;
            return Ok(vm.allocate(Object::Text(string, true)));
        }
        _ => return bytevectors::apply(vm, primitive, args),
    };
    match primitive {
        BooleanEq => ordered(
            args,
            |value| match value {
                Value::Boolean(value) => Ok(value),
                _ => Err(Error::new("expected a boolean")),
            },
            accept,
        ),
        SymbolEq => ordered(
            args,
            |value| match vm.object(value)? {
                Object::Symbol(name) => Ok(name.as_str()),
                _ => Err(Error::new("expected a symbol")),
            },
            accept,
        ),
        CharEq | CharLt | CharLe | CharGt | CharGe => ordered(
            args,
            |value| match value {
                Value::Character(value) => Ok(value),
                _ => Err(Error::new("expected a character")),
            },
            accept,
        ),
        _ => ordered(args, |value| text(vm, value), accept),
    }
}

#[inline]
pub(crate) fn exact_binary(op: Primitive, a: i64, b: i64) -> Option<Value> {
    let int = match op {
        Primitive::Add => a.checked_add(b)?,
        Primitive::Sub => a.checked_sub(b)?,
        Primitive::Mul => a.checked_mul(b)?,
        Primitive::NumEq => return Some(Value::Boolean(a == b)),
        Primitive::Lt => return Some(Value::Boolean(a < b)),
        Primitive::Le => return Some(Value::Boolean(a <= b)),
        Primitive::Gt => return Some(Value::Boolean(a > b)),
        Primitive::Ge => return Some(Value::Boolean(a >= b)),
        Primitive::Mod | Primitive::FloorRem => {
            let r = if b == -1 { 0 } else { a.checked_rem(b)? };
            if r != 0 && (r < 0) != (b < 0) {
                r + b
            } else {
                r
            }
        }
        Primitive::Rem | Primitive::TruncRem => {
            if b == -1 {
                0
            } else {
                a.checked_rem(b)?
            }
        }
        _ => return None,
    };
    Some(Value::Integer(int))
}

#[inline]
pub(crate) fn arithmetic(p: Primitive, a: Value, b: Value) -> Result<Value> {
    use Primitive::*;
    if let (Value::Integer(a), Value::Integer(b)) = (a, b) {
        if let Some(value) = exact_binary(p, a, b) {
            return Ok(value);
        }
        let value = match p {
            Add | Sub | Mul | Mod | FloorRem | Rem | TruncRem => None,
            Div => {
                if trunc_rem(a, b)? != 0 {
                    return Ok(Value::Float(a as f64 / b as f64));
                }
                a.checked_div(b)
            }
            FloorQuot => {
                return a
                    .checked_div(b)
                    .and_then(|q| {
                        let r = a % b;
                        if r != 0 && (r < 0) != (b < 0) {
                            q.checked_sub(1)
                        } else {
                            Some(q)
                        }
                    })
                    .map(Value::Integer)
                    .ok_or_else(overflow);
            }
            Quot | TruncQuot => a.checked_div(b),
            Min => Some(a.min(b)),
            Max => Some(a.max(b)),
            _ => return Err(numeric()),
        };
        return value.map(Value::Integer).ok_or_else(overflow);
    }
    match p {
        NumEq | Lt | Le | Gt | Ge => {
            let order = numbers::compare(a, b)?;
            return Ok(Value::Boolean(order.is_some_and(|order| match p {
                NumEq => order.is_eq(),
                Lt => order.is_lt(),
                Le => order.is_le(),
                Gt => order.is_gt(),
                Ge => order.is_ge(),
                _ => unreachable!(),
            })));
        }
        FloorQuot | Quot | TruncQuot => {
            return numbers::integer_division(a, b, p == FloorQuot).map(|(q, _)| q);
        }
        Mod | FloorRem | Rem | TruncRem => {
            return numbers::inexact_remainder(a, b, matches!(p, Mod | FloorRem));
        }
        _ => {}
    }
    let (a, b) = (number(a)?, number(b)?);
    Ok(match p {
        Add => Value::Float(a + b),
        Sub => Value::Float(a - b),
        Mul => Value::Float(a * b),
        Div => Value::Float(a / b),
        Min => Value::Float(a.min(b)),
        Max => Value::Float(a.max(b)),
        _ => return Err(Error::new("expected exact integer operands")),
    })
}

pub(crate) fn trunc_rem(a: i64, b: i64) -> Result<i64> {
    if b == -1 {
        Ok(0)
    } else {
        a.checked_rem(b).ok_or_else(overflow)
    }
}

#[inline]
pub(crate) fn floor_rem(a: i64, b: i64) -> Result<i64> {
    let r = trunc_rem(a, b)?;
    Ok(if r != 0 && (r < 0) != (b < 0) {
        r + b
    } else {
        r
    })
}

#[inline]
pub(crate) fn pair(vm: &Engine, value: Value) -> Result<(Value, Value)> {
    vm.pair(value)
}

pub(crate) fn vector(vm: &Engine, value: Value) -> Result<&[Value]> {
    match vm.object(value) {
        Ok(Object::Vector(values, _)) => Ok(values),
        Err(error) if matches!(value, Value::Object(_)) => Err(error),
        _ => Err(value.expected("a vector")),
    }
}

pub(crate) fn text(vm: &Engine, value: Value) -> Result<&str> {
    match vm.object(value) {
        Ok(Object::Text(text, _)) => Ok(text),
        Err(error) if matches!(value, Value::Object(_)) => Err(error),
        _ => Err(value.expected("a string")),
    }
}

pub(crate) fn list_parts(vm: &Engine, mut value: Value) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut fast = value;
    while value != Value::Nil {
        let (head, tail) = pair(vm, value)?;
        items.push(head);
        value = tail;
        fast = pair(vm, fast)
            .and_then(|(_, tail)| pair(vm, tail))
            .map_or(Value::Nil, |(_, tail)| tail);
        if value != Value::Nil && fast == value {
            return Err(Error::new("expected an acyclic list"));
        }
    }
    Ok(items)
}

fn list_tail(vm: &Engine, mut list: Value, offset: Value) -> Result<Value> {
    for _ in 0..index(offset)? {
        list = pair(vm, list)?.1;
    }
    Ok(list)
}

fn equal(vm: &Engine, a: Value, b: Value) -> Result<Value> {
    let mut pending = vec![(a, b)];
    let mut seen = std::collections::HashSet::new();
    while let Some((a, b)) = pending.pop() {
        if numbers::eqv(a, b) {
            continue;
        }
        let (Value::Object(a_ref), Value::Object(b_ref)) = (a, b) else {
            return Ok(Value::Boolean(false));
        };
        if !seen.insert((a_ref, b_ref)) {
            continue;
        }
        if let (Ok((a, d)), Ok((b, e))) = (vm.pair(a), vm.pair(b)) {
            pending.extend([(a, b), (d, e)]);
            continue;
        }
        match (vm.object(a), vm.object(b)) {
            (Ok(Object::Vector(a, _)), Ok(Object::Vector(b, _))) if a.len() == b.len() => {
                pending.extend(a.iter().copied().zip(b.iter().copied()));
            }
            (Ok(Object::Text(a, _)), Ok(Object::Text(b, _))) if a == b => {}
            (Ok(Object::Bytevector(a, _)), Ok(Object::Bytevector(b, _))) if a == b => {}
            _ => return Ok(Value::Boolean(false)),
        }
    }
    Ok(Value::Boolean(true))
}

pub(crate) fn unary(vm: &mut Engine, p: Primitive, a: Value) -> Result<Value> {
    use Primitive::*;
    Ok(match p {
        Values => a,
        Add | Mul | Min | Max => {
            number(a)?;
            a
        }
        Sub => return arithmetic(Sub, Value::Integer(0), a),
        Div => return arithmetic(Div, Value::Integer(1), a),
        Zero => return arithmetic(NumEq, a, Value::Integer(0)),
        Positive => return arithmetic(Gt, a, Value::Integer(0)),
        Negative => return arithmetic(Lt, a, Value::Integer(0)),
        Abs => match a {
            Value::Integer(n) => Value::Integer(n.checked_abs().ok_or_else(overflow)?),
            _ => Value::Float(number(a)?.abs()),
        },
        Even | Odd => {
            let even = match a {
                Value::Integer(n) => n % 2 == 0,
                value => numbers::finite_integer(value)? % 2.0 == 0.0,
            };
            Value::Boolean(even == (p == Even))
        }
        Integer => Value::Boolean(
            matches!(a, Value::Integer(_))
                || matches!(a, Value::Float(n) if n.is_finite() && n.fract() == 0.0),
        ),
        Number => Value::Boolean(matches!(a, Value::Integer(_) | Value::Float(_))),
        Exact => Value::Boolean(matches!(a, Value::Integer(_))),
        Inexact => Value::Boolean(matches!(a, Value::Float(_))),
        Boolean => Value::Boolean(matches!(a, Value::Boolean(_))),
        Character => Value::Boolean(matches!(a, Value::Character(_))),
        Symbol => Value::Boolean(matches!(vm.object(a), Ok(Object::Symbol(_)))),
        Text => Value::Boolean(matches!(vm.object(a), Ok(Object::Text(..)))),
        CharToInteger => match a {
            Value::Character(c) => Value::Integer(i64::from(u32::from(c))),
            _ => return Err(Error::new("expected a character")),
        },
        IntegerToChar => Value::Character(
            u32::try_from(a.as_integer()?)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| Error::new("invalid Unicode scalar value"))?,
        ),
        Not => Value::Boolean(!a.truthy()),
        Null => Value::Boolean(a == Value::Nil),
        Pair => Value::Boolean(vm.pair(a).is_ok()),
        IsList => Value::Boolean(list_parts(vm, a).is_ok()),
        Car => pair(vm, a)?.0,
        Cdr => pair(vm, a)?.1,
        Caar => pair(vm, pair(vm, a)?.0)?.0,
        Cadr => pair(vm, pair(vm, a)?.1)?.0,
        Cdar => pair(vm, pair(vm, a)?.0)?.1,
        Cddr => pair(vm, pair(vm, a)?.1)?.1,
        Caddr => pair(vm, pair(vm, pair(vm, a)?.1)?.1)?.0,
        Cadddr => pair(vm, pair(vm, pair(vm, pair(vm, a)?.1)?.1)?.1)?.0,
        List => vm.cons(a, Value::Nil),
        MakeList => vm.make_list(index(a)?, Value::Unspecified)?,
        ListCopy => vm.copy_list(a)?,
        Length => Value::Integer(list_parts(vm, a)?.len() as i64),
        Reverse => {
            let values = list_parts(vm, a)?;
            vm.list(values.into_iter().rev())
        }
        IsVector => Value::Boolean(matches!(vm.object(a), Ok(Object::Vector(..)))),
        Vector => vm.allocate(Object::Vector(vec![a], true)),
        MakeVector => return binary(vm, MakeVector, a, Value::Unspecified),
        VectorLength => Value::Integer(vector(vm, a)?.len() as i64),
        VectorToList => vm.list(vector(vm, a)?.to_vec().into_iter()),
        ListToVector => vm.allocate(Object::Vector(list_parts(vm, a)?, true)),
        Procedure => Value::Boolean(vm.is_callable(a)),
        StringLength => Value::Integer(text(vm, a)?.chars().count() as i64),
        StringAppend => vm.allocate(Object::Text(text(vm, a)?.to_owned(), true)),
        StringToSymbol => {
            let name = text(vm, a)?.to_owned();
            vm.symbol(&name)
        }
        SymbolToString => match vm.object(a)? {
            Object::Symbol(s) => vm.allocate(Object::Text(s.clone(), false)),
            _ => return Err(Error::new("expected a symbol")),
        },
        Append => a,
        IsCondition => Value::Boolean(matches!(vm.object(a), Ok(Object::Condition(..)))),
        // The built-in engine has memory ports and no operations that create
        // file conditions.
        FileErrorP => Value::Boolean(false),
        ConditionMessage | ConditionIrritants => {
            let Ok(Object::Condition(message, irritants, _)) = vm.object(a) else {
                return Err(Error::new("expected an error object"));
            };
            if p == ConditionMessage {
                *message
            } else {
                *irritants
            }
        }
        p if p.is_cxr() => {
            let name = p.name().as_bytes();
            name[1..name.len() - 1]
                .iter()
                .rev()
                .try_fold(a, |value, &operation| {
                    let (car, cdr) = pair(vm, value)?;
                    Ok(if operation == b'a' { car } else { cdr })
                })?
        }
        _ => return extended(vm, p, &[a]),
    })
}

#[inline]
pub(crate) fn binary(vm: &mut Engine, p: Primitive, a: Value, b: Value) -> Result<Value> {
    use Primitive::*;
    Ok(match p {
        Add | Sub | Mul | Div | NumEq | Lt | Le | Gt | Ge | Mod | FloorRem | Quot | Rem
        | FloorQuot | TruncQuot | TruncRem | Min | Max => return arithmetic(p, a, b),
        Cons => vm.cons(a, b),
        SetCar | SetCdr => return vm.set_pair(a, b, p == SetCar),
        List => vm.list([a, b].into_iter()),
        MakeList => vm.make_list(index(a)?, b)?,
        ListTail => list_tail(vm, a, b)?,
        ListRef => pair(vm, list_tail(vm, a, b)?)?.0,
        MakeVector => {
            let size = index(a)?;
            let mut values = Vec::new();
            values
                .try_reserve_exact(size)
                .map_err(|_| Error::new("vector too large"))?;
            values.resize(size, b);
            vm.allocate(Object::Vector(values, true))
        }
        Vector => vm.allocate(Object::Vector(vec![a, b], true)),
        VectorRef => *vector(vm, a)?
            .get(index(b)?)
            .ok_or_else(|| Error::new("vector index out of range"))?,
        StringRef => Value::Character(
            text(vm, a)?
                .chars()
                .nth(index(b)?)
                .ok_or_else(|| Error::new("string index out of range"))?,
        ),
        StringAppend => {
            let mut result = text(vm, a)?.to_owned();
            result.push_str(text(vm, b)?);
            vm.allocate(Object::Text(result, true))
        }
        Eq | Eqv => Value::Boolean(numbers::eqv(a, b)),
        Equal => return equal(vm, a, b),
        Append => {
            let values = list_parts(vm, a)?;
            values
                .into_iter()
                .rfold(b, |tail, value| vm.cons(value, tail))
        }
        _ => return extended(vm, p, &[a, b]),
    })
}

pub(crate) fn vector_set(vm: &mut Engine, a: Value, b: Value, c: Value) -> Result<Value> {
    let i = index(b)?;
    let Object::Vector(values, true) = vm.object_mut(a)? else {
        return Err(Error::new("expected a mutable vector"));
    };
    *values
        .get_mut(i)
        .ok_or_else(|| Error::new("vector index out of range"))? = c;
    Ok(Value::Unspecified)
}

pub(crate) fn apply(vm: &mut Engine, p: Primitive, args: &[Value]) -> Result<Value> {
    use Primitive::*;
    if p == Values {
        return Ok(vm.pack_values(args));
    }
    match args {
        [a] => return unary(vm, p, *a),
        [a, b] => return binary(vm, p, *a, *b),
        [a, b, c] if p == VectorSet => return vector_set(vm, *a, *b, *c),
        [list, offset, value] if p == ListSet => {
            return vm.set_pair(list_tail(vm, *list, *offset)?, *value, true);
        }
        _ => {}
    }
    match p {
        Add | Mul | Sub | Div | Min | Max => {
            let (&first, rest) = match args.split_first() {
                Some(parts) => parts,
                None if p == Add => return Ok(Value::Integer(0)),
                None if p == Mul => return Ok(Value::Integer(1)),
                None => return Err(arity()),
            };
            rest.iter().try_fold(first, |a, &b| arithmetic(p, a, b))
        }
        NumEq | Lt | Le | Gt | Ge => {
            if args.len() < 2 {
                return Err(arity());
            }
            for pair in args.windows(2) {
                if !arithmetic(p, pair[0], pair[1])?.truthy() {
                    return Ok(Value::Boolean(false));
                }
            }
            Ok(Value::Boolean(true))
        }
        List => Ok(vm.list(args.iter().copied())),
        Features if args.is_empty() => Ok(vm.features()),
        Vector => Ok(vm.allocate(Object::Vector(args.to_vec(), true))),
        Append => {
            let Some((&last, rest)) = args.split_last() else {
                return Ok(Value::Nil);
            };
            rest.iter()
                .rev()
                .try_fold(last, |tail, &list| binary(vm, Append, list, tail))
        }
        StringAppend => {
            let mut joined = String::new();
            for &arg in args {
                joined.push_str(text(vm, arg)?);
            }
            Ok(vm.allocate(Object::Text(joined, true)))
        }
        _ => extended(vm, p, args),
    }
}
