use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

use crate::{Error, Result, libraries::Namespace, reader::Datum};

#[derive(Clone)]
pub(crate) struct Transformer {
    ellipsis: Option<String>,
    literals: HashSet<String>,
    rules: Vec<(Datum, Datum)>,
}

#[derive(Clone)]
enum Capture {
    Value(Datum),
    Repeated(Vec<Capture>),
}

type Captures = HashMap<String, Capture>;

#[derive(Clone, Copy)]
pub(crate) struct Mark {
    pub(crate) namespace: Namespace,
    pub(crate) serial: u64,
}

impl Mark {
    pub(crate) fn name(self, name: &str) -> Datum {
        Datum::Name(format!("\0{}\0{}\0{name}", self.namespace, self.serial))
    }

    pub(crate) fn split(name: &str) -> Option<(Self, &str)> {
        let (namespace, rest) = name.strip_prefix('\0')?.split_once('\0')?;
        let (serial, name) = rest.split_once('\0')?;
        Some((
            Self {
                namespace: namespace.parse().ok()?,
                serial: serial.parse().ok()?,
            },
            name,
        ))
    }
}

pub(crate) fn spelling(mut name: &str) -> &str {
    while let Some((_, original)) = Mark::split(name) {
        name = original;
    }
    if name.starts_with("\0\0") {
        &name[1..]
    } else {
        name
    }
}

pub(crate) fn identifier_key(name: &str) -> Cow<'_, str> {
    if name.starts_with('\0') {
        // Marks start with NUL followed by a decimal namespace. Double a
        // leading NUL in source names to keep them distinct from marked names.
        Cow::Owned(format!("\0{name}"))
    } else {
        Cow::Borrowed(name)
    }
}

impl Transformer {
    pub(crate) fn parse(spec: &Datum) -> Result<Self> {
        let [_, rest @ ..] = spec.list()? else {
            return Err(Error::new("empty syntax transformer"));
        };
        let (ellipsis, literals, rules) = match rest {
            [Datum::Name(ellipsis), literals, rules @ ..] => {
                (Some(ellipsis.clone()), literals, rules)
            }
            [literals, rules @ ..] => (None, literals, rules),
            _ => return Err(Error::new("syntax-rules requires a literal list")),
        };
        let literals = literals
            .list()?
            .iter()
            .map(|literal| {
                literal
                    .name()
                    .map(str::to_owned)
                    .ok_or_else(|| Error::new("invalid syntax-rules literal"))
            })
            .collect::<Result<HashSet<_>>>()?;
        let mut transformer = Self {
            ellipsis,
            literals,
            rules: Vec::new(),
        };
        for rule in rules {
            let [pattern, template] = rule.list()? else {
                return Err(Error::new("syntax-rules rule needs a pattern and template"));
            };
            let Datum::List(items, tail) = pattern else {
                return Err(Error::new("syntax-rules pattern must be a list"));
            };
            let Some((head, rest)) = items.split_first() else {
                return Err(Error::new("empty syntax-rules pattern"));
            };
            if head.name().is_none() {
                return Err(Error::new("syntax-rules pattern needs a keyword"));
            }
            let pattern = Datum::List(rest.to_vec(), tail.clone());
            let mut names = Vec::new();
            transformer.pattern_names(&pattern, &mut names);
            let unique: HashSet<_> = names.iter().copied().collect();
            if names.len() != unique.len() {
                return Err(Error::new("duplicate syntax-rules pattern variable"));
            }
            transformer.rules.push((pattern, template.clone()));
        }
        Ok(transformer)
    }

    pub(crate) fn expand(
        &self,
        args: &[Datum],
        mark: Mark,
        same_binding: impl Fn(&str, &str) -> bool,
    ) -> Result<Datum> {
        let args = Datum::List(args.to_vec(), None);
        let mut remaining = 50_000;
        for (pattern, template) in &self.rules {
            let mut captures = Captures::new();
            if self.matches(pattern, &args, &mut captures, &same_binding, &mut remaining)? {
                return self.render(template, &captures, &mut Vec::new(), mark, &mut remaining);
            }
        }
        Err(Error::new("no matching syntax-rules pattern"))
    }

    fn is_variable(&self, name: &str) -> bool {
        spelling(name) != "_" && !self.is_ellipsis(name) && !self.literals.contains(name)
    }

