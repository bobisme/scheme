use super::{Candidate, Code, Inst, Kind, LANES, Plan, Trace};

impl Candidate {
    pub(super) fn optimize(&self, entry: Vec<Kind>, returns: Vec<Kind>) -> Plan {
        let mut code = self.code.clone();
        let mut deleted = vec![false; code.len()];
        let mut targets = vec![false; code.len()];
        let mut reads = [0usize; LANES];
        let mut written = [false; LANES];
        written[..usize::from(self.arity)].fill(true);
        for &local in &self.locals {
            written[usize::from(local)] = true;
        }
        for op in &mut code {
            if matches!(op.code, Code::Jump | Code::JumpFalse | Code::JumpTrue) {
                targets[op.extra as usize] = true;
            } else if op.code == Code::Tail {
                let first = op.b;
                *op = match self.arity {
                    0 => Inst::new(Code::TailZero, 0, 0, 0),
                    1 => Inst::new(Code::TailOne, 0, first, 0),
                    2 => Inst::new(Code::TailTwo, 0, first, first + 1),
                    3 => Inst {
                        extra: u32::from(first) + 2,
                        ..Inst::new(Code::TailThree, 0, first, first + 1)
                    },
                    _ => *op,
                };
            }
            if op.writes_output() {
                written[usize::from(op.out)] = true;
            }
        }

        // A move can be forwarded within a basic block as long as its source
        // still holds the captured value. Physical moves remain available to
        // successor blocks that read their destination.
        let identity = std::array::from_fn::<_, LANES, _>(|i| i as u8);
        let mut aliases = identity;
        for (pc, op) in code.iter_mut().enumerate() {
            if targets[pc] {
                aliases = identity;
            }
            op.rewrite_reads(&aliases);
            if op.writes_output() {
                let dst = op.out;
                for (i, alias) in aliases.iter_mut().enumerate() {
                    if *alias == dst {
                        *alias = i as u8;
                    }
                }
                aliases[usize::from(dst)] = if op.code == Code::Move { op.a } else { dst };
            }
            if matches!(
                op.code,
                Code::Jump
                    | Code::JumpFalse
                    | Code::JumpTrue
                    | Code::Return
                    | Code::Tail
                    | Code::TailZero
                    | Code::TailOne
                    | Code::TailTwo
                    | Code::TailThree
            ) {
                aliases = identity;
            }
            op.for_each_read(self.arity, |r| reads[usize::from(r)] += 1);
        }
        // Forwarding can leave dead copies that still count as consumers.
        for (pc, op) in code.iter().copied().enumerate().rev() {
            if op.code == Code::Move && op.out >= self.arity && reads[usize::from(op.out)] == 0 {
                deleted[pc] = true;
                reads[usize::from(op.a)] -= 1;
            }
        }
        coalesce_tail_arguments(&mut code, &targets, &deleted, &mut reads, self.arity);

        let mut divisors = Vec::new();
        for pc in 0..code.len() {
            if deleted[pc] {
                continue;
            }
            let op = code[pc];
            let next = code.get(pc + 1).copied().filter(|_| !targets[pc + 1]);
            if let Some(next) = next {
                if let Some(relation) = relation_code(op.code)
                    && matches!(next.code, Code::JumpFalse | Code::JumpTrue)
                    && next.a == op.out
                    && next.extra < (1 << 28)
                {
                    code[pc] = Inst {
                        code: Code::CompareBranch,
                        extra: (next.extra << 4)
                            | (relation << 1)
                            | u32::from(next.code == Code::JumpTrue),
                        ..op
                    };
                    deleted[pc + 1] = true;
                    continue;
                }
                if let Some((arithmetic, other, reversed)) = combine(op.out, next)
                    && reads[usize::from(op.out)] == 1
                    && op.out >= self.arity
                {
                    if op.code == Code::Host2 {
                        code[pc] = Inst {
                            code: Code::HostCombine,
                            out: next.out,
                            extra: op.extra
                                | (u32::from(other) << 8)
                                | (arithmetic << 16)
                                | (u32::from(reversed) << 18),
                            ..op
                        };
                        deleted[pc + 1] = true;
                        continue;
                    }
                    if op.code == Code::VectorRef
                        && let Some(set) = code.get(pc + 2).copied()
                        && !targets[pc + 2]
                        && set.code == Code::VectorSet
                        && set.a == op.a
                        && set.b == op.b
                        && set.extra == u32::from(next.out)
                        && reads[usize::from(next.out)] == 1
                        && next.out >= self.arity
                        && ![op.a, op.b].contains(&op.out)
                        && ![op.a, op.b].contains(&next.out)
                    {
                        code[pc] = Inst {
                            code: Code::VectorUpdate,
                            out: set.out,
                            extra: u32::from(other)
                                | (arithmetic << 8)
                                | (u32::from(reversed) << 10),
                            ..op
                        };
                        deleted[pc + 1] = true;
                        deleted[pc + 2] = true;
                        continue;
                    }
                }
                if op.code == Code::Mul
                    && next.code == Code::Add
                    && reads[usize::from(op.out)] == 1
                    && op.out >= self.arity
                    && (next.a == op.out || next.b == op.out)
                {
                    let addend = if next.a == op.out { next.b } else { next.a };
                    code[pc] = Inst {
                        code: Code::MultiplyAdd,
                        out: next.out,
                        extra: u32::from(addend),
                        ..op
                    };
                    deleted[pc + 1] = true;
                    continue;
                }
            }
            if matches!(op.code, Code::Mod | Code::Rem) && !written[usize::from(op.b)] {
                let extra = if let Some(i) = divisors.iter().position(|&reg| reg == op.b) {
                    i
                } else {
                    divisors.push(op.b);
                    divisors.len() - 1
                };
                code[pc] = Inst {
                    code: if op.code == Code::Mod {
                        Code::FastMod
                    } else {
                        Code::FastRem
                    },
                    extra: extra as u32,
                    ..op
                };
            }
        }

        let mut pairs = Vec::new();
        for pc in 0..code.len() {
            let first = code[pc];
            if deleted[pc]
                || !first.is_arithmetic()
                || first.out < self.arity
                || reads[usize::from(first.out)] != 1
            {
                continue;
            }
            let Some(next) = (pc + 1..code.len()).find(|&index| !deleted[index]) else {
                break;
            };
            let second = code[next];
            if targets[pc + 1..=next].iter().any(|&target| target)
                || !second.is_arithmetic()
                || second.code == Code::MultiplyAdd
                || second.a != first.out
                    && (second.b != first.out
                        || matches!(second.code, Code::FastMod | Code::FastRem))
            {
                continue;
            }
            if first.code == Code::MultiplyAdd
                && matches!(second.code, Code::FastMod | Code::FastRem)
                && second.a == first.out
            {
                code[pc] = Inst {
                    code: Code::ScaledReduce,
                    out: second.out,
                    extra: first.extra
                        | (second.extra << 8)
                        | (u32::from(second.code == Code::FastMod) << 16),
                    ..first
                };
                deleted[next] = true;
                continue;
            }
            pairs.push([first, second]);
            code[pc] = Inst {
                extra: (pairs.len() - 1) as u32,
                ..Inst::new(Code::ArithmeticPair, second.out, 0, 0)
            };
            deleted[next] = true;
        }

        let mut compact = Vec::with_capacity(code.len());
        let mut compact_returns = Vec::with_capacity(code.len());
        let mut remap = Vec::with_capacity(code.len());
        for (pc, op) in code.into_iter().enumerate() {
            remap.push(compact.len() as u32);
            if !deleted[pc] {
                compact.push(op);
                compact_returns.push(returns[pc]);
            }
        }
        for op in &mut compact {
            match op.code {
                Code::Jump | Code::JumpFalse | Code::JumpTrue => {
                    op.extra = remap[op.extra as usize]
                }
                Code::CompareBranch => {
                    op.extra = (remap[(op.extra >> 4) as usize] << 4) | (op.extra & 15)
                }
                _ => {}
            }
        }
        let effects = compact.iter().any(|op| {
            matches!(
                op.code,
                Code::Car
                    | Code::Cdr
                    | Code::VectorRef
                    | Code::VectorSet
                    | Code::VectorUpdate
                    | Code::Host2
                    | Code::HostCombine
            )
        });
        let trace = Trace::detect(&compact);
        let vector = invariant_vector(compact.iter(), &written);
        let vector_writes = compact
            .iter()
            .any(|op| matches!(op.code, Code::VectorSet | Code::VectorUpdate));
        Plan {
            entry,
            returns: compact_returns,
            code: compact,
            divisors,
            effects,
            trace,
            vector,
            vector_writes,
            pairs,
        }
    }
}

