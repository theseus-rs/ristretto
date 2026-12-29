//! JLS §18 generic type inference for generic method invocations, diamond `<>`, and target typing.

use crate::intern::Symbol;
use crate::types::hierarchy::{TypeHierarchy, glb_pair, is_subtype, lub, project_supertype};
use crate::types::{ClassType, Type, TypeArg};
use ahash::{AHashMap, AHashSet};
use std::sync::Arc;

/// Constraint-based generic type inference solver for a set of inference variables.
#[derive(Debug)]
pub struct InferenceContext {
    /// Declared inference variable names -> their declared upper bounds.
    declared_bounds: AHashMap<Symbol, Type>,
    /// Optional `TypeVar::owner` filter so caller type variables sharing a name with callee
    /// method type parameters are never mistaken for inference variables.
    owner_filter: Option<Symbol>,
    /// Exact equality constraints (`alpha = T`).
    eq_bounds: AHashMap<Symbol, Vec<Type>>,
    /// Lower bounds (`T <: alpha`).
    lower_bounds: AHashMap<Symbol, Vec<Type>>,
    /// Upper bounds (`alpha <: T`).
    upper_bounds: AHashMap<Symbol, Vec<Type>>,
    /// Inference variables constrained only via a wildcard upper bound in the return target
    /// (e.g. `CompletableFuture<? extends U>`), which remain open for poly-argument refinement.
    wildcard_upper_vars: AHashSet<Symbol>,
}

impl InferenceContext {
    /// Create a new inference context for the given `(name, declared_upper_bound)` variables.
    #[must_use]
    pub fn new(vars: impl IntoIterator<Item = (Symbol, Type)>) -> Self {
        let mut declared_bounds = AHashMap::new();
        for (name, bound) in vars {
            declared_bounds.insert(name, bound);
        }
        Self {
            declared_bounds,
            owner_filter: None,
            eq_bounds: AHashMap::new(),
            lower_bounds: AHashMap::new(),
            upper_bounds: AHashMap::new(),
            wildcard_upper_vars: AHashSet::new(),
        }
    }

    /// Restrict inference variables to `TypeVar`s matching `owner_tag`.
    #[must_use]
    pub const fn with_owner_filter(mut self, owner_tag: Symbol) -> Self {
        self.owner_filter = Some(owner_tag);
        self
    }

    /// Return `true` if `name` is an active inference variable.
    #[must_use]
    pub fn is_var(&self, name: Symbol) -> bool {
        self.declared_bounds.contains_key(&name)
    }

    fn is_matching_var(&self, tv: &crate::types::TypeVar) -> bool {
        tv.lower_bound.is_none()
            && self.declared_bounds.contains_key(&tv.name)
            && self.owner_filter.is_none_or(|f| tv.owner == f)
    }

    /// Return `true` if `name` has received at least one equality, lower, or upper constraint.
    #[must_use]
    pub fn is_constrained(&self, name: Symbol) -> bool {
        self.eq_bounds.contains_key(&name)
            || self.lower_bounds.contains_key(&name)
            || self.upper_bounds.contains_key(&name)
    }

    /// Return `true` if `name` is unconstrained or only bounded from above by a wildcard target
    /// type (`C<? extends B>`), so lambda/poly arguments may still refine it to a narrower subtype.
    #[must_use]
    pub fn is_open_var(&self, name: Symbol) -> bool {
        !self.is_constrained(name)
            || (self.wildcard_upper_vars.contains(&name)
                && !self.eq_bounds.contains_key(&name)
                && !self.lower_bounds.contains_key(&name))
    }

    fn push_unique(&self, map: &mut AHashMap<Symbol, Vec<Type>>, name: Symbol, ty: Type) -> bool {
        if let Type::TypeVar(tv) = &ty
            && tv.name == name
            && self.is_matching_var(tv)
        {
            return false;
        }
        let entry = map.entry(name).or_default();
        if entry.contains(&ty) {
            return false;
        }
        entry.push(ty);
        true
    }