    fn is_ellipsis(&self, name: &str) -> bool {
        !self.literals.contains(name)
            && self
                .ellipsis
                .as_deref()
                .map_or_else(|| spelling(name) == "...", |ellipsis| name == ellipsis)
    }

    fn pattern_names<'a>(&self, pattern: &'a Datum, out: &mut Vec<&'a str>) {
        match pattern {
            Datum::Name(name) if self.is_variable(name) => out.push(name),
            Datum::List(items, tail) => {
                for item in items.iter().chain(tail.as_deref()) {
                    self.pattern_names(item, out);
                }
            }
            Datum::Vector(items) => {
                for item in items {
                    self.pattern_names(item, out);
                }
            }
            _ => {}
        }
    }

    fn matches(
        &self,
        pattern: &Datum,
        input: &Datum,
        captures: &mut Captures,
        same_binding: &impl Fn(&str, &str) -> bool,
        remaining: &mut usize,
    ) -> Result<bool> {
        charge(remaining)?;
        Ok(match (pattern, input) {
            (Datum::Name(variable), input) if self.is_variable(variable) => {
                captures.insert(variable.clone(), Capture::Value(input.clone()));
                true
            }
            (Datum::Name(name), _) if spelling(name) == "_" && !self.literals.contains(name) => {
                true
            }
            (Datum::Name(name), Datum::Name(input)) => same_binding(name, input),
            (Datum::List(pattern, ptail), Datum::List(input, itail)) => self.match_sequence(
                (pattern, ptail.as_deref()),
                (input, itail.as_deref()),
                captures,
                same_binding,
                remaining,
            )?,
            (Datum::Vector(pattern), Datum::Vector(input)) => self.match_sequence(
                (pattern, None),
                (input, None),
                captures,
                same_binding,
                remaining,
            )?,
            (pattern, input) => pattern == input,
        })
    }

    fn match_sequence(
        &self,
        mut pattern: (&[Datum], Option<&Datum>),
        mut input: (&[Datum], Option<&Datum>),
        captures: &mut Captures,
        same_binding: &impl Fn(&str, &str) -> bool,
        remaining: &mut usize,
    ) -> Result<bool> {
        while let Some((head, rest)) = pattern.0.split_first() {
            if rest
                .first()
                .and_then(Datum::name)
                .is_some_and(|name| self.is_ellipsis(name))
            {
                let mut variables = Vec::new();
                self.pattern_names(head, &mut variables);
                let mut groups = Vec::new();
                for item in input.0 {
                    let mut group = Captures::new();
                    if !self.matches(head, item, &mut group, same_binding, remaining)? {
                        break;
                    }
                    groups.push(group);
                }
                for count in (0..=groups.len()).rev() {
                    charge(remaining)?;
                    let mut suffix = Captures::new();
                    if self.match_sequence(
                        (&rest[1..], pattern.1),
                        (&input.0[count..], input.1),
                        &mut suffix,
                        same_binding,
                        remaining,
                    )? {
                        captures.extend(suffix);
                        for name in variables {
                            let values = groups[..count]
                                .iter_mut()
                                .map(|group| group.remove(name).unwrap())
                                .collect();
                            captures.insert(name.into(), Capture::Repeated(values));
                        }
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            let Some((item, input_rest)) = input.0.split_first() else {
                return Ok(false);
            };
            if !self.matches(head, item, captures, same_binding, remaining)? {
                return Ok(false);
            }
            pattern.0 = rest;
            input.0 = input_rest;
        }
        match pattern.1 {
            Some(tail) => {
                if input.0.is_empty()
                    && let Some(rest) = input.1
                {
                    self.matches(tail, rest, captures, same_binding, remaining)
                } else {
                    let rest = Datum::List(input.0.to_vec(), input.1.cloned().map(Box::new));
                    self.matches(tail, &rest, captures, same_binding, remaining)
                }
            }
            None => Ok(input.0.is_empty() && input.1.is_none()),
        }
    }

    fn render(
        &self,
        template: &Datum,
        captures: &Captures,
        path: &mut Vec<usize>,
        mark: Mark,
        remaining: &mut usize,
    ) -> Result<Datum> {
        charge(remaining)?;
        Ok(match template {
            Datum::Name(name) if captures.contains_key(name) => {
                match at_path(&captures[name], path)? {
                    Capture::Value(value) => value.clone(),
                    Capture::Repeated(_) => {
                        return Err(Error::new("pattern variable requires more ellipses"));
                    }
                }
            }
            Datum::Name(name) => mark.name(name),
            Datum::List(items, tail) => {
                if let [ellipsis, item] = items.as_slice()
                    && tail.is_none()
                    && ellipsis.name().is_some_and(|name| self.is_ellipsis(name))
                {
                    return self.render_escaped(item, captures, path, mark, remaining);
                }
                let items = self.render_sequence(items, captures, path, mark, remaining)?;
                let tail = tail
                    .as_deref()
                    .map(|tail| {
                        self.render(tail, captures, path, mark, remaining)
                            .map(Box::new)
                    })
                    .transpose()?;
                match tail.map(|tail| *tail) {
                    Some(Datum::List(rest, tail)) => {
                        Datum::List(items.into_iter().chain(rest).collect(), tail)
                    }
                    other => Datum::List(items, other.map(Box::new)),
                }
            }
            Datum::Vector(items) => {
                Datum::Vector(self.render_sequence(items, captures, path, mark, remaining)?)
            }
            datum => datum.clone(),
        })
    }

    fn render_escaped(
        &self,
        datum: &Datum,
        captures: &Captures,
        path: &mut Vec<usize>,
        mark: Mark,
        remaining: &mut usize,
    ) -> Result<Datum> {
        charge(remaining)?;
        Ok(match datum {
            Datum::List(items, tail) => Datum::List(
                items
                    .iter()
                    .map(|item| self.render_escaped(item, captures, path, mark, remaining))
                    .collect::<Result<_>>()?,
                tail.as_deref()
                    .map(|tail| {
                        self.render_escaped(tail, captures, path, mark, remaining)
                            .map(Box::new)
                    })
                    .transpose()?,
            ),
            Datum::Vector(items) => Datum::Vector(
                items
                    .iter()
                    .map(|item| self.render_escaped(item, captures, path, mark, remaining))
                    .collect::<Result<_>>()?,
            ),
            datum => return self.render(datum, captures, path, mark, remaining),
        })
    }

    fn render_sequence(
        &self,
        mut items: &[Datum],
        captures: &Captures,
        path: &mut Vec<usize>,
        mark: Mark,
        remaining: &mut usize,
    ) -> Result<Vec<Datum>> {
        let mut output = Vec::new();
        while let Some((head, rest)) = items.split_first() {
            if rest
                .first()
                .and_then(Datum::name)
                .is_some_and(|name| self.is_ellipsis(name))
            {
                let mut count = None;
                repetition_count(head, captures, path, &mut count)?;
                let count = count.ok_or_else(|| {
                    Error::new("template ellipsis lacks a repeated pattern variable")
                })?;
                for index in 0..count {
                    path.push(index);
                    output.push(self.render(head, captures, path, mark, remaining)?);
                    path.pop();
                }
                items = &rest[1..];
            } else {
                output.push(self.render(head, captures, path, mark, remaining)?);
                items = rest;
            }
        }
        Ok(output)
    }
}

fn charge(remaining: &mut usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(1)
        .ok_or_else(|| Error::new("syntax-rules expansion limit exceeded"))?;
    Ok(())
}

fn at_path<'a>(mut capture: &'a Capture, path: &[usize]) -> Result<&'a Capture> {
    for &index in path {
        match capture {
            Capture::Repeated(values) => {
                capture = values
                    .get(index)
                    .ok_or_else(|| Error::new("incompatible template ellipses"))?;
            }
            Capture::Value(_) => break,
        }
    }
    Ok(capture)
}

fn repetition_count(
    datum: &Datum,
    captures: &Captures,
    path: &[usize],
    count: &mut Option<usize>,
) -> Result<()> {
    match datum {
        Datum::Name(name) => {
            if let Some(capture) = captures.get(name)
                && let Capture::Repeated(values) = at_path(capture, path)?
                && count
                    .replace(values.len())
                    .is_some_and(|old| old != values.len())
            {
                return Err(Error::new("incompatible template ellipses"));
            }
        }
        Datum::List(items, tail) => {
            for item in items.iter().chain(tail.as_deref()) {
                repetition_count(item, captures, path, count)?;
            }
        }
        Datum::Vector(items) => {
            for item in items {
                repetition_count(item, captures, path, count)?;
            }
        }
        _ => {}
    }
    Ok(())
}