// Write a tail argument straight into its parameter lane when the temporary
// has exactly one consumer and the old parameter is dead along the suffix.
fn coalesce_tail_arguments(
    code: &mut [Inst],
    targets: &[bool],
    deleted: &[bool],
    reads: &mut [usize; LANES],
    arity: u8,
) {
    for pc in 0..code.len() {
        let tail = code[pc];
        let mut args = match tail.code {
            Code::TailOne => [tail.a, 1, 2],
            Code::TailTwo => [tail.a, tail.b, 2],
            Code::TailThree => [tail.a, tail.b, tail.extra as u8],
            _ => continue,
        };
        if targets[pc] {
            continue;
        }
        for parameter in 0..arity {
            let index = usize::from(parameter);
            let argument = args[index];
            if argument < arity || reads[usize::from(argument)] != 1 || args.contains(&parameter) {
                continue;
            }
            for (pos, op) in code[..pc].iter_mut().enumerate().rev() {
                if deleted[pos] {
                    if targets[pos] {
                        break;
                    }
                    continue;
                }
                if !op.writes_output() {
                    break;
                }
                if op.out == argument {
                    op.out = parameter;
                    reads[usize::from(argument)] -= 1;
                    reads[index] += 1;
                    args[index] = parameter;
                    break;
                }
                let mut reads_parameter = false;
                op.for_each_read(arity, |input| reads_parameter |= input == parameter);
                if reads_parameter || op.out == parameter || targets[pos] {
                    break;
                }
            }
        }
        let kind = if args[2] != 2 {
            Code::TailThree
        } else if args[1] != 1 {
            Code::TailTwo
        } else if args[0] != 0 {
            Code::TailOne
        } else {
            Code::TailZero
        };
        code[pc] = Inst {
            extra: u32::from(args[2]),
            ..Inst::new(kind, 0, args[0], args[1])
        };
    }
}