    /// Constrain `arg_type <: param_type` (JLS §18.2.2 reduction).
    pub fn constrain_subtype<H: TypeHierarchy + ?Sized>(
        &mut self,
        h: &H,
        arg_type: &Type,
        param_type: &Type,
    ) {
        if arg_type.is_error() || param_type.is_error() || matches!(arg_type, Type::Null) {
            return;
        }
        let arg_boxed = arg_type.boxed();
        if let Type::TypeVar(ptv) = param_type
            && self.is_matching_var(ptv)
        {
            if let Type::TypeVar(atv) = &arg_boxed
                && self.is_matching_var(atv)
                && atv.name != ptv.name
            {
                let mut uppers = std::mem::take(&mut self.upper_bounds);
                self.push_unique(&mut uppers, atv.name, param_type.clone());
                self.upper_bounds = uppers;
            }
            let mut lowers = std::mem::take(&mut self.lower_bounds);
            self.push_unique(&mut lowers, ptv.name, arg_boxed);
            self.lower_bounds = lowers;
            return;
        }
        // A direct inference variable receives the entire intersection as one
        // lower bound. Only project its components for a structured formal.
        if let Type::Intersection(bounds) = &arg_boxed {
            for b in bounds.iter() {
                self.constrain_subtype(h, b, param_type);
            }
            return;
        }
        if let Type::TypeVar(atv) = &arg_boxed {
            if self.is_matching_var(atv) {
                if !param_type.is_object() {
                    let mut uppers = std::mem::take(&mut self.upper_bounds);
                    self.push_unique(&mut uppers, atv.name, param_type.boxed());
                    self.upper_bounds = uppers;
                }
                return;
            }
            // Non-inference type variable on LHS (e.g. `T extends List<String>` passed to `List<E>`):
            // reduce using its declared upper bound (JLS §18.2.3).
            if !atv.upper_bound.is_object() {
                self.constrain_subtype(h, &atv.upper_bound, param_type);
            }
            return;
        }
        match param_type {
            Type::Array(p_elem) => {
                if let Type::Array(a_elem) = &arg_boxed {
                    self.constrain_subtype(h, a_elem, p_elem);
                }
            }
            Type::Class(pc) if !pc.args.is_empty() || pc.owner.is_some() => {
                if let Type::Class(ac) = &arg_boxed {
                    let projected = project_supertype(h, ac, pc.internal_name);
                    if let Some(proj) = projected {
                        if let (Some(po), Some(ao)) = (pc.owner.as_deref(), proj.owner.as_deref()) {
                            self.constrain_subtype(
                                h,
                                &Type::Class(ao.clone()),
                                &Type::Class(po.clone()),
                            );
                        }
                        if !pc.args.is_empty() && proj.args.len() == pc.args.len() {
                            let tp_bounds = h.type_param_bounds(pc.internal_name);
                            for (idx, (a_arg, p_arg)) in
                                proj.args.iter().zip(pc.args.iter()).enumerate()
                            {
                                self.constrain_type_arg(h, a_arg, p_arg, tp_bounds.get(idx));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Constrain expected return type: `return_type <: target_type`.
    pub fn constrain_return<H: TypeHierarchy + ?Sized>(
        &mut self,
        h: &H,
        return_type: &Type,
        target_type: &Type,
    ) {
        if return_type.is_error()
            || target_type.is_error()
            || matches!(target_type, Type::Void | Type::Null)
        {
            return;
        }
        let target_boxed = target_type.boxed();
        match return_type {
            Type::TypeVar(tv) if self.is_matching_var(tv) => {
                let mut uppers = std::mem::take(&mut self.upper_bounds);
                self.push_unique(&mut uppers, tv.name, target_boxed);
                self.upper_bounds = uppers;
            }
            Type::Array(r_elem) => {
                if let Type::Array(t_elem) = &target_boxed {
                    self.constrain_return(h, r_elem, t_elem);
                }
            }
            Type::Class(rc) if !rc.args.is_empty() || rc.owner.is_some() => {
                if let Type::Class(tc) = &target_boxed {
                    let matched = if rc.internal_name == tc.internal_name {
                        Some(rc.clone())
                    } else {
                        project_supertype(h, rc, tc.internal_name)
                    };
                    if let Some(proj) = matched {
                        if let (Some(ro), Some(to)) = (proj.owner.as_deref(), tc.owner.as_deref()) {
                            self.constrain_return(
                                h,
                                &Type::Class(ro.clone()),
                                &Type::Class(to.clone()),
                            );
                        }
                        if !proj.args.is_empty() && proj.args.len() == tc.args.len() {
                            for (r_arg, t_arg) in proj.args.iter().zip(tc.args.iter()) {
                                self.constrain_type_arg_eq(h, r_arg, t_arg);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn constrain_type_arg<H: TypeHierarchy + ?Sized>(
        &mut self,
        h: &H,
        arg: &TypeArg,
        param: &TypeArg,
        declared_bound: Option<&Type>,
    ) {
        match (arg, param) {
            (TypeArg::Exact(a), TypeArg::Exact(p)) => self.constrain_eq(h, a, p),
            (TypeArg::Wildcard { upper, lower }, TypeArg::Exact(p)) => {
                // Capture conversion: `? extends U`, `? super L`, or `?` captured as fresh CAP#
                // binds inference variable `p` using its upper/declared/lower bounds.
                if let Type::TypeVar(tv) = p
                    && self.is_matching_var(tv)
                {
                    if let Some(l) = lower.as_deref() {
                        self.lower_bounds
                            .entry(tv.name)
                            .or_default()
                            .push(l.clone());
                    }
                    let bound = upper
                        .as_deref()
                        .cloned()
                        .or_else(|| declared_bound.cloned())
                        .unwrap_or_else(Type::object);
                    self.upper_bounds.entry(tv.name).or_default().push(bound);
                }
            }
            (TypeArg::Exact(a), TypeArg::Wildcard { upper: Some(u), .. }) => {
                self.constrain_subtype(h, a, u);
            }
            (TypeArg::Exact(a), TypeArg::Wildcard { lower: Some(l), .. }) => {
                // `a <: ? super L` -> `L <: a`
                self.constrain_return(h, l, a);
            }
            (
                TypeArg::Wildcard { upper, .. },
                TypeArg::Wildcard {
                    upper: Some(pu), ..
                },
            ) => {
                // The upper bound of an unbounded capture also constrains
                // ? extends T, even if other arguments suggest a narrower T.
                let bound = upper
                    .as_deref()
                    .or(declared_bound)
                    .cloned()
                    .unwrap_or_else(Type::object);
                self.constrain_subtype(h, &bound, pu);
            }
            (
                TypeArg::Wildcard {
                    lower: Some(al), ..
                },
                TypeArg::Wildcard {
                    lower: Some(pl), ..
                },
            ) => {
                self.constrain_return(h, pl, al);
            }
            _ => {}
        }
    }

    fn constrain_type_arg_eq<H: TypeHierarchy + ?Sized>(
        &mut self,
        h: &H,
        a: &TypeArg,
        b: &TypeArg,
    ) {
        match (a, b) {
            (TypeArg::Exact(ta), TypeArg::Exact(tb)) => self.constrain_eq(h, tb, ta),
            (
                TypeArg::Exact(ta),
                TypeArg::Wildcard {
                    upper: Some(ub), ..
                },
            ) => {
                if let Type::TypeVar(tv) = ta
                    && self.is_matching_var(tv)
                {
                    self.wildcard_upper_vars.insert(tv.name);
                }
                self.constrain_return(h, ta, ub);
            }
            (
                TypeArg::Exact(ta),
                TypeArg::Wildcard {
                    lower: Some(lb), ..
                },
            ) => {
                self.constrain_subtype(h, lb, ta);
            }
            (
                TypeArg::Wildcard {
                    upper: Some(ua), ..
                },
                TypeArg::Wildcard {
                    upper: Some(ub), ..
                },
            ) => {
                if let Type::TypeVar(tv) = ua.as_ref()
                    && self.is_matching_var(tv)
                {
                    self.wildcard_upper_vars.insert(tv.name);
                }
                self.constrain_return(h, ua, ub);
            }
            (
                TypeArg::Wildcard {
                    lower: Some(la), ..
                },
                TypeArg::Wildcard {
                    lower: Some(lb), ..
                },
            ) => {
                self.constrain_subtype(h, lb, la);
            }
            _ => {}
        }
    }

    pub(crate) fn constrain_eq<H: TypeHierarchy + ?Sized>(
        &mut self,
        h: &H,
        actual: &Type,
        formal: &Type,
    ) {
        if let Type::TypeVar(tv) = formal
            && self.is_matching_var(tv)
        {
            let mut eqs = std::mem::take(&mut self.eq_bounds);
            self.push_unique(&mut eqs, tv.name, actual.boxed());
            if let Type::TypeVar(atv) = actual
                && self.is_matching_var(atv)
                && atv.name != tv.name
            {
                self.push_unique(&mut eqs, atv.name, formal.boxed());
            }
            self.eq_bounds = eqs;
            return;
        }
        if let Type::TypeVar(atv) = actual
            && self.is_matching_var(atv)
        {
            let mut eqs = std::mem::take(&mut self.eq_bounds);
            self.push_unique(&mut eqs, atv.name, formal.boxed());
            self.eq_bounds = eqs;
            return;
        }
        match formal {
            Type::Array(fe) => {
                if let Type::Array(ae) = actual {
                    self.constrain_eq(h, ae, fe);
                }
            }
            Type::Class(fc) if !fc.args.is_empty() || fc.owner.is_some() => {
                if let Type::Class(ac) = actual
                    && ac.internal_name == fc.internal_name
                {
                    if let (Some(ao), Some(fo)) = (ac.owner.as_deref(), fc.owner.as_deref()) {
                        self.constrain_eq(h, &Type::Class(ao.clone()), &Type::Class(fo.clone()));
                    }
                    if !fc.args.is_empty() && ac.args.len() == fc.args.len() {
                        let tp_bounds = h.type_param_bounds(fc.internal_name);
                        for (idx, (aa, fa)) in ac.args.iter().zip(fc.args.iter()).enumerate() {
                            self.constrain_type_arg(h, aa, fa, tp_bounds.get(idx));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// JLS §18.3 fixed-point bound incorporation:
    /// - Propagates solutions through declared upper bounds referencing sibling inference variables.
    /// - `S <: α ∧ α <: T => S <: T`
    /// - `α = S ∧ α = T => S = T`
    /// - `α <: G<A> ∧ α <: G<B> => A = B`
    #[expect(
        clippy::too_many_lines,
        reason = "Runs JLS §18.3 fixed-point bound incorporation across declared, equality, lower, and upper bounds"
    )]
    pub fn incorporate_bounds<H: TypeHierarchy + ?Sized>(&mut self, h: &H) {
        for _ in 0..8 {
            let before: usize = self.eq_bounds.values().map(Vec::len).sum::<usize>()
                + self.lower_bounds.values().map(Vec::len).sum::<usize>()
                + self.upper_bounds.values().map(Vec::len).sum::<usize>();

            let mut sub_pairs: Vec<(Type, Type)> = Vec::new();
            let mut ret_pairs: Vec<(Type, Type)> = Vec::new();
            let mut eq_pairs: Vec<(Type, Type)> = Vec::new();

            for (&name, declared) in &self.declared_bounds {
                let eqs = self.eq_bounds.get(&name);
                let lowers = self.lower_bounds.get(&name);
                let uppers = self.upper_bounds.get(&name);

                // 1. Declared upper bound referencing sibling inference variables
                if !declared.is_object()
                    && !declared.is_error()
                    && self.type_contains_own_var(declared)
                {
                    let sol = if let Some(first) = eqs.and_then(|v| v.first()) {
                        Some(first.clone())
                    } else if let Some(ls) = lowers {
                        let mut acc: Option<Type> = None;
                        for l in ls {
                            if !self.type_contains_own_var(l) {
                                acc = Some(match acc {
                                    None => l.clone(),
                                    Some(prev) => lub(h, &prev, l),
                                });
                            }
                        }
                        acc
                    } else {
                        None
                    };
                    if let Some(s) = sol
                        && !s.is_error()
                        && !matches!(s, Type::Null)
                    {
                        sub_pairs.push((s, declared.clone()));
                    }
                }

                // 2. Pairwise equality bounds: `α = S ∧ α = T => S = T`
                if let Some(eq_list) = eqs
                    && eq_list.len() >= 2
                {
                    for (idx, s) in eq_list.iter().enumerate() {
                        for t in eq_list.iter().skip(idx + 1) {
                            let s_has = self.type_contains_own_var(s);
                            let t_has = self.type_contains_own_var(t);
                            if t_has && !s_has {
                                eq_pairs.push((s.clone(), t.clone()));
                            } else if s_has && !t_has {
                                eq_pairs.push((t.clone(), s.clone()));
                            } else if s_has && t_has && s != t {
                                eq_pairs.push((s.clone(), t.clone()));
                            }
                        }
                    }
                }

                // 3. Lower + Upper bounds: `S <: α ∧ α <: T => S <: T`
                if let Some(up_list) = uppers {
                    let s_iter = eqs
                        .into_iter()
                        .flatten()
                        .chain(lowers.into_iter().flatten());
                    for s in s_iter {
                        if s.is_error() || matches!(s, Type::Null) {
                            continue;
                        }
                        let s_has = self.type_contains_own_var(s);
                        for u in up_list {
                            if u.is_error() || u.is_object() {
                                continue;
                            }
                            let u_has = self.type_contains_own_var(u);
                            if u_has && !s_has {
                                sub_pairs.push((s.clone(), u.clone()));
                            } else if s_has && !u_has {
                                ret_pairs.push((s.clone(), u.clone()));
                            } else if s_has && u_has && s != u {
                                sub_pairs.push((s.clone(), u.clone()));
                            }
                        }
                    }

                    // 4. Compatible upper bounds: `α <: G<A> ∧ α <: G<B> => A = B`
                    let mut all_uppers: Vec<&Type> = up_list.iter().collect();
                    if !declared.is_object() && !declared.is_error() {
                        all_uppers.push(declared);
                    }
                    self.collect_compatible_upper_eq_pairs(&all_uppers, &mut eq_pairs);
                }
            }

            for (s, t) in sub_pairs {
                self.constrain_subtype(h, &s, &t);
            }
            for (s, t) in ret_pairs {
                self.constrain_return(h, &s, &t);
            }
            for (actual, formal) in eq_pairs {
                self.constrain_eq(h, &actual, &formal);
            }

            let after: usize = self.eq_bounds.values().map(Vec::len).sum::<usize>()
                + self.lower_bounds.values().map(Vec::len).sum::<usize>()
                + self.upper_bounds.values().map(Vec::len).sum::<usize>();
            if after == before {
                break;
            }
        }
    }

    fn collect_compatible_upper_eq_pairs(
        &self,
        all_uppers: &[&Type],
        eq_pairs: &mut Vec<(Type, Type)>,
    ) {
        for (idx, u1) in all_uppers.iter().enumerate() {
            let Type::Class(c1) = u1 else { continue };
            if (c1.args.is_empty() && c1.owner.is_none()) || c1.is_raw {
                continue;
            }
            for u2 in all_uppers.iter().skip(idx + 1) {
                let Type::Class(c2) = u2 else { continue };
                if (c2.args.is_empty() && c2.owner.is_none())
                    || c2.is_raw
                    || c1.internal_name != c2.internal_name
                {
                    continue;
                }
                let u1_has = self.type_contains_own_var(u1);
                let u2_has = self.type_contains_own_var(u2);
                if u2_has && !u1_has {
                    eq_pairs.push(((*u1).clone(), (*u2).clone()));
                } else if u1_has && !u2_has {
                    eq_pairs.push(((*u2).clone(), (*u1).clone()));
                } else if u1_has && u2_has && u1 != u2 {
                    eq_pairs.push(((*u1).clone(), (*u2).clone()));
                }
            }
        }
    }

    fn class_contains_own_var(&self, ct: &ClassType) -> bool {
        ct.args.iter().any(|arg| match arg {
            TypeArg::Exact(t) => self.type_contains_own_var(t),
            TypeArg::Wildcard { upper, lower } => {
                upper
                    .as_deref()
                    .is_some_and(|u| self.type_contains_own_var(u))
                    || lower
                        .as_deref()
                        .is_some_and(|l| self.type_contains_own_var(l))
            }
        }) || ct
            .owner
            .as_deref()
            .is_some_and(|o| self.class_contains_own_var(o))
    }

    fn type_contains_own_var(&self, ty: &Type) -> bool {
        match ty {
            Type::TypeVar(tv) => self.is_matching_var(tv),
            Type::Array(elem) => self.type_contains_own_var(elem),
            Type::Class(ct) => self.class_contains_own_var(ct),
            Type::Intersection(parts) => parts.iter().any(|p| self.type_contains_own_var(p)),
            _ => false,
        }
    }

    fn class_mentions_own_var(&self, ct: &ClassType, target: Symbol) -> bool {
        ct.args.iter().any(|arg| match arg {
            TypeArg::Exact(t) => self.type_mentions_own_var(t, target),
            TypeArg::Wildcard { upper, lower } => {
                upper
                    .as_deref()
                    .is_some_and(|u| self.type_mentions_own_var(u, target))
                    || lower
                        .as_deref()
                        .is_some_and(|l| self.type_mentions_own_var(l, target))
            }
        }) || ct
            .owner
            .as_deref()
            .is_some_and(|o| self.class_mentions_own_var(o, target))
    }

    fn type_mentions_own_var(&self, ty: &Type, target: Symbol) -> bool {
        match ty {
            Type::TypeVar(tv) => tv.name == target && self.is_matching_var(tv),
            Type::Array(elem) => self.type_mentions_own_var(elem, target),
            Type::Class(ct) => self.class_mentions_own_var(ct, target),
            Type::Intersection(parts) => {
                parts.iter().any(|p| self.type_mentions_own_var(p, target))
            }
            _ => false,
        }
    }

    /// Resolve every inference variable to a concrete [`Type`] (JLS §18.4).
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "Implements JLS §18.4 resolution across eq/lower/upper/declared bounds with proper-type preference and inter-variable substitution"
    )]
    pub fn resolve<H: TypeHierarchy + ?Sized>(&self, h: &H) -> AHashMap<Symbol, Type> {
        let mut solved = AHashMap::with_capacity(self.declared_bounds.len());
        let mut from_declared = Vec::new();
        for (&name, declared) in &self.declared_bounds {
            // Prefer proper types (without own inference variables) when picking initial bounds,
            // falling back to non-proper bounds so inter-variable substitution can resolve them.
            if let Some(eqs) = self.eq_bounds.get(&name)
                && let Some(chosen) = eqs
                    .iter()
                    .find(|t| !self.type_contains_own_var(t))
                    .or_else(|| eqs.first())
            {
                solved.insert(name, chosen.clone());
                continue;
            }
            if let Some(lowers) = self.lower_bounds.get(&name) {
                let mut acc: Option<Type> = None;
                for l in lowers.iter().filter(|t| !self.type_contains_own_var(t)) {
                    acc = Some(match acc {
                        None => l.clone(),
                        Some(prev) => lub(h, &prev, l),
                    });
                }
                if acc.is_none() {
                    for l in lowers {
                        acc = Some(match acc {
                            None => l.clone(),
                            Some(prev) => lub(h, &prev, l),
                        });
                    }
                }
                if let Some(ty) = acc {
                    solved.insert(name, ty);
                    continue;
                }
            }
            if let Some(uppers) = self.upper_bounds.get(&name)
                && !uppers.is_empty()
            {
                let mut proper = uppers.iter().filter(|u| !self.type_contains_own_var(u));
                let best = if let Some(first) = proper.next() {
                    let mut b = first.clone();
                    for u in proper {
                        b = glb_pair(h, &b, u);
                    }
                    b
                } else if let Some(first) = uppers.first() {
                    first.clone()
                } else {
                    declared.clone()
                };
                // JLS §18.4: glb(upper_bounds, declared_bound) — retain a narrower declared bound
                // and combine cast-compatible unrelated bounds (e.g. interfaces `A` and `B`) via GLB.
                if !declared.is_object() && !declared.is_error() {
                    if self.type_contains_own_var(declared) {
                        if is_subtype(h, declared, &best) && !is_subtype(h, &best, declared) {
                            solved.insert(name, declared.clone());
                            from_declared.push(name);
                        } else {
                            solved.insert(name, best);
                        }
                    } else if is_subtype(h, &best, declared) {
                        solved.insert(name, best);
                    } else if is_subtype(h, declared, &best) {
                        solved.insert(name, declared.clone());
                        from_declared.push(name);
                    } else if crate::types::hierarchy::is_castable(h, &best, declared) {
                        solved.insert(name, glb_pair(h, &best, declared));
                    } else {
                        solved.insert(name, best);
                    }
                } else {
                    solved.insert(name, best);
                }
                continue;
            }
            // Fall back to declared upper bound (may reference other callee inference variables).
            solved.insert(name, declared.clone());
            from_declared.push(name);
        }
        // Resolve inter-variable references across all bounds (respecting `owner_filter` when set
        // so caller TypeVars that happen to share a name are never overwritten, and excluding self
        // / cyclic mappings to prevent recursive blowup).
        for _ in 0..4 {
            let needs_subst: Vec<Symbol> = solved
                .iter()
                .filter_map(|(&name, ty)| {
                    (from_declared.contains(&name) || self.type_contains_own_var(ty))
                        .then_some(name)
                })
                .collect();
            if needs_subst.is_empty() {
                break;
            }
            let snapshot = solved.clone();
            let mut changed = false;
            for name in needs_subst {
                let filtered_snapshot: AHashMap<Symbol, Type> = snapshot
                    .iter()
                    .filter(|&(&k, v)| k != name && !self.type_mentions_own_var(v, name))
                    .map(|(&k, v)| (k, v.clone()))
                    .collect();
                if filtered_snapshot.is_empty() {
                    continue;
                }
                if let Some(ty) = solved.get_mut(&name) {
                    let sub = if let Some(filter) = self.owner_filter {
                        ty.substitute_filtered(&filtered_snapshot, Some(filter))
                    } else {
                        ty.substitute(&filtered_snapshot)
                    };
                    if sub != *ty {
                        *ty = sub;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        for name in from_declared {
            if let Some(ty) = solved.get_mut(&name)
                && self.type_contains_own_var(ty)
            {
                *ty = ty.erasure();
            }
        }
        solved
    }

    /// Return `true` if any solved inference variable violates an equality bound or has
    /// incompatible lower/upper/declared bounds against its resolved type (JLS §18.4).
    #[must_use]
    pub fn has_conflicting_bounds<H: TypeHierarchy + ?Sized>(
        &self,
        h: &H,
        solved: &AHashMap<Symbol, Type>,
    ) -> bool {
        let subst_if_own = |ty: &Type| -> Type {
            if let Some(filter) = self.owner_filter {
                ty.substitute_filtered(solved, Some(filter))
            } else {
                ty.clone()
            }
        };
        for (&name, sol) in solved {
            if sol.is_error() {
                continue;
            }
            if let Some(eqs) = self.eq_bounds.get(&name) {
                for eq in eqs {
                    let eq_resolved = subst_if_own(eq);
                    if eq_resolved.is_error() || self.type_contains_own_var(&eq_resolved) {
                        continue;
                    }
                    if sol != &eq_resolved {
                        return true;
                    }
                }
            }
            if let Some(uppers) = self.upper_bounds.get(&name) {
                for u in uppers {
                    let u_resolved = subst_if_own(u);
                    if u_resolved.is_error()
                        || u_resolved.is_object()
                        || self.type_contains_own_var(&u_resolved)
                    {
                        continue;
                    }
                    if !crate::types::hierarchy::is_subtype_unchecked(h, sol, &u_resolved) {
                        return true;
                    }
                }
            }
            if let Some(declared) = self.declared_bounds.get(&name) {
                let d_resolved = if let Some(filter) = self.owner_filter {
                    declared.substitute_filtered(solved, Some(filter))
                } else {
                    declared.substitute(solved)
                };
                if !d_resolved.is_error()
                    && !d_resolved.is_object()
                    && !self.type_contains_own_var(&d_resolved)
                    && !crate::types::hierarchy::is_subtype_unchecked(h, sol, &d_resolved)
                {
                    return true;
                }
            }
        }
        false
    }
}

/// Infer diamond `<>` class type arguments given constructor formal/actual arguments and optional target type.
#[must_use]
pub fn infer_diamond_type_args<H: TypeHierarchy + ?Sized>(
    h: &H,
    class_internal_name: Symbol,
    class_type_params: &[(Symbol, Type)],
    ctor_formal_params: &[Type],
    ctor_arg_types: &[Type],
    target_type: Option<&Type>,
) -> Vec<TypeArg> {
    let mut ctx = InferenceContext::new(class_type_params.iter().cloned());
    for (formal, actual) in ctor_formal_params.iter().zip(ctor_arg_types.iter()) {
        ctx.constrain_subtype(h, actual, formal);
    }
    if let Some(target) = target_type {
        let self_ty = Type::Class(ClassType::parameterized(
            class_internal_name,
            class_type_params
                .iter()
                .map(|(name, bound)| {
                    TypeArg::Exact(Type::TypeVar(crate::types::TypeVar {
                        name: *name,
                        owner: class_internal_name,
                        lower_bound: None,
                        upper_bound: Arc::new(bound.clone()),
                        capture_id: 0,
                    }))
                })
                .collect::<Vec<_>>(),
        ));
        ctx.constrain_return(h, &self_ty, target);
    }
    ctx.incorporate_bounds(h);
    let solved = ctx.resolve(h);
    class_type_params
        .iter()
        .map(|(name, bound)| {
            TypeArg::Exact(solved.get(name).cloned().unwrap_or_else(|| bound.erasure()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TypeVar;
    use smallvec::SmallVec;

    struct SimpleHierarchy;

    impl TypeHierarchy for SimpleHierarchy {
        fn super_class_name(&self, internal_name: Symbol) -> Option<Symbol> {
            match internal_name.as_str() {
                "java/lang/Integer" | "java/lang/Double" => {
                    Some(Symbol::intern("java/lang/Number"))
                }
                "java/lang/Number" | "java/lang/String" | "java/lang/Exception" => {
                    Some(Symbol::OBJECT)
                }
                "java/lang/RuntimeException" => Some(Symbol::intern("java/lang/Exception")),
                _ => None,
            }
        }
        fn interface_names(&self, _internal_name: Symbol) -> SmallVec<Symbol, 4> {
            SmallVec::new()
        }
        fn type_param_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
            if internal_name.as_str() == "java/util/List" {
                SmallVec::from([Symbol::intern("E")])
            } else {
                SmallVec::new()
            }
        }
        fn is_interface(&self, internal_name: Symbol) -> bool {
            internal_name.as_str() == "java/util/List"
        }
        fn is_final(&self, internal_name: Symbol) -> bool {
            matches!(
                internal_name.as_str(),
                "java/lang/String" | "java/lang/Integer"
            )
        }
    }

    #[test]
    fn test_inference_incorporation_and_resolution_paths() {
        let h = SimpleHierarchy;
        let a = Symbol::intern("A");
        let b = Symbol::intern("B");
        let c = Symbol::intern("C");
        let list_sym = Symbol::intern("java/util/List");
        let num = Type::class("java/lang/Number");
        let int_c = Type::class("java/lang/Integer");
        let dbl_c = Type::class("java/lang/Double");
        let exc = Type::class("java/lang/Exception");
        let rt_exc = Type::class("java/lang/RuntimeException");
        let tv_a = Type::TypeVar(TypeVar {
            name: a,
            owner: Symbol::EMPTY,
            upper_bound: Arc::new(Type::object()),
            lower_bound: None,
            capture_id: 0,
        });
        let tv_b = Type::TypeVar(TypeVar {
            name: b,
            owner: Symbol::EMPTY,
            upper_bound: Arc::new(Type::object()),
            lower_bound: None,
            capture_id: 0,
        });
        let list_a = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(tv_a.clone())],
        ));
        let list_b = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(tv_b.clone())],
        ));
        let list_int = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(int_c.clone())],
        ));
        let list_wild_b = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: Some(Arc::new(tv_b.clone())),
                lower: Some(Arc::new(tv_a.clone())),
            }],
        ));

        // 1. Pairwise equality bounds + lower/upper incorporation + compatible upper bounds
        let mut ctx = InferenceContext::new([
            (a, Type::object()),
            (b, Type::object()),
            (c, rt_exc.clone()),
        ]);
        ctx.constrain_eq(&h, &list_int, &tv_a);
        ctx.constrain_eq(&h, &list_b, &tv_a);
        ctx.constrain_subtype(&h, &int_c, &tv_b);
        ctx.constrain_subtype(&h, &dbl_c, &tv_b);
        ctx.constrain_return(&h, &tv_b, &list_wild_b);
        ctx.constrain_return(&h, &tv_a, &list_int);
        ctx.constrain_return(&h, &tv_a, &list_b);
        ctx.constrain_return(
            &h,
            &Type::TypeVar(TypeVar {
                name: c,
                owner: Symbol::EMPTY,
                upper_bound: Arc::new(rt_exc.clone()),
                lower_bound: None,
                capture_id: 0,
            }),
            &exc,
        );
        ctx.constrain_return(
            &h,
            &Type::TypeVar(TypeVar {
                name: c,
                owner: Symbol::EMPTY,
                upper_bound: Arc::new(rt_exc.clone()),
                lower_bound: None,
                capture_id: 0,
            }),
            &Type::object(),
        );
        ctx.incorporate_bounds(&h);
        let solved = ctx.resolve(&h);
        assert_eq!(solved.get(&b), Some(&int_c));
        assert_eq!(solved.get(&c), Some(&rt_exc));
        assert!(ctx.type_contains_own_var(&Type::Intersection(Arc::from([num.clone(), tv_a]))));
        assert!(!ctx.type_contains_own_var(&Type::Primitive(crate::ast::PrimitiveKind::Int)));

        // 2. Diamond inference with target return type
        let args = infer_diamond_type_args(
            &h,
            list_sym,
            &[(Symbol::intern("E"), Type::object())],
            &[],
            &[],
            Some(&list_int),
        );
        assert_eq!(args, vec![TypeArg::Exact(int_c)]);
        let _ = (list_a, num);
    }

    struct OwnerIfaceHierarchy;
    impl TypeHierarchy for OwnerIfaceHierarchy {
        fn super_class_name(&self, internal_name: Symbol) -> Option<Symbol> {
            match internal_name.as_str() {
                "java/lang/Integer" => Some(Symbol::intern("java/lang/Number")),
                "java/lang/Number" | "java/lang/String" | "Outer" | "Outer$Inner" => {
                    Some(Symbol::OBJECT)
                }
                _ => None,
            }
        }
        fn interface_names(&self, _: Symbol) -> SmallVec<Symbol, 4> {
            SmallVec::new()
        }
        fn type_param_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
            if internal_name.as_str() == "Outer" {
                SmallVec::from([Symbol::intern("X")])
            } else {
                SmallVec::new()
            }
        }
        fn is_interface(&self, internal_name: Symbol) -> bool {
            matches!(internal_name.as_str(), "IfaceA" | "IfaceB")
        }
        fn is_final(&self, internal_name: Symbol) -> bool {
            matches!(
                internal_name.as_str(),
                "java/lang/String" | "java/lang/Integer"
            )
        }
    }

    #[test]
    fn test_h17_inference_proper_bounds_glb_and_declared() {
        let h = OwnerIfaceHierarchy;
        let a = Symbol::intern("A");
        let b = Symbol::intern("B");
        let t = Symbol::intern("T");
        let str_c = Type::class("java/lang/String");
        let num_c = Type::class("java/lang/Number");
        let iface_a = Type::class("IfaceA");
        let iface_b = Type::class("IfaceB");

        // 1. Proper-type preference + inter-variable substitution with owner_filter == None.
        let tv_a = Type::TypeVar(TypeVar {
            name: a,
            owner: Symbol::EMPTY,
            upper_bound: Arc::new(Type::object()),
            lower_bound: None,
            capture_id: 0,
        });
        let tv_b = Type::TypeVar(TypeVar {
            name: b,
            owner: Symbol::EMPTY,
            upper_bound: Arc::new(Type::object()),
            lower_bound: None,
            capture_id: 0,
        });
        let mut ctx1 = InferenceContext::new([(a, Type::object()), (b, Type::object())]);
        ctx1.constrain_eq(&h, &tv_b, &tv_a);
        ctx1.constrain_eq(&h, &str_c, &tv_a);
        ctx1.incorporate_bounds(&h);
        let solved1 = ctx1.resolve(&h);
        assert_eq!(solved1.get(&a), Some(&str_c));
        assert_eq!(solved1.get(&b), Some(&str_c));

        // 2. Unrelated cast-compatible interfaces combine via glb_pair instead of dropping declared.
        let tv_t = Type::TypeVar(TypeVar {
            name: t,
            owner: Symbol::EMPTY,
            upper_bound: Arc::new(iface_a.clone()),
            lower_bound: None,
            capture_id: 0,
        });
        let mut ctx2 = InferenceContext::new([(t, iface_a.clone())]);
        ctx2.constrain_return(&h, &tv_t, &iface_b);
        let solved2 = ctx2.resolve(&h);
        let resolved_t = solved2.get(&t);
        assert!(resolved_t.is_some());
        if let Some(rt) = resolved_t {
            assert!(is_subtype(&h, rt, &iface_a));
            assert!(is_subtype(&h, rt, &iface_b));
        }

        // 3. has_conflicting_bounds checks declared_bounds.
        let mut ctx3 = InferenceContext::new([(t, num_c)]);
        ctx3.constrain_subtype(&h, &str_c, &tv_t);
        let solved3 = ctx3.resolve(&h);
        assert!(ctx3.has_conflicting_bounds(&h, &solved3));
    }

    #[test]
    fn test_h17_inference_owner_constraints() {
        let h = OwnerIfaceHierarchy;
        let a = Symbol::intern("A");
        let str_c = Type::class("java/lang/String");
        let tv_a = Type::TypeVar(TypeVar {
            name: a,
            owner: Symbol::EMPTY,
            upper_bound: Arc::new(Type::object()),
            lower_bound: None,
            capture_id: 0,
        });
        let outer_sym = Symbol::intern("Outer");
        let inner_sym = Symbol::intern("Outer$Inner");
        let inner_with_var = Type::Class(ClassType {
            internal_name: inner_sym,
            args: crate::types::TypeArgs::default(),
            is_raw: false,
            owner: Some(Arc::new(ClassType::parameterized(
                outer_sym,
                vec![TypeArg::Exact(tv_a)],
            ))),
        });
        let inner_with_str = Type::Class(ClassType {
            internal_name: inner_sym,
            args: crate::types::TypeArgs::default(),
            is_raw: false,
            owner: Some(Arc::new(ClassType::parameterized(
                outer_sym,
                vec![TypeArg::Exact(str_c.clone())],
            ))),
        });
        let mut ctx4 = InferenceContext::new([(a, Type::object())]);
        ctx4.constrain_subtype(&h, &inner_with_str, &inner_with_var);
        assert_eq!(ctx4.resolve(&h).get(&a), Some(&str_c));

        let mut ctx5 = InferenceContext::new([(a, Type::object())]);
        ctx5.constrain_return(&h, &inner_with_var, &inner_with_str);
        assert_eq!(ctx5.resolve(&h).get(&a), Some(&str_c));

        let mut ctx6 = InferenceContext::new([(a, Type::object())]);
        ctx6.constrain_eq(&h, &inner_with_str, &inner_with_var);
        assert_eq!(ctx6.resolve(&h).get(&a), Some(&str_c));
    }

    #[test]
    fn test_has_conflicting_bounds_paths() {
        let h = SimpleHierarchy;
        let t = Symbol::intern("T");
        let u = Symbol::intern("U");
        let owner = Symbol::intern("pkg/M");
        let int_c = Type::class("java/lang/Integer");
        let str_c = Type::string();
        let num_c = Type::class("java/lang/Number");

        let tv_t = Type::TypeVar(TypeVar {
            name: t,
            owner,
            upper_bound: Arc::new(num_c.clone()),
            lower_bound: None,
            capture_id: 0,
        });
        let mut ctx = InferenceContext::new([(t, num_c.clone()), (u, Type::object())])
            .with_owner_filter(owner);
        ctx.constrain_eq(&h, &str_c, &tv_t);
        ctx.constrain_subtype(&h, &tv_t, &num_c);
        // Conflicting equality bound (`Integer` solved vs `String` eq bound).
        assert!(ctx.has_conflicting_bounds(&h, &AHashMap::from([(t, int_c.clone())])));
        // Conflicting upper bound (`String` is not a subtype of `Number`).
        assert!(ctx.has_conflicting_bounds(&h, &AHashMap::from([(t, str_c.clone())])));
        // `Type::Error` solution is skipped without conflict.
        assert!(!ctx.has_conflicting_bounds(&h, &AHashMap::from([(t, Type::Error)])));

        // Non-filtered context with satisfied equality and upper bounds.
        let tv_plain = Type::TypeVar(TypeVar {
            name: t,
            owner: Symbol::EMPTY,
            upper_bound: Arc::new(Type::object()),
            lower_bound: None,
            capture_id: 0,
        });
        let mut ok_ctx = InferenceContext::new([(t, num_c.clone()), (u, Type::object())]);
        ok_ctx.constrain_eq(&h, &int_c, &tv_plain);
        ok_ctx.constrain_subtype(&h, &tv_plain, &num_c);
        assert!(!ok_ctx.has_conflicting_bounds(&h, &AHashMap::from([(t, int_c), (u, str_c)])));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises inference constraint and incorporation paths in one unit test"
    )]
    fn test_inference_deep_bounds_intersections_wildcards_and_incorporation() {
        let h = OwnerIfaceHierarchy;
        let t = Symbol::intern("T");
        let u = Symbol::intern("U");
        let list_sym = Symbol::intern("java/util/List");
        let int_c = Type::class("java/lang/Integer");
        let num_c = Type::class("java/lang/Number");
        let str_c = Type::string();
        let iface_a = Type::class("IfaceA");
        let iface_b = Type::class("IfaceB");

        let tv_t = Type::TypeVar(TypeVar {
            name: t,
            owner: Symbol::EMPTY,
            upper_bound: Arc::new(Type::object()),
            lower_bound: None,
            capture_id: 0,
        });
        let tv_u = Type::TypeVar(TypeVar {
            name: u,
            owner: Symbol::EMPTY,
            upper_bound: Arc::new(Type::object()),
            lower_bound: None,
            capture_id: 0,
        });
        let foreign_tv = Type::TypeVar(TypeVar {
            name: Symbol::intern("F"),
            owner: Symbol::intern("Other"),
            upper_bound: Arc::new(num_c.clone()),
            lower_bound: None,
            capture_id: 0,
        });

        let mut ctx = InferenceContext::new([(t, Type::object()), (u, Type::object())]);
        // TypeVar <: TypeVar (distinct matching vars), Intersection arg, foreign TypeVar with upper bound
        ctx.constrain_subtype(&h, &tv_t, &tv_u);
        ctx.constrain_subtype(
            &h,
            &Type::Intersection(Arc::from([int_c.clone(), iface_a.clone()])),
            &tv_t,
        );
        ctx.constrain_subtype(&h, &foreign_tv, &tv_u);
        // Array return constraint & array equality constraint
        ctx.constrain_return(
            &h,
            &Type::Array(Arc::new(tv_t.clone())),
            &Type::Array(Arc::new(num_c.clone())),
        );
        ctx.constrain_eq(
            &h,
            &Type::Array(Arc::new(tv_u.clone())),
            &Type::Array(Arc::new(num_c.clone())),
        );
        // Wildcard extends / super constraints
        let w_ext_t = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: Some(Arc::new(tv_t.clone())),
                lower: None,
            }],
        ));
        let w_ext_num = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: Some(Arc::new(num_c)),
                lower: None,
            }],
        ));
        let w_sup_u = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(tv_u.clone())),
            }],
        ));
        let w_sup_int = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(int_c)),
            }],
        ));
        ctx.constrain_return(&h, &w_ext_t, &w_ext_num);
        ctx.constrain_return(&h, &w_sup_u, &w_sup_int);
        ctx.incorporate_bounds(&h);
        let solved = ctx.resolve(&h);
        assert!(solved.contains_key(&t));
        assert!(solved.contains_key(&u));

        // Multiple upper bounds incorporating (u1_has && !u2_has, u1_has && u2_has),
        // non-proper lowers fallback, self-referential declared bound
        let mut ctx2 = InferenceContext::new([(t, tv_u.clone()), (u, iface_a)]);
        ctx2.constrain_subtype(&h, &tv_t, &tv_u);
        ctx2.constrain_subtype(&h, &tv_t, &iface_b);
        ctx2.constrain_subtype(&h, &tv_u, &tv_t);
        ctx2.constrain_eq(&h, &tv_t, &Type::Array(Arc::new(tv_u.clone())));
        ctx2.incorporate_bounds(&h);
        let solved2 = ctx2.resolve(&h);
        assert!(solved2.contains_key(&t));

        // infer_diamond_type_args with target
        let diamond = infer_diamond_type_args(
            &h,
            list_sym,
            &[(t, Type::object())],
            &[tv_t],
            &[str_c],
            Some(&w_ext_num),
        );
        assert_eq!(diamond.len(), 1);

        // Exercise SimpleHierarchy methods
        let sh = SimpleHierarchy;
        assert!(sh.is_interface(list_sym));
        assert!(sh.is_final(Symbol::STRING));
        assert!(sh.type_param_names(Symbol::OBJECT).is_empty());
        assert_eq!(
            h.super_class_name(Symbol::intern("java/lang/Integer")),
            Some(Symbol::intern("java/lang/Number"))
        );
    }
}
