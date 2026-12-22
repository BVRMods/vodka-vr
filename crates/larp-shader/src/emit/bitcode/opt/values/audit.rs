//! Offline comparison of the SSA immediately before placement and after
//! REUSE | FIXED. Instruction IDs, types, functions and constant IDs are
//! stable across these passes. Do not reuse the optimiser's equality test.

use super::super::{Bin, Inst, Module, Op, Term, Tree, Ty, V, map_operands};
use crate::emit::bitcode::Block;
use std::collections::HashMap;

struct View<'a> {
    insts: &'a [Inst],
    blocks: &'a [Block],
}

struct Trace {
    // Fixed instructions in execution order per block, with symbolic operands.
    events: Vec<Vec<(u32, Ty, Op)>>,
    exits: Vec<Term>,
    definitions: Vec<usize>,
}

impl Module {
    // Reads (even immutable ones), barriers, other lanes, stores and phis
    // must match one for one. Treat unknown calls conservatively.
    fn placement_event(&self, op: &Op) -> bool {
        match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..)
            | Op::Extract(..) | Op::Gep(..) => false,
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.strip_prefix("dx.op.").unwrap_or("");
                !self.is_speculatable_pure_call(name, args)
                    && !matches!(name, "createHandle" | "createHandleFromHeap"
                        | "createHandleFromBinding" | "annotateHandle")
            }
            _ => true,
        }
    }

    fn placement_trace(
        &self,
        view: View<'_>,
        tree: &Tree,
        expressions: &mut HashMap<(Ty, Op), u32>,
    ) -> Result<Trace, String> {
        let n = view.insts.len();
        let mut definitions = vec![usize::MAX; n];
        let mut symbols = vec![None; n];
        let mut events = vec![Vec::new(); view.blocks.len()];
        let mut exits = Vec::new();

        // Phi results are symbols shared by both walks. Check each incoming
        // expression separately below, including its predecessor label. This
        // cuts cycles at the state carried from one iteration to the next.
        for &b in &tree.order {
            for &id in &view.blocks[b].phis {
                definitions[id as usize] = b;
                symbols[id as usize] = Some(V::Inst(id));
            }
        }
        let resolve = |symbols: &[Option<V>], v| match v {
            V::Inst(i) => symbols[i as usize],
            _ => Some(v),
        };
        for &b in &tree.order {
            for &id in &view.blocks[b].body {
                let i = id as usize;
                let inst = &view.insts[i];
                let mut op = inst.op.clone();
                let mut invalid = false;
                map_operands(&mut op, |v| {
                    if let V::Inst(j) = v {
                        let def = definitions[j as usize];
                        invalid |= def == usize::MAX || !Self::dominates(&tree.idom, def, b);
                    }
                    resolve(&symbols, v).unwrap_or(v)
                });
                if invalid {
                    return Err(format!("block {b}, %{id}: operand unavailable"));
                }
                definitions[i] = b;
                let value = if self.placement_event(&op) {
                    events[b].push((id, inst.ty, op));
                    id
                } else {
                    // Integer commutation is exact. Keep float operand order
                    // even in programs where fast math may allow more.
                    if let Op::Bin(Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor, x, y) = &mut op
                        && self.int_bits(inst.ty).is_some()
                        && *x > *y
                    {
                        std::mem::swap(x, y);
                    }
                    // HashMap compares the complete key, not just its hash.
                    // Expression numbers are disjoint from fixed instruction IDs.
                    let next = (n + expressions.len()) as u32;
                    *expressions.entry((inst.ty, op)).or_insert(next)
                };
                symbols[i] = Some(V::Inst(value));
            }
            let mut term = view.blocks[b].term.ok_or_else(|| format!("block {b}: no exit"))?;
            if let Term::CondBr(ref mut c, _, _) = term {
                if let V::Inst(i) = *c
                    && !Self::dominates(&tree.idom, definitions[i as usize], b)
                {
                    return Err(format!("block {b}: branch operand unavailable"));
                }
                *c = resolve(&symbols, *c).ok_or_else(|| format!("block {b}: undefined branch"))?;
            }
            exits.push(term);
        }
        for &b in &tree.order {
            for &id in &view.blocks[b].phis {
                let inst = &view.insts[id as usize];
                let Op::Phi(mut inputs) = inst.op.clone() else {
                    return Err(format!("block {b}, %{id}: expected phi"));
                };
                for (v, edge) in &mut inputs {
                    if let V::Inst(i) = *v {
                        let def = definitions[i as usize];
                        if def == usize::MAX || !Self::dominates(&tree.idom, def, *edge) {
                            return Err(format!("block {b}, %{id}: unavailable phi input from {edge}"));
                        }
                    }
                    *v = resolve(&symbols, *v).ok_or_else(|| format!("block {b}: undefined phi input"))?;
                }
                events[b].push((id, inst.ty, Op::Phi(inputs)));
            }
        }
        Ok(Trace { events, exits, definitions })
    }

    pub(super) fn check_placement(&self, insts: &[Inst], blocks: &[Block]) -> Result<(), String> {
        let tree = self.dominator_tree();
        if self.blocks.len() != blocks.len() || self.insts.len() != insts.len() {
            return Err("block or instruction table resized".into());
        }
        for (b, (old, new)) in blocks.iter().zip(&self.blocks).enumerate() {
            let targets = |t| match t {
                Some(Term::CondBr(_, yes, no)) => Some((yes, Some(no))),
                Some(Term::Br(to)) => Some((to, None)),
                _ => None,
            };
            if targets(old.term) != targets(new.term) {
                return Err(format!("block {b}: changed control flow"));
            }
        }
        let mut expressions = HashMap::new();
        let old = self.placement_trace(View { insts, blocks }, &tree, &mut expressions)?;
        let new = self.placement_trace(
            View { insts: &self.insts, blocks: &self.blocks }, &tree, &mut expressions,
        )?;
        for (index, &b) in tree.order.iter().enumerate() {
            if old.exits[index] != new.exits[index] {
                return Err(format!("block {b}: branch expression changed"));
            }
            if old.events[b] != new.events[b] {
                let at = old.events[b].iter().zip(&new.events[b]).take_while(|(a, b)| a == b).count();
                return Err(format!("block {b}: event {at} changed or missing"));
            }
            for &(id, _, _) in &old.events[b] {
                let Op::Call(f, args) = &insts[id as usize].op else { continue };
                let name = &self.funcs[*f as usize].name;
                // Check wave and quad calls even if the motion pass mistakenly
                // classifies a named lane read as lane-local.
                if !name.starts_with("dx.op.wave") && !name.starts_with("dx.op.quad")
                    && self.reads_own_lane(*f, args)
                {
                    continue;
                }
                let Op::Call(_, placed) = &self.insts[id as usize].op else { unreachable!() };
                for (a, z) in args.iter().zip(placed) {
                    if let (&V::Inst(a), &V::Inst(z)) = (a, z)
                        && !Self::dominates(&tree.idom, new.definitions[z as usize], old.definitions[a as usize])
                    {
                        return Err(format!("block {b}, %{id}: {name} operand moved below its old definition"));
                    }
                }
            }
        }
        Ok(())
    }
}