impl Inst {
    fn is_arithmetic(self) -> bool {
        matches!(
            self.code,
            Code::Add
                | Code::Sub
                | Code::Mul
                | Code::Mod
                | Code::Rem
                | Code::MultiplyAdd
                | Code::FastMod
                | Code::FastRem
        )
    }

    pub(super) fn writes_output(self) -> bool {
        !matches!(
            self.code,
            Code::Jump
                | Code::JumpFalse
                | Code::JumpTrue
                | Code::Tail
                | Code::TailZero
                | Code::TailOne
                | Code::TailTwo
                | Code::TailThree
                | Code::Return
        )
    }

    fn rewrite_reads(&mut self, aliases: &[u8; LANES]) {
        match self.code {
            Code::Jump | Code::Tail | Code::TailZero => {}
            Code::Move
            | Code::Zero
            | Code::Pair
            | Code::Null
            | Code::Car
            | Code::Cdr
            | Code::JumpFalse
            | Code::JumpTrue
            | Code::Return
            | Code::TailOne => {
                self.a = aliases[usize::from(self.a)];
            }
            _ => {
                self.a = aliases[usize::from(self.a)];
                self.b = aliases[usize::from(self.b)];
                if matches!(self.code, Code::VectorSet | Code::Host2 | Code::TailThree) {
                    self.extra = u32::from(aliases[self.extra as usize]);
                }
            }
        }
    }

    fn for_each_read(self, arity: u8, mut visit: impl FnMut(u8)) {
        match self.code {
            Code::Jump | Code::TailZero => {}
            Code::Tail => {
                // The callee is checked by type inference. The executor
                // uses the current closure directly.
                for i in 0..arity {
                    visit(self.b + i);
                }
            }
            Code::Move
            | Code::Zero
            | Code::Pair
            | Code::Null
            | Code::Car
            | Code::Cdr
            | Code::JumpFalse
            | Code::JumpTrue
            | Code::Return
            | Code::TailOne => visit(self.a),
            Code::Host2 | Code::VectorSet | Code::TailThree => {
                visit(self.a);
                visit(self.b);
                visit(self.extra as u8);
            }
            _ => {
                visit(self.a);
                visit(self.b);
            }
        }
    }
}

fn combine(produced: u8, next: Inst) -> Option<(u32, u8, bool)> {
    let op = match next.code {
        Code::Add => 0,
        Code::Sub => 1,
        Code::Mul => 2,
        _ => return None,
    };
    match (next.a == produced, next.b == produced) {
        (true, false) => Some((op, next.b, false)),
        (false, true) => Some((op, next.a, true)),
        _ => None,
    }
}
fn relation_code(code: Code) -> Option<u32> {
    Some(match code {
        Code::Eq => 0,
        Code::Lt => 1,
        Code::Le => 2,
        Code::Gt => 3,
        Code::Ge => 4,
        Code::Zero => 5,
        Code::Null => 6,
        Code::Pair => 7,
        _ => return None,
    })
}

fn invariant_vector<'a>(
    code: impl Iterator<Item = &'a Inst>,
    written: &[bool; LANES],
) -> Option<u8> {
    let mut vector = None;
    for op in code {
        match op.code {
            Code::Host2 | Code::HostCombine => return None,
            Code::VectorSet | Code::VectorRef | Code::VectorUpdate => {
                if written[usize::from(op.a)] || vector.is_some_and(|reg| reg != op.a) {
                    return None;
                }
                vector = Some(op.a);
            }
            _ => {}
        }
    }
    vector
}
