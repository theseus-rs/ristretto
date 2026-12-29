//! Subtyping, assignability, casting, numeric promotions, least upper bound (LUB),
//! and generic supertype projection (JLS §4.10, §5.2, §5.5, §5.6).

use crate::ast::PrimitiveKind;
use crate::intern::Symbol;
use crate::types::{ClassType, Type, TypeArg};
use ahash::{AHashMap, AHashSet};
use smallvec::SmallVec;
use std::sync::Arc;

/// Resolve the enhanced-for element before applying assignment conversion (JLS §14.14.2).
pub(crate) fn iterable_element<H: TypeHierarchy + ?Sized>(
    table: &H,
    iter_ty: &Type,
) -> Option<Type> {
    match iter_ty {
        Type::Error => Some(Type::Error),
        Type::Array(elem) => Some((**elem).clone()),
        Type::Class(ct) => project_supertype(table, ct, Symbol::ITERABLE).map(|proj| {
            proj.args
                .first()
                .map_or_else(Type::object, TypeArg::upper_bound)
        }),
        Type::TypeVar(tv) => iterable_element(table, &tv.upper_bound),
        Type::Intersection(bounds) => bounds.iter().find_map(|b| iterable_element(table, b)),
        _ => None,
    }
}

/// Abstract view of the class/interface hierarchy used by type relations and `StackMapTable` generation.
pub trait TypeHierarchy {
    /// Direct superclass internal name (`None` for `java/lang/Object` or unknown).
    fn super_class_name(&self, internal_name: Symbol) -> Option<Symbol>;

    /// Direct superinterface internal names.
    fn interface_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4>;

    /// Declared type parameter names of `internal_name`.
    fn type_param_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4>;

    /// Return `true` if `internal_name` declares at least one type parameter.
    fn has_type_params(&self, internal_name: Symbol) -> bool {
        !self.type_param_names(internal_name).is_empty()
    }

    /// Declared upper bounds of the type parameters of `internal_name` (in declaration order).
    fn type_param_bounds(&self, internal_name: Symbol) -> SmallVec<Type, 4> {
        self.type_param_names(internal_name)
            .into_iter()
            .map(|_| Type::object())
            .collect()
    }

    /// Direct superclass as a generic [`Type`] (in terms of `internal_name`'s type parameters).
    fn super_class_type(&self, internal_name: Symbol) -> Option<Type> {
        self.super_class_name(internal_name).map(Type::class_sym)
    }

    /// Direct superinterfaces as generic [`Type`]s (in terms of `internal_name`'s type parameters).
    fn interface_types(&self, internal_name: Symbol) -> SmallVec<Type, 4> {
        self.interface_names(internal_name)
            .into_iter()
            .map(Type::class_sym)
            .collect()
    }

    /// Return `true` if `internal_name` is an interface.
    fn is_interface(&self, internal_name: Symbol) -> bool;

    /// Return `true` if `internal_name` is `final`.
    fn is_final(&self, internal_name: Symbol) -> bool;

    /// Direct permitted subclass/subinterface internal names for a `sealed` type (empty if not sealed).
    fn permitted_subclasses(&self, _internal_name: Symbol) -> SmallVec<Symbol, 4> {
        SmallVec::new()
    }

    /// Optional `O(1)` cached erased subtype query (`sub <: sup`, where `sub != sup`,
    /// `sup != java/lang/Object`, and `sub` is not an array descriptor).
    ///
    /// Returns `Some(is_subtype)` when answered from cache, or `None` to fall back to traversal.
    fn cached_is_erased_subtype(&self, _sub: Symbol, _sup: Symbol) -> Option<bool> {
        None
    }
}

/// JLS §5.1.2 primitive widening conversion (`from` -> `to`).
#[must_use]
pub const fn is_primitive_widening(from: PrimitiveKind, to: PrimitiveKind) -> bool {
    use PrimitiveKind::{Byte, Char, Double, Float, Int, Long, Short};
    if matches!(
        (from, to),
        (Byte, Short | Int | Long | Float | Double)
            | (Short | Char, Int | Long | Float | Double)
            | (Int, Long | Float | Double)
            | (Long, Float | Double)
            | (Float, Double)
    ) {
        return true;
    }
    matches!(
        (from, to),
        (PrimitiveKind::Boolean, PrimitiveKind::Boolean)
            | (Byte, Byte)
            | (Short, Short)
            | (Char, Char)
            | (Int, Int)
            | (Long, Long)
            | (Float, Float)
            | (Double, Double)
    )
}

/// JLS §5.6.1 unary numeric promotion.
#[must_use]
pub const fn unary_numeric_promotion(kind: PrimitiveKind) -> PrimitiveKind {
    match kind {
        PrimitiveKind::Byte | PrimitiveKind::Short | PrimitiveKind::Char => PrimitiveKind::Int,
        other => other,
    }
}

/// JLS §5.6.2 binary numeric promotion.
#[must_use]
pub const fn binary_numeric_promotion(a: PrimitiveKind, b: PrimitiveKind) -> PrimitiveKind {
    use PrimitiveKind::{Double, Float, Int, Long};
    if matches!(a, Double) || matches!(b, Double) {
        Double
    } else if matches!(a, Float) || matches!(b, Float) {
        Float
    } else if matches!(a, Long) || matches!(b, Long) {
        Long
    } else {
        Int
    }
}

/// Return `true` if `sub` is a raw/erased subtype of `sup` (ignoring generic type arguments).
#[must_use]
pub fn is_erased_subtype<H: TypeHierarchy + ?Sized>(h: &H, sub: Symbol, sup: Symbol) -> bool {
    if sub == sup || sup == Symbol::OBJECT {
        return true;
    }
    // Array supertypes: `Object`, `Cloneable`, `Serializable`
    let sub_str = sub.as_str();
    if sub_str.starts_with('[') {
        if sup == Symbol::OBJECT || sup == Symbol::CLONEABLE || sup == Symbol::SERIALIZABLE {
            return true;
        }
        if let (Some(sub_elem), Some(sup_elem)) =
            (sub_str.strip_prefix('['), sup.as_str().strip_prefix('['))
        {
            let child_ty = Type::from_descriptor(sub_elem);
            let parent_ty = Type::from_descriptor(sup_elem);
            return if child_ty.is_primitive() || parent_ty.is_primitive() {
                child_ty == parent_ty
            } else {
                is_erased_subtype(h, child_ty.internal_symbol(), parent_ty.internal_symbol())
            };
        }
        return false;
    }

    if let Some(cached) = h.cached_is_erased_subtype(sub, sup) {
        return cached;
    }

    let mut stack: SmallVec<Symbol, 16> = SmallVec::new();
    stack.push(sub);
    let mut visited: AHashSet<Symbol> = AHashSet::new();
    while let Some(cur) = stack.pop() {
        if !visited.insert(cur) {
            continue;
        }
        if cur == sup {
            return true;
        }
        if let Some(sc) = h.super_class_name(cur) {
            if sc == sup {
                return true;
            }
            stack.push(sc);
        }
        for iface in h.interface_names(cur) {
            if iface == sup {
                return true;
            }
            stack.push(iface);
        }
    }
    false
}

/// JLS §5.1.10 capture conversion for a parameterized class type.
///
/// Replaces top-level wildcard type arguments of `ct` with fresh capture
/// [`TypeVar`](crate::types::TypeVar)s whose upper bounds are the GLB of the wildcard upper
/// bound and the substituted declared type-parameter bound, with fresh lower-bound identity.
#[must_use]
pub fn capture_conversion<H: TypeHierarchy + ?Sized>(h: &H, ct: &ClassType) -> ClassType {
    if ct.is_raw
        || ct.args.is_empty()
        || !ct
            .args
            .iter()
            .any(|a| matches!(a, TypeArg::Wildcard { .. }))
    {
        return ct.clone();
    }
    let params = h.type_param_names(ct.internal_name);
    if params.is_empty() {
        return ct.clone();
    }
    let declared_bounds = h.type_param_bounds(ct.internal_name);
    let mut cap_types: Vec<Type> = Vec::with_capacity(ct.args.len());
    let mut subst = if let Some(owner) = &ct.owner {
        build_type_param_subst(h, owner)
    } else {
        AHashMap::with_capacity(params.len())
    };
    // Pass 1: allocate fresh capture identity for every wildcard argument.
    for (idx, (p, arg)) in params.iter().zip(ct.args.iter()).enumerate() {
        let cap_ty = match arg {
            TypeArg::Exact(t) => t.clone(),
            TypeArg::Wildcard { upper, lower } => {
                let init_upper = upper
                    .as_deref()
                    .cloned()
                    .or_else(|| declared_bounds.get(idx).cloned())
                    .unwrap_or_else(Type::object);
                let lb = Arc::new(lower.as_deref().cloned().unwrap_or(Type::Null));
                Type::TypeVar(crate::types::TypeVar {
                    name: *p,
                    owner: ct.internal_name,
                    upper_bound: Arc::new(init_upper),
                    lower_bound: Some(lb),
                    capture_id: crate::types::TypeVar::next_capture_id(),
                })
            }
        };
        subst.insert(*p, cap_ty.clone());
        cap_types.push(cap_ty);
    }
    // Pass 2: refine each capture variable's upper bound with GLB(wildcard_upper, declared_bound[S]).
    let mut final_args: Vec<TypeArg> = Vec::with_capacity(ct.args.len());
    for (idx, (arg, cap_ty)) in ct.args.iter().zip(cap_types).enumerate() {
        match (arg, cap_ty) {
            (TypeArg::Wildcard { upper, .. }, Type::TypeVar(mut tv)) => {
                let decl_b = declared_bounds
                    .get(idx)
                    .map_or_else(Type::object, |b| b.substitute(&subst));
                let refined_upper = match upper.as_deref() {
                    Some(u) => glb_pair(h, u, &decl_b),
                    None => decl_b,
                };
                tv.upper_bound = Arc::new(refined_upper);
                final_args.push(TypeArg::Exact(Type::TypeVar(tv)));
            }
            (_, other) => final_args.push(TypeArg::Exact(other)),
        }
    }
    ClassType {
        internal_name: ct.internal_name,
        args: final_args.into(),
        is_raw: false,
        owner: ct.owner.clone(),
    }
}

/// Compute the greatest lower bound of two upper-bound types (used by JLS §5.1.10 capture and
/// JLS §18.4 inference resolution). Concrete class bounds are placed before interfaces.
#[must_use]
pub fn glb_pair<H: TypeHierarchy + ?Sized>(h: &H, a: &Type, b: &Type) -> Type {
    if a == b || b.is_object() || b.is_error() {
        return a.clone();
    }
    if a.is_object() || a.is_error() {
        return b.clone();
    }
    if is_subtype(h, a, b) {
        return a.clone();
    }
    if is_subtype(h, b, a) {
        return b.clone();
    }
    let mut parts: Vec<Type> = Vec::new();
    let mut push_flat = |ty: &Type| match ty {
        Type::Intersection(bs) => parts.extend(bs.iter().cloned()),
        other => parts.push(other.clone()),
    };
    push_flat(a);
    push_flat(b);
    let mut minimal: Vec<Type> = Vec::with_capacity(parts.len());
    for cand in &parts {
        if cand.is_object() || cand.is_error() {
            continue;
        }
        if minimal.iter().any(|existing| is_subtype(h, existing, cand)) {
            continue;
        }
        minimal.retain(|existing| !is_subtype(h, cand, existing));
        minimal.push(cand.clone());
    }
    if minimal.is_empty() {
        return Type::object();
    }
    if minimal.len() == 1 {
        return minimal.into_iter().next().unwrap_or_else(Type::object);
    }
    minimal.sort_by_key(|t| {
        let is_iface = match t {
            Type::Class(c) => h.is_interface(c.internal_name),
            _ => false,
        };
        i32::from(is_iface)
    });
    Type::Intersection(Arc::from(minimal))
}

/// JLS §4.10.5 / §14.4.1 upward projection for `var` local variables.
///
/// Replaces top-level capture variables with their upper bounds and nested capture type arguments
/// with wildcards so capture variables never leak out of an expression scope.
#[must_use]
pub fn upward_project_captures(ty: &Type) -> Type {
    // Project a capture whose declared bound refers back to itself
    // (e.g. A extends Attribute<A>) to ? instead of expanding it repeatedly.
    fn recursive_capture(tv: &crate::types::TypeVar) -> bool {
        matches!(tv.upper_bound.as_ref(), Type::Class(upper)
            if upper.args.iter().any(|a| matches!(a, TypeArg::Exact(Type::TypeVar(v)) if v == tv)))
    }

    match ty {
        Type::TypeVar(tv) if tv.lower_bound.is_some() => upward_project_captures(&tv.upper_bound),
        Type::Array(elem) => Type::Array(Arc::new(upward_project_captures(elem))),
        Type::Intersection(parts) => Type::Intersection(
            parts
                .iter()
                .map(upward_project_captures)
                .collect::<Vec<_>>()
                .into(),
        ),
        Type::Class(ct) => {
            if ct.args.is_empty() && ct.owner.is_none() {
                return ty.clone();
            }
            let new_args: Vec<TypeArg> = ct
                .args
                .iter()
                .map(|arg| match arg {
                    TypeArg::Exact(Type::TypeVar(tv)) if tv.lower_bound.is_some() => {
                        if let Some(lb) = tv
                            .lower_bound
                            .as_deref()
                            .filter(|t| !matches!(t, Type::Null))
                        {
                            TypeArg::Wildcard {
                                upper: None,
                                lower: Some(Arc::new(upward_project_captures(lb))),
                            }
                        } else if recursive_capture(tv) {
                            TypeArg::unbounded()
                        } else {
                            let ub = upward_project_captures(&tv.upper_bound);
                            if ub.is_object() {
                                TypeArg::unbounded()
                            } else {
                                TypeArg::Wildcard {
                                    upper: Some(Arc::new(ub)),
                                    lower: None,
                                }
                            }
                        }
                    }
                    TypeArg::Exact(t) => TypeArg::Exact(upward_project_captures(t)),
                    TypeArg::Wildcard { upper, lower } => TypeArg::Wildcard {
                        upper: upper.as_ref().map(|u| Arc::new(upward_project_captures(u))),
                        lower: lower.as_ref().map(|l| Arc::new(upward_project_captures(l))),
                    },
                })
                .collect();
            let new_owner = ct.owner.as_ref().map(|o| {
                let Type::Class(oc) = upward_project_captures(&Type::Class((**o).clone())) else {
                    return Arc::clone(o);
                };
                Arc::new(oc)
            });
            Type::Class(ClassType {
                internal_name: ct.internal_name,
                args: new_args.into(),
                is_raw: ct.is_raw,
                owner: new_owner,
            })
        }
        _ => ty.clone(),
    }
}

/// Project `sub` up the generic inheritance hierarchy to `target_internal_name`, substituting type
/// arguments at each step while preserving wildcard variance (JLS §4.10.2 / §5.1.10).
#[must_use]
pub fn project_supertype<H: TypeHierarchy + ?Sized>(
    h: &H,
    sub: &ClassType,
    target_internal_name: Symbol,
) -> Option<ClassType> {
    if sub.internal_name == target_internal_name {
        let mut res = sub.clone();
        if res.args.is_empty() && h.has_type_params(res.internal_name) {
            res.is_raw = true;
        }
        return Some(res);
    }
    if !is_erased_subtype(h, sub.internal_name, target_internal_name) {
        return None;
    }
    let mut queue: SmallVec<ClassType, 8> = SmallVec::new();
    queue.push(sub.clone());
    let mut visited: AHashSet<Symbol> = AHashSet::new();

    while let Some(cur) = queue.pop() {
        if !visited.insert(cur.internal_name) {
            continue;
        }
        let has_tps = h.has_type_params(cur.internal_name);
        let cur_is_raw = cur.is_raw || (cur.args.is_empty() && has_tps);
        let has_wildcards = !cur_is_raw
            && cur
                .args
                .iter()
                .any(|a| matches!(a, TypeArg::Wildcard { .. }));
        // Apply JLS §5.1.10 capture conversion when projecting through wildcard type arguments so
        // shared capture identity (e.g. `Same<?>` -> `BiBox<CAP#1, CAP#1>`) and non-trivial
        // declared bounds are preserved across supertype hops.
        let cap_subst = if !cur_is_raw && (has_tps || cur.owner.is_some()) {
            if has_wildcards {
                let captured = capture_conversion(h, &cur);
                Some(build_type_param_subst(h, &captured))
            } else {
                Some(build_type_param_subst(h, &cur))
            }
        } else {
            None
        };

        let mut parents: SmallVec<Type, 6> = SmallVec::new();
        if let Some(sc) = h.super_class_type(cur.internal_name) {
            parents.push(sc);
        }
        parents.extend(h.interface_types(cur.internal_name));

        for parent in parents {
            let instantiated = if cur_is_raw {
                parent.erasure()
            } else if let Some(map) = cap_subst.as_ref() {
                parent.substitute(map)
            } else {
                parent
            };
            if let Type::Class(mut pc) = instantiated {
                if cur_is_raw && h.has_type_params(pc.internal_name) {
                    pc.is_raw = true;
                    pc.args.clear();
                }
                if pc.internal_name == target_internal_name {
                    return Some(pc);
                }
                if is_erased_subtype(h, pc.internal_name, target_internal_name) {
                    queue.push(pc);
                }
            }
        }
    }
    None
}

/// Build the type parameter substitution map `{param_name -> actual_type}` for a [`ClassType`],
/// including enclosing outer class type arguments for non-static inner classes.
#[must_use]
pub fn build_type_param_subst<H: TypeHierarchy + ?Sized>(
    h: &H,
    class_ty: &ClassType,
) -> AHashMap<Symbol, Type> {
    if class_ty.owner.is_none() && !h.has_type_params(class_ty.internal_name) {
        return AHashMap::new();
    }
    let mut map = if let Some(owner) = &class_ty.owner {
        build_type_param_subst(h, owner)
    } else {
        AHashMap::new()
    };
    let params = h.type_param_names(class_ty.internal_name);
    if params.is_empty() {
        return map;
    }
    if class_ty.is_raw || class_ty.args.is_empty() {
        let bounds = h.type_param_bounds(class_ty.internal_name);
        for (idx, p) in params.into_iter().enumerate() {
            let bound = bounds.get(idx).map_or_else(Type::object, Type::erasure);
            map.insert(p, bound);
        }
        return map;
    }
    let mut lazy_bounds: Option<SmallVec<Type, 4>> = None;
    for (idx, (p, arg)) in params.into_iter().zip(class_ty.args.iter()).enumerate() {
        let subst_ty = match arg {
            TypeArg::Exact(t) => t.clone(),
            TypeArg::Wildcard { upper: Some(u), .. } => (**u).clone(),
            TypeArg::Wildcard { upper: None, .. } => {
                // JLS §4.5.1 / §5.1.10: capture of `?` or `? super L` has upper bound = declared bound of `p`!
                let bounds =
                    lazy_bounds.get_or_insert_with(|| h.type_param_bounds(class_ty.internal_name));
                bounds.get(idx).cloned().unwrap_or_else(Type::object)
            }
        };
        map.insert(p, subst_ty);
    }
    map
}

/// JLS §4.10 strict subtyping relation (`sub <: sup`), without top-level unchecked raw-to-parameterized
/// conversion.
#[must_use]
pub fn is_subtype<H: TypeHierarchy + ?Sized>(h: &H, sub: &Type, sup: &Type) -> bool {
    is_subtype_impl(h, sub, sup, false)
}

/// JLS §4.10 + §5.1.9 subtyping with top-level unchecked raw-to-parameterized conversion.
///
/// Permitted in assignment, strict/loose invocation, and override return contexts, but not inside
/// nested type arguments.
#[must_use]
pub fn is_subtype_unchecked<H: TypeHierarchy + ?Sized>(h: &H, sub: &Type, sup: &Type) -> bool {
    is_subtype_impl(h, sub, sup, true)
}

fn is_unbounded_wildcard(arg: &TypeArg) -> bool {
    matches!(
        arg,
        TypeArg::Wildcard {
            upper: None,
            lower: None,
        }
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "Implements full JLS §4.10 subtyping dispatch across primitives, arrays, classes, type variables, captures, and intersections"
)]
fn is_subtype_impl<H: TypeHierarchy + ?Sized>(
    h: &H,
    sub: &Type,
    sup: &Type,
    allow_unchecked: bool,
) -> bool {
    if sub == sup || sub.contains_error() || sup.contains_error() {
        return true;
    }
    match (sub, sup) {
        (Type::Primitive(a), Type::Primitive(b)) => is_primitive_widening(*a, *b),
        (Type::Null, t) => t.is_reference(),
        (_, Type::Class(c)) if c.internal_name == Symbol::OBJECT && sub.is_reference() => true,
        (Type::Intersection(bounds), _) => bounds
            .iter()
            .any(|b| is_subtype_impl(h, b, sup, allow_unchecked)),
        (_, Type::Intersection(bounds)) => bounds
            .iter()
            .all(|b| is_subtype_impl(h, sub, b, allow_unchecked)),
        (_, Type::TypeVar(tv))
            if tv
                .lower_bound
                .as_ref()
                .is_some_and(|lower| is_subtype_impl(h, sub, lower, allow_unchecked)) =>
        {
            true
        }
        (Type::TypeVar(tv), _) => is_subtype_impl(h, &tv.upper_bound, sup, allow_unchecked),
        (Type::Array(child_elem), Type::Array(parent_elem)) => {
            if child_elem.contains_error() || parent_elem.contains_error() {
                true
            } else if child_elem.is_primitive() || parent_elem.is_primitive() {
                child_elem == parent_elem
            } else {
                is_subtype_impl(h, child_elem, parent_elem, allow_unchecked)
            }
        }
        (Type::Array(_), Type::Class(c)) => {
            c.internal_name == Symbol::OBJECT
                || c.internal_name == Symbol::CLONEABLE
                || c.internal_name == Symbol::SERIALIZABLE
        }
        (Type::Class(child_cls), Type::Class(parent_cls)) => {
            if !is_erased_subtype(h, child_cls.internal_name, parent_cls.internal_name) {
                return false;
            }
            let parent_has_owner_args = !parent_cls.is_raw
                && parent_cls
                    .owner
                    .as_deref()
                    .is_some_and(|o| !o.is_raw && !o.args.is_empty());
            // Parameterized (or raw) subtype of a raw/non-generic supertype (with no parameterized owner) is always valid.
            if (parent_cls.args.is_empty() || parent_cls.is_raw) && !parent_has_owner_args {
                return true;
            }
            // Raw source -> parameterized target: valid unconditionally for `G<?, ...>`, and valid
            // for `G<T, ...>` only when unchecked conversion (JLS §5.1.9) is permitted.
            if child_cls.is_raw
                || (child_cls.args.is_empty() && h.has_type_params(child_cls.internal_name))
            {
                let args_ok = allow_unchecked || parent_cls.args.iter().all(is_unbounded_wildcard);
                let owner_ok = !parent_has_owner_args
                    || allow_unchecked
                    || parent_cls
                        .owner
                        .as_deref()
                        .is_some_and(|o| o.args.iter().all(is_unbounded_wildcard));
                return args_ok && owner_ok;
            }
            let Some(projected) = project_supertype(h, child_cls, parent_cls.internal_name) else {
                return allow_unchecked || parent_cls.args.iter().all(is_unbounded_wildcard);
            };
            if parent_has_owner_args && let Some(parent_owner) = parent_cls.owner.as_deref() {
                let owner_ok = if let Some(proj_owner) = projected.owner.as_deref() {
                    is_subtype_impl(
                        h,
                        &Type::Class(proj_owner.clone()),
                        &Type::Class(parent_owner.clone()),
                        allow_unchecked,
                    )
                } else {
                    allow_unchecked || parent_owner.args.iter().all(is_unbounded_wildcard)
                };
                if !owner_ok {
                    return false;
                }
            }
            if parent_cls.args.is_empty() || parent_cls.is_raw {
                return true;
            }
            if projected.is_raw || projected.args.is_empty() {
                return allow_unchecked || parent_cls.args.iter().all(is_unbounded_wildcard);
            }
            if projected.args.len() != parent_cls.args.len() {
                return false;
            }
            let mut tp_bounds = h.type_param_bounds(parent_cls.internal_name);
            if tp_bounds.iter().any(Type::contains_type_var)
                && projected
                    .args
                    .iter()
                    .any(|a| matches!(a, TypeArg::Wildcard { upper: None, .. }))
            {
                let subst = build_type_param_subst(h, parent_cls);
                if !subst.is_empty() {
                    for bound in &mut tp_bounds {
                        *bound = bound.substitute(&subst);
                    }
                }
            }
            projected
                .args
                .iter()
                .zip(parent_cls.args.iter())
                .enumerate()
                .all(|(idx, (a, b))| type_arg_contained_by_with_bound(h, a, b, tp_bounds.get(idx)))
        }
        _ => false,
    }
}

/// JLS §4.5.1 type argument containment (`a <= b`).
#[must_use]
pub fn type_arg_contained_by<H: TypeHierarchy + ?Sized>(h: &H, a: &TypeArg, b: &TypeArg) -> bool {
    type_arg_contained_by_with_bound(h, a, b, None)
}

fn type_arg_contained_by_with_bound<H: TypeHierarchy + ?Sized>(
    h: &H,
    a: &TypeArg,
    b: &TypeArg,
    declared_bound: Option<&Type>,
) -> bool {
    if a == b || a.contains_error() || b.contains_error() {
        return true;
    }
    match (a, b) {
        (
            _,
            TypeArg::Wildcard {
                upper: None,
                lower: None,
            },
        ) => true,
        (
            TypeArg::Exact(ta),
            TypeArg::Wildcard {
                upper: Some(ub),
                lower: None,
            },
        ) => is_subtype(h, ta, ub),
        (
            TypeArg::Exact(ta),
            TypeArg::Wildcard {
                upper: None,
                lower: Some(lb),
            },
        ) => is_subtype(h, lb, ta),
        (
            TypeArg::Wildcard {
                upper: Some(ua),
                lower: None,
            },
            TypeArg::Wildcard {
                upper: Some(ub),
                lower: None,
            },
        ) => is_subtype(h, ua, ub),
        (
            TypeArg::Wildcard {
                upper: None,
                lower: Some(la),
            },
            TypeArg::Wildcard {
                upper: None,
                lower: Some(lb),
            },
        ) => is_subtype(h, lb, la),
        // JLS §4.5.1: `?` has implicit upper bound = declared bound of the type parameter (or `Object`).
        (
            TypeArg::Wildcard {
                upper: None,
                lower: None,
            },
            TypeArg::Wildcard {
                upper: Some(ub),
                lower: None,
            },
        ) => ub.is_object() || declared_bound.is_some_and(|db| is_subtype(h, db, ub)),
        // JLS §4.5.1: `? super L` has implicit upper bound `Object` (or declared bound), so `? super L <= ? extends Object`.
        (
            TypeArg::Wildcard {
                upper: None,
                lower: Some(_),
            },
            TypeArg::Wildcard {
                upper: Some(ub),
                lower: None,
            },
        ) => ub.is_object() || declared_bound.is_some_and(|db| is_subtype(h, db, ub)),
        (TypeArg::Exact(ta), TypeArg::Exact(tb)) => {
            ta == tb
                || ta.is_error()
                || tb.is_error()
                || (is_subtype(h, ta, tb) && is_subtype(h, tb, ta))
        }
        // JLS §4.5.1: `? super java.lang.Object` is equivalent to `java.lang.Object`.
        (
            TypeArg::Wildcard {
                upper: None,
                lower: Some(la),
            },
            TypeArg::Exact(tb),
        ) => la.is_object() && tb.is_object(),
        _ => false,
    }
}

/// JLS §5.2 assignment conversion (`target = source`), including unchecked conversion, boxing, and unboxing.
#[must_use]
pub fn is_assignable<H: TypeHierarchy + ?Sized>(h: &H, target: &Type, source: &Type) -> bool {
    if target.contains_error() || source.contains_error() || target == source {
        return true;
    }
    if is_subtype_unchecked(h, source, target) {
        return true;
    }
    // Boxing conversion + widening reference conversion (`int` -> `Integer` -> `Number` -> `Object`)
    if source.is_primitive() && target.is_reference() {
        let boxed = source.boxed();
        return is_subtype_unchecked(h, &boxed, target);
    }
    // Unboxing conversion + widening primitive conversion (`Integer` -> `int` -> `long`)
    if target.is_primitive()
        && let Some(unboxed) = source.unboxed()
        && let Type::Primitive(tp) = target
    {
        return is_primitive_widening(unboxed, *tp);
    }
    false
}

/// JLS §5.2 narrowing primitive conversion for compile-time constant `int` expressions
/// (`byte`, `short`, `char` when constant fits in range).
#[must_use]
pub const fn is_constant_narrowing_assignable(target: &Type, int_value: i32) -> bool {
    match target {
        Type::Primitive(PrimitiveKind::Byte) => {
            int_value >= i8::MIN as i32 && int_value <= i8::MAX as i32
        }
        Type::Primitive(PrimitiveKind::Short) => {
            int_value >= i16::MIN as i32 && int_value <= i16::MAX as i32
        }
        Type::Primitive(PrimitiveKind::Char) => int_value >= 0 && int_value <= u16::MAX as i32,
        _ => false,
    }
}

/// JLS §5.5 casting conversion (`(target) source`).
#[must_use]
pub fn is_castable<H: TypeHierarchy + ?Sized>(h: &H, target: &Type, source: &Type) -> bool {
    if target.contains_error() || source.contains_error() || target == source {
        return true;
    }
    if is_assignable(h, target, source) || is_subtype(h, target, source) {
        return true;
    }
    // Any numeric primitive can be cast to any other numeric primitive.
    if target.is_numeric() && source.is_numeric() {
        return true;
    }
    // Unboxing cast (`(int) Integer`, `(short) Byte`) or narrowing reference + unboxing cast
    // (JLS §5.5: `(int) obj`, `(long) number`, `(int) constantDesc` when `source` is castable to `target.boxed()`).
    if target.is_primitive() && source.is_reference() {
        // is_assignable already covered unboxing followed by identity or
        // widening. An unboxed value cannot be narrowed in the same cast.
        return !matches!(source, Type::Null)
            && source.unboxed().is_none()
            && is_castable(h, &target.boxed(), source);
    }
    // Boxing cast (`(Integer) 1` ok, `(Number) 1` ok)
    if source.is_primitive() && target.is_reference() {
        // Boxing followed by widening was handled by is_assignable above.
        // A cast cannot add a narrowing reference conversion after boxing.
        return false;
    }
    if target.is_reference() && source.is_reference() {
        match (target, source) {
            (Type::TypeVar(tv), _) => return is_castable(h, &tv.upper_bound, source),
            (_, Type::TypeVar(tv)) => return is_castable(h, target, &tv.upper_bound),
            (Type::Intersection(bounds), _) => {
                return bounds.iter().all(|bound| is_castable(h, bound, source));
            }
            (_, Type::Intersection(bounds)) => {
                return bounds.iter().all(|bound| is_castable(h, target, bound));
            }
            (Type::Array(te), Type::Array(se)) => {
                if te.is_primitive() || se.is_primitive() {
                    return te == se;
                }
                return is_castable(h, te, se);
            }
            (Type::Array(_), Type::Class(sc)) => {
                return sc.internal_name == Symbol::OBJECT
                    || sc.internal_name == Symbol::CLONEABLE
                    || sc.internal_name == Symbol::SERIALIZABLE;
            }
            (Type::Class(tc), Type::Array(_)) => {
                return tc.internal_name == Symbol::OBJECT
                    || tc.internal_name == Symbol::CLONEABLE
                    || tc.internal_name == Symbol::SERIALIZABLE;
            }
            (Type::Class(tc), Type::Class(sc)) => {
                let mut visited = AHashSet::new();
                if !has_common_erased_subtype(h, tc.internal_name, sc.internal_name, &mut visited) {
                    return false;
                }
                // JLS §5.5.1: reject casts between provably distinct parameterized types.
                if has_provably_distinct_args(h, tc, sc) {
                    return false;
                }
                return true;
            }
            _ => return true,
        }
    }
    false
}

/// Check whether two class/interface internal names can share a common runtime subtype, accounting
/// for single class inheritance, `final` classes, and Java 17 `sealed` permitted hierarchies
/// (JLS §5.5.1).
fn has_common_erased_subtype<H: TypeHierarchy + ?Sized>(
    h: &H,
    a: Symbol,
    b: Symbol,
    visited: &mut AHashSet<(Symbol, Symbol)>,
) -> bool {
    if is_erased_subtype(h, a, b) || is_erased_subtype(h, b, a) {
        return true;
    }
    if !h.is_interface(a) && !h.is_interface(b) {
        return false;
    }
    if h.is_final(a) {
        return is_erased_subtype(h, a, b);
    }
    if h.is_final(b) {
        return is_erased_subtype(h, b, a);
    }
    if !visited.insert((a, b)) {
        return true;
    }
    let perm_a = h.permitted_subclasses(a);
    if !perm_a.is_empty() {
        return perm_a
            .iter()
            .any(|&sub| has_common_erased_subtype(h, sub, b, visited));
    }
    let perm_b = h.permitted_subclasses(b);
    if !perm_b.is_empty() {
        return perm_b
            .iter()
            .any(|&sub| has_common_erased_subtype(h, a, sub, visited));
    }
    true
}

/// JLS §5.5.1: return `true` if `a` and `b` project to a common generic type with provably
/// distinct type arguments (e.g. `List<String>` vs `List<Integer>`, `ArrayList<String>` vs
/// `List<Integer>`).
fn has_provably_distinct_args<H: TypeHierarchy + ?Sized>(
    h: &H,
    a: &ClassType,
    b: &ClassType,
) -> bool {
    if a.is_raw || b.is_raw {
        return false;
    }
    if a.args.is_empty() && b.args.is_empty() {
        return false;
    }
    if a.internal_name == b.internal_name {
        return !a.args.is_empty()
            && a.args.len() == b.args.len()
            && a.args
                .iter()
                .zip(b.args.iter())
                .any(|(aa, ba)| type_args_provably_distinct(h, aa, ba));
    }
    if is_erased_subtype(h, a.internal_name, b.internal_name) && !b.args.is_empty() {
        if let Some(proj) = project_supertype(h, a, b.internal_name)
            && !proj.is_raw
            && proj.args.len() == b.args.len()
        {
            return proj
                .args
                .iter()
                .zip(b.args.iter())
                .any(|(pa, ba)| type_args_provably_distinct(h, pa, ba));
        }
        return false;
    }
    if is_erased_subtype(h, b.internal_name, a.internal_name) && !a.args.is_empty() {
        if let Some(proj) = project_supertype(h, b, a.internal_name)
            && !proj.is_raw
            && proj.args.len() == a.args.len()
        {
            return a
                .args
                .iter()
                .zip(proj.args.iter())
                .any(|(aa, pb)| type_args_provably_distinct(h, aa, pb));
        }
        return false;
    }
    // JLS §5.5.1: two unrelated types may share a common generic superinterface with
    // provably distinct type arguments (e.g. `interface B<T> extends A<T>` and `C<T> extends A<T>`,
    // casting `B<String>` to `C<Integer>`).
    let sups_a = collect_generic_supertypes(h, a.internal_name);
    if sups_a.is_empty() {
        return false;
    }
    let sups_b = collect_generic_supertypes(h, b.internal_name);
    for sup in sups_a {
        if !sups_b.contains(&sup) {
            continue;
        }
        if let (Some(pa), Some(pb)) = (project_supertype(h, a, sup), project_supertype(h, b, sup))
            && !pa.is_raw
            && !pb.is_raw
            && !pa.args.is_empty()
            && pa.args.len() == pb.args.len()
            && pa
                .args
                .iter()
                .zip(pb.args.iter())
                .any(|(aa, ba)| type_args_provably_distinct(h, aa, ba))
        {
            return true;
        }
    }
    false
}

fn collect_generic_supertypes<H: TypeHierarchy + ?Sized>(h: &H, start: Symbol) -> AHashSet<Symbol> {
    let mut visited = AHashSet::new();
    let mut generic = AHashSet::new();
    let mut stack = vec![start];
    while let Some(cur) = stack.pop() {
        if let Some(s) = h.super_class_name(cur)
            && visited.insert(s)
        {
            if h.has_type_params(s) {
                generic.insert(s);
            }
            stack.push(s);
        }
        for i in h.interface_names(cur) {
            if visited.insert(i) {
                if h.has_type_params(i) {
                    generic.insert(i);
                }
                stack.push(i);
            }
        }
    }
    generic
}

fn type_arg_to_bounds(arg: &TypeArg) -> (Option<Type>, Option<Type>, bool) {
    match arg {
        TypeArg::Exact(Type::TypeVar(tv)) => {
            let lower = tv
                .lower_bound
                .as_deref()
                .filter(|t| !matches!(t, Type::Null))
                .cloned();
            (Some((*tv.upper_bound).clone()), lower, false)
        }
        TypeArg::Exact(t) => (Some(t.clone()), Some(t.clone()), true),
        TypeArg::Wildcard { upper, lower } => {
            (upper.as_deref().cloned(), lower.as_deref().cloned(), false)
        }
    }
}

fn is_effectively_unbounded_wildcard(arg: &TypeArg) -> bool {
    matches!(
        arg,
        TypeArg::Wildcard {
            upper: None,
            lower: None,
        }
    ) || matches!(
        arg,
        TypeArg::Wildcard {
            upper: Some(u),
            lower: None,
        } if u.is_object()
    )
}

fn same_type_jls_equiv(a: &Type, b: &Type) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (Type::Class(ca), Type::Class(cb)) => same_class_type_jls_equiv(ca, cb),
        (Type::Array(ea), Type::Array(eb)) => same_type_jls_equiv(ea, eb),
        (Type::Intersection(ia), Type::Intersection(ib)) => {
            ia.len() == ib.len()
                && ia
                    .iter()
                    .zip(ib.iter())
                    .all(|(x, y)| same_type_jls_equiv(x, y))
        }
        _ => false,
    }
}

fn same_class_type_jls_equiv(a: &ClassType, b: &ClassType) -> bool {
    if a.internal_name != b.internal_name || a.is_raw != b.is_raw || a.args.len() != b.args.len() {
        return false;
    }
    let owners_eq = match (&a.owner, &b.owner) {
        (None, None) => true,
        (Some(oa), Some(ob)) => same_class_type_jls_equiv(oa, ob),
        _ => false,
    };
    owners_eq
        && a.args
            .iter()
            .zip(b.args.iter())
            .all(|(aa, ba)| same_type_arg_jls_equiv(aa, ba))
}

fn same_type_arg_jls_equiv(a: &TypeArg, b: &TypeArg) -> bool {
    match (a, b) {
        (TypeArg::Exact(ta), TypeArg::Exact(tb)) => same_type_jls_equiv(ta, tb),
        (
            TypeArg::Wildcard {
                upper: ua,
                lower: la,
            },
            TypeArg::Wildcard {
                upper: ub,
                lower: lb,
            },
        ) => {
            fn norm_u(u: Option<&Arc<Type>>) -> Option<&Type> {
                u.map(Arc::as_ref).filter(|t| !t.is_object())
            }
            let u_eq = match (norm_u(ua.as_ref()), norm_u(ub.as_ref())) {
                (None, None) => true,
                (Some(x), Some(y)) => same_type_jls_equiv(x, y),
                _ => false,
            };
            let l_eq = match (la.as_deref(), lb.as_deref()) {
                (None, None) => true,
                (Some(x), Some(y)) => same_type_jls_equiv(x, y),
                _ => false,
            };
            u_eq && l_eq
        }
        (
            TypeArg::Wildcard {
                upper: None,
                lower: Some(l),
            },
            TypeArg::Exact(t),
        )
        | (
            TypeArg::Exact(t),
            TypeArg::Wildcard {
                upper: None,
                lower: Some(l),
            },
        ) => l.is_object() && t.is_object(),
        _ => false,
    }
}

pub(crate) fn type_args_provably_distinct<H: TypeHierarchy + ?Sized>(
    h: &H,
    a: &TypeArg,
    b: &TypeArg,
) -> bool {
    if a == b {
        return false;
    }
    // Unbounded wildcard `?` (or `? extends Object`) is never provably distinct from anything.
    if is_effectively_unbounded_wildcard(a) || is_effectively_unbounded_wildcard(b) {
        return false;
    }
    if let (TypeArg::Exact(ta), TypeArg::Exact(tb)) = (a, b) {
        if ta.is_error() || tb.is_error() {
            return false;
        }
        if !matches!(ta, Type::TypeVar(_)) && !matches!(tb, Type::TypeVar(_)) {
            if !ta.contains_type_var() && !tb.contains_type_var() {
                // Raw vs parameterized at nested level (e.g. `List` vs `List<String>`): in JLS §4.5
                // `Class<List>` and `Class<List<String>>` are provably distinct, while JLS-equivalent
                // nested wildcards (e.g. `List<?>` vs `List<? extends Object>`) are not distinct.
                return !same_type_jls_equiv(ta, tb);
            }
            if let (Type::Class(ca), Type::Class(cb)) = (ta, tb) {
                if ca.internal_name != cb.internal_name {
                    return true;
                }
                return !ca.is_raw
                    && !cb.is_raw
                    && ca.args.len() == cb.args.len()
                    && ca
                        .args
                        .iter()
                        .zip(cb.args.iter())
                        .any(|(x, y)| type_args_provably_distinct(h, x, y));
            }
            if let (Type::Array(ea), Type::Array(eb)) = (ta, tb) {
                return type_args_provably_distinct(
                    h,
                    &TypeArg::Exact((**ea).clone()),
                    &TypeArg::Exact((**eb).clone()),
                );
            }
            return true;
        }
    }
    let (ua, la, exact_a) = type_arg_to_bounds(a);
    let (ub, lb, exact_b) = type_arg_to_bounds(b);
    if exact_a && let Some(ta) = ua.as_ref() {
        if let Some(u) = ub.as_ref()
            && !ta.contains_type_var()
            && !u.contains_type_var()
            && !is_subtype(h, ta, u)
        {
            return true;
        }
        if let Some(l) = lb.as_ref()
            && !ta.contains_type_var()
            && !l.contains_type_var()
            && !is_subtype(h, l, ta)
        {
            return true;
        }
        return false;
    }
    if exact_b && let Some(tb) = ub.as_ref() {
        if let Some(u) = ua.as_ref()
            && !tb.contains_type_var()
            && !u.contains_type_var()
            && !is_subtype(h, tb, u)
        {
            return true;
        }
        if let Some(l) = la.as_ref()
            && !tb.contains_type_var()
            && !l.contains_type_var()
            && !is_subtype(h, l, tb)
        {
            return true;
        }
        return false;
    }
    // Wildcard / TypeVar vs Wildcard / TypeVar:
    if let (Some(u1), Some(u2)) = (ua.as_ref(), ub.as_ref())
        && !u1.contains_type_var()
        && !u2.contains_type_var()
        && !is_castable(h, u1, u2)
    {
        return true;
    }
    if let (Some(l1), Some(u2)) = (la.as_ref(), ub.as_ref())
        && !l1.contains_type_var()
        && !u2.contains_type_var()
        && !is_subtype(h, l1, u2)
    {
        return true;
    }
    if let (Some(l2), Some(u1)) = (lb.as_ref(), ua.as_ref())
        && !l2.contains_type_var()
        && !u1.contains_type_var()
        && !is_subtype(h, l2, u1)
    {
        return true;
    }
    false
}

/// Compute the JVM common superclass of two internal class names (used for `StackMapTable`).
#[must_use]
pub fn common_superclass<H: TypeHierarchy + ?Sized>(h: &H, a: Symbol, b: Symbol) -> Symbol {
    if a == b {
        return a;
    }
    if is_erased_subtype(h, b, a) {
        return a;
    }
    if is_erased_subtype(h, a, b) {
        return b;
    }
    if h.is_interface(a)
        || h.is_interface(b)
        || a.as_str().starts_with('[')
        || b.as_str().starts_with('[')
    {
        return Symbol::OBJECT;
    }
    let mut ancestors: AHashSet<Symbol> = AHashSet::new();
    let mut cur = Some(a);
    while let Some(name) = cur {
        if !ancestors.insert(name) {
            break;
        }
        cur = h.super_class_name(name);
    }
    let mut visited_b: AHashSet<Symbol> = AHashSet::new();
    let mut cur_b = Some(b);
    while let Some(name) = cur_b {
        if ancestors.contains(&name) {
            return name;
        }
        if !visited_b.insert(name) {
            break;
        }
        cur_b = h.super_class_name(name);
    }
    Symbol::OBJECT
}

/// Compute the least upper bound (LUB) of two reference/primitive types (JLS §4.10.4).
#[must_use]
pub fn lub<H: TypeHierarchy + ?Sized>(h: &H, a: &Type, b: &Type) -> Type {
    lub_with_depth(h, a, b, 0)
}

fn lub_with_depth<H: TypeHierarchy + ?Sized>(h: &H, a: &Type, b: &Type, depth: u8) -> Type {
    if a == b {
        return a.clone();
    }
    if a.is_error() {
        return b.clone();
    }
    if b.is_error() {
        return a.clone();
    }
    if matches!(a, Type::Null) {
        return b.boxed();
    }
    if matches!(b, Type::Null) {
        return a.boxed();
    }
    if let (Type::Primitive(pa), Type::Primitive(pb)) = (a, b) {
        if *pa == PrimitiveKind::Boolean || *pb == PrimitiveKind::Boolean {
            return Type::object();
        }
        return Type::Primitive(binary_numeric_promotion(*pa, *pb));
    }
    let ra = a.boxed();
    let rb = b.boxed();
    if is_subtype(h, &ra, &rb) {
        return rb;
    }
    if is_subtype(h, &rb, &ra) {
        return ra;
    }
    if let (Type::Array(ea), Type::Array(eb)) = (&ra, &rb)
        && !ea.is_primitive()
        && !eb.is_primitive()
    {
        return Type::Array(Arc::new(lub_with_depth(h, ea, eb, depth + 1)));
    }
    // Incompatible array components still share Cloneable and Serializable.

    // Collect erased supertype sets (superclasses + superinterfaces) of both operands.
    let sups_a = collect_erased_supertypes(h, &ra);
    let sups_b = collect_erased_supertypes(h, &rb);
    let common: Vec<Symbol> = sups_a.into_iter().filter(|s| sups_b.contains(s)).collect();
    if common.is_empty() {
        return Type::object();
    }

    // Minimal erased candidate set (MEC): keep only candidates that are not strict supertypes
    // of any other common candidate.
    let mut mec: Vec<Symbol> = common
        .iter()
        .copied()
        .filter(|&cand| {
            !common
                .iter()
                .any(|&other| other != cand && is_erased_subtype(h, other, cand))
        })
        .collect();
    if mec.is_empty() {
        return Type::object();
    }

    // Order any concrete class first (before interfaces) so JVM erasure picks the class, not an interface,
    // with deterministic lexicographical tie-breaking on string name.
    mec.sort_by_key(|&name| (i32::from(h.is_interface(name)), name.as_str()));

    let mut bounds: Vec<Type> = Vec::with_capacity(mec.len());
    for name in mec {
        let candidate_ty = lub_instantiate_candidate(h, name, &ra, &rb, depth);
        bounds.push(candidate_ty);
    }
    if bounds.len() == 1 {
        bounds.into_iter().next().unwrap_or_else(Type::object)
    } else {
        Type::Intersection(Arc::from(bounds))
    }
}

fn collect_erased_supertypes<H: TypeHierarchy + ?Sized>(h: &H, ty: &Type) -> AHashSet<Symbol> {
    fn push_roots(ty: &Type, stack: &mut SmallVec<Symbol, 16>, visited: &mut AHashSet<Symbol>) {
        match ty {
            Type::Intersection(parts) => {
                for p in parts.iter() {
                    push_roots(p, stack, visited);
                }
            }
            Type::TypeVar(tv) => {
                push_roots(&tv.upper_bound, stack, visited);
            }
            Type::Array(_) => {
                visited.insert(Symbol::OBJECT);
                visited.insert(Symbol::CLONEABLE);
                visited.insert(Symbol::SERIALIZABLE);
            }
            _ => stack.push(ty.internal_symbol()),
        }
    }

    let mut visited: AHashSet<Symbol> = AHashSet::new();
    let mut stack: SmallVec<Symbol, 16> = SmallVec::new();
    push_roots(ty, &mut stack, &mut visited);
    while let Some(cur) = stack.pop() {
        if !visited.insert(cur) {
            continue;
        }
        if let Some(sc) = h.super_class_name(cur) {
            stack.push(sc);
        }
        for iface in h.interface_names(cur) {
            stack.push(iface);
        }
    }
    visited.insert(Symbol::OBJECT);
    visited
}

enum LctaArg<'a> {
    Exact(&'a Type),
    Extends(&'a Type),
    Super(&'a Type),
    Unbounded,
}

fn classify_lcta_arg(arg: &TypeArg) -> LctaArg<'_> {
    match arg {
        TypeArg::Exact(Type::TypeVar(tv)) if tv.lower_bound.is_some() => {
            if let Some(lb) = tv
                .lower_bound
                .as_deref()
                .filter(|t| !matches!(t, Type::Null))
            {
                LctaArg::Super(lb)
            } else if tv.upper_bound.is_object() {
                LctaArg::Unbounded
            } else {
                LctaArg::Extends(&tv.upper_bound)
            }
        }
        TypeArg::Exact(t) => LctaArg::Exact(t),
        TypeArg::Wildcard {
            upper: None,
            lower: None,
        } => LctaArg::Unbounded,
        TypeArg::Wildcard { upper: Some(u), .. } => {
            if u.is_object() {
                LctaArg::Unbounded
            } else {
                LctaArg::Extends(u)
            }
        }
        TypeArg::Wildcard { lower: Some(l), .. } => LctaArg::Super(l),
    }
}

fn lcta_pair<H: TypeHierarchy + ?Sized>(h: &H, aa: &TypeArg, ab: &TypeArg, depth: u8) -> TypeArg {
    if aa == ab {
        return aa.clone();
    }
    let make_extends = |u: &Type, v: &Type| {
        let bound = lub_with_depth(h, u, v, depth + 1);
        if bound.is_object() {
            TypeArg::unbounded()
        } else {
            TypeArg::Wildcard {
                upper: Some(Arc::new(bound)),
                lower: None,
            }
        }
    };
    let make_super = |u: &Type, v: &Type| {
        if is_subtype(h, u, v) {
            TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(u.clone())),
            }
        } else if is_subtype(h, v, u) {
            TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(v.clone())),
            }
        } else if is_castable(h, u, v) {
            TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(glb_pair(h, u, v))),
            }
        } else {
            TypeArg::unbounded()
        }
    };
    match (classify_lcta_arg(aa), classify_lcta_arg(ab)) {
        (LctaArg::Unbounded, _) | (_, LctaArg::Unbounded) => TypeArg::unbounded(),
        (LctaArg::Exact(u), LctaArg::Exact(v)) => {
            if u == v {
                TypeArg::Exact(u.clone())
            } else {
                make_extends(u, v)
            }
        }
        (LctaArg::Exact(u) | LctaArg::Extends(u), LctaArg::Extends(v))
        | (LctaArg::Extends(u), LctaArg::Exact(v)) => make_extends(u, v),
        (LctaArg::Exact(u) | LctaArg::Super(u), LctaArg::Super(v))
        | (LctaArg::Super(u), LctaArg::Exact(v)) => make_super(u, v),
        (LctaArg::Extends(_), LctaArg::Super(_)) | (LctaArg::Super(_), LctaArg::Extends(_)) => {
            TypeArg::unbounded()
        }
    }
}

fn lub_instantiate_candidate<H: TypeHierarchy + ?Sized>(
    h: &H,
    target_name: Symbol,
    ra: &Type,
    rb: &Type,
    depth: u8,
) -> Type {
    if depth >= 3 || !h.has_type_params(target_name) {
        return Type::class_sym(target_name);
    }
    let proj_a = project_type_to_class(h, ra, target_name);
    let proj_b = project_type_to_class(h, rb, target_name);
    let (Some(pa), Some(pb)) = (proj_a, proj_b) else {
        return Type::class_sym(target_name);
    };
    if pa.is_raw
        || pb.is_raw
        || pa.args.is_empty()
        || pb.args.is_empty()
        || pa.args.len() != pb.args.len()
    {
        return Type::Class(ClassType::raw_sym(target_name));
    }
    let args: Vec<TypeArg> = pa
        .args
        .iter()
        .zip(pb.args.iter())
        .map(|(aa, ab)| lcta_pair(h, aa, ab, depth))
        .collect();
    Type::Class(ClassType::parameterized(target_name, args))
}

fn project_type_to_class<H: TypeHierarchy + ?Sized>(
    h: &H,
    ty: &Type,
    target_name: Symbol,
) -> Option<ClassType> {
    match ty {
        Type::Class(ct) => project_supertype(h, ct, target_name),
        Type::TypeVar(tv) => project_type_to_class(h, &tv.upper_bound, target_name),
        Type::Intersection(parts) => parts
            .iter()
            .find_map(|p| project_type_to_class(h, p, target_name)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TypeVar;

    struct MockHierarchy {
        supers: AHashMap<Symbol, Symbol>,
        super_types: AHashMap<Symbol, Type>,
        ifaces: AHashMap<Symbol, SmallVec<Symbol, 4>>,
        iface_types: AHashMap<Symbol, SmallVec<Type, 4>>,
        tparams: AHashMap<Symbol, SmallVec<Symbol, 4>>,
        interfaces: AHashSet<Symbol>,
        finals: AHashSet<Symbol>,
        permitted: AHashMap<Symbol, SmallVec<Symbol, 4>>,
    }

    impl MockHierarchy {
        fn new() -> Self {
            let mut h = Self {
                supers: AHashMap::new(),
                super_types: AHashMap::new(),
                ifaces: AHashMap::new(),
                iface_types: AHashMap::new(),
                tparams: AHashMap::new(),
                interfaces: AHashSet::new(),
                finals: AHashSet::new(),
                permitted: AHashMap::new(),
            };
            let s = Symbol::intern;
            let obj = Symbol::OBJECT;
            let num = s("java/lang/Number");
            let int_c = s("java/lang/Integer");
            let dbl_c = s("java/lang/Double");
            let str_c = s("java/lang/String");
            let list = s("java/util/List");
            let arr_list = s("java/util/ArrayList");
            let set = s("java/util/Set");
            let col = s("java/util/Collection");
            let iter = Symbol::ITERABLE;
            let ser = Symbol::SERIALIZABLE;
            let cmp = s("java/lang/Comparable");
            let sealed_i = s("p/Sealed");
            let perm_a = s("p/PermA");
            let other_i = s("p/OtherI");
            let other_c = s("p/OtherC");
            let t_sym = s("T");

            h.interfaces.insert(list);
            h.interfaces.insert(set);
            h.interfaces.insert(col);
            h.interfaces.insert(iter);
            h.interfaces.insert(ser);
            h.interfaces.insert(cmp);
            h.interfaces.insert(sealed_i);
            h.interfaces.insert(other_i);

            h.finals.insert(int_c);
            h.finals.insert(dbl_c);
            h.finals.insert(str_c);
            h.finals.insert(perm_a);

            h.supers.insert(num, obj);
            h.supers.insert(int_c, num);
            h.supers.insert(dbl_c, num);
            h.supers.insert(str_c, obj);
            h.supers.insert(arr_list, obj);
            h.supers.insert(perm_a, obj);
            h.supers.insert(other_c, obj);

            h.ifaces.insert(num, SmallVec::from([ser]));
            h.ifaces.insert(int_c, SmallVec::from([cmp]));
            h.ifaces.insert(dbl_c, SmallVec::from([cmp]));
            h.ifaces.insert(str_c, SmallVec::from([ser, cmp]));
            h.ifaces.insert(col, SmallVec::from([iter]));
            h.ifaces.insert(list, SmallVec::from([col]));
            h.ifaces.insert(set, SmallVec::from([col]));
            h.ifaces.insert(arr_list, SmallVec::from([list, ser]));
            h.ifaces.insert(perm_a, SmallVec::from([sealed_i]));

            h.permitted.insert(sealed_i, SmallVec::from([perm_a]));

            for c in [iter, col, list, set, arr_list, cmp] {
                h.tparams.insert(c, SmallVec::from([t_sym]));
            }
            let tv_t = Type::TypeVar(TypeVar {
                name: t_sym,
                owner: list,
                upper_bound: Arc::new(Type::object()),
                lower_bound: None,
                capture_id: 0,
            });
            h.iface_types.insert(
                col,
                SmallVec::from([Type::Class(ClassType::parameterized(
                    iter,
                    vec![TypeArg::Exact(tv_t.clone())],
                ))]),
            );
            h.iface_types.insert(
                list,
                SmallVec::from([Type::Class(ClassType::parameterized(
                    col,
                    vec![TypeArg::Exact(tv_t.clone())],
                ))]),
            );
            h.iface_types.insert(
                set,
                SmallVec::from([Type::Class(ClassType::parameterized(
                    col,
                    vec![TypeArg::Exact(tv_t.clone())],
                ))]),
            );
            h.iface_types.insert(
                arr_list,
                SmallVec::from([
                    Type::Class(ClassType::parameterized(list, vec![TypeArg::Exact(tv_t)])),
                    Type::class_sym(ser),
                ]),
            );
            h
        }
    }

    impl TypeHierarchy for MockHierarchy {
        fn super_class_name(&self, internal_name: Symbol) -> Option<Symbol> {
            self.supers.get(&internal_name).copied()
        }
        fn interface_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
            self.ifaces.get(&internal_name).cloned().unwrap_or_default()
        }
        fn type_param_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
            self.tparams
                .get(&internal_name)
                .cloned()
                .unwrap_or_default()
        }
        fn super_class_type(&self, internal_name: Symbol) -> Option<Type> {
            self.super_types
                .get(&internal_name)
                .cloned()
                .or_else(|| self.super_class_name(internal_name).map(Type::class_sym))
        }
        fn interface_types(&self, internal_name: Symbol) -> SmallVec<Type, 4> {
            self.iface_types
                .get(&internal_name)
                .cloned()
                .unwrap_or_else(|| {
                    self.interface_names(internal_name)
                        .into_iter()
                        .map(Type::class_sym)
                        .collect()
                })
        }
        fn is_interface(&self, internal_name: Symbol) -> bool {
            self.interfaces.contains(&internal_name)
        }
        fn is_final(&self, internal_name: Symbol) -> bool {
            self.finals.contains(&internal_name)
        }
        fn permitted_subclasses(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
            self.permitted
                .get(&internal_name)
                .cloned()
                .unwrap_or_default()
        }
    }

    #[test]
    fn test_glb_upward_project_and_iterable() {
        let h = MockHierarchy::new();
        let num = Type::class("java/lang/Number");
        let int_c = Type::class("java/lang/Integer");
        let str_c = Type::class("java/lang/String");
        let ser = Type::class("java/io/Serializable");
        let cmp = Type::class("java/lang/Comparable");
        let list_sym = Symbol::intern("java/util/List");

        assert_eq!(glb_pair(&h, &num, &Type::object()), num);
        assert_eq!(glb_pair(&h, &Type::object(), &num), num);
        assert_eq!(glb_pair(&h, &Type::Error, &num), num);
        assert_eq!(glb_pair(&h, &int_c, &num), int_c);
        assert_eq!(glb_pair(&h, &num, &int_c), int_c);
        let inter = glb_pair(&h, &cmp, &num);
        assert!(matches!(inter, Type::Intersection(_)));
        let inter2 = glb_pair(&h, &inter, &ser);
        assert!(matches!(inter2, Type::Intersection(_)));
        let inter_with_obj = Type::Intersection(Arc::from([Type::object(), Type::Error]));
        let _ = glb_pair(
            &h,
            &inter_with_obj,
            &Type::Intersection(Arc::from([num.clone(), Type::object()])),
        );
        let inter_single = Type::Intersection(Arc::from([int_c.clone(), Type::object()]));
        let _ = glb_pair(
            &h,
            &inter_single,
            &Type::Intersection(Arc::from([num.clone(), ser.clone()])),
        );

        // upward_project_captures
        let cap_upper = Type::TypeVar(TypeVar {
            name: Symbol::intern("CAP#1"),
            owner: list_sym,
            upper_bound: Arc::new(num.clone()),
            lower_bound: Some(Arc::new(Type::Null)),
            capture_id: 0,
        });
        let cap_obj = Type::TypeVar(TypeVar {
            name: Symbol::intern("CAP#2"),
            owner: list_sym,
            upper_bound: Arc::new(Type::object()),
            lower_bound: Some(Arc::new(Type::Null)),
            capture_id: 0,
        });
        let cap_lower = Type::TypeVar(TypeVar {
            name: Symbol::intern("CAP#3"),
            owner: list_sym,
            upper_bound: Arc::new(Type::object()),
            lower_bound: Some(Arc::new(int_c.clone())),
            capture_id: 0,
        });
        assert_eq!(upward_project_captures(&cap_upper), num);
        assert_eq!(
            upward_project_captures(&Type::Array(Arc::new(cap_upper.clone()))),
            Type::Array(Arc::new(num))
        );
        let _ = upward_project_captures(&Type::Intersection(Arc::from([
            cap_upper.clone(),
            ser.clone(),
        ])));
        let wrapped = Type::Class(ClassType::parameterized(
            list_sym,
            vec![
                TypeArg::Exact(cap_upper.clone()),
                TypeArg::Exact(cap_obj),
                TypeArg::Exact(cap_lower),
                TypeArg::Exact(str_c.clone()),
                TypeArg::Wildcard {
                    upper: Some(Arc::new(cap_upper)),
                    lower: Some(Arc::new(int_c)),
                },
            ],
        ));
        let proj = upward_project_captures(&wrapped);
        assert!(matches!(proj, Type::Class(_)));

        // iterable_element edge cases
        assert_eq!(iterable_element(&h, &Type::Error), Some(Type::Error));
        let list_str = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(str_c.clone())],
        ));
        let inter_iter = Type::Intersection(Arc::from([ser, list_str]));
        assert_eq!(iterable_element(&h, &inter_iter), Some(str_c));
    }

    #[test]
    fn test_castable_primitives_arrays_and_sealed() {
        let h = MockHierarchy::new();
        let num = Type::class("java/lang/Number");
        let int_c = Type::class("java/lang/Integer");
        let str_c = Type::class("java/lang/String");
        let ser = Type::class("java/io/Serializable");
        let cloneable = Type::class("java/lang/Cloneable");
        let sealed_t = Type::class("p/Sealed");
        let other_i = Type::class("p/OtherI");
        let other_c = Type::class("p/OtherC");

        assert!(is_castable(
            &h,
            &Type::Primitive(PrimitiveKind::Int),
            &int_c
        ));
        assert!(is_castable(
            &h,
            &Type::Primitive(PrimitiveKind::Double),
            &int_c
        ));
        assert!(is_castable(
            &h,
            &Type::Primitive(PrimitiveKind::Boolean),
            &Type::class("java/lang/Boolean")
        ));
        assert!(!is_castable(
            &h,
            &Type::Primitive(PrimitiveKind::Boolean),
            &int_c
        ));
        assert!(is_castable(&h, &num, &Type::Primitive(PrimitiveKind::Int)));
        assert!(is_castable(
            &h,
            &Type::Array(Arc::new(Type::Primitive(PrimitiveKind::Int))),
            &Type::Array(Arc::new(Type::Primitive(PrimitiveKind::Int)))
        ));
        assert!(!is_castable(
            &h,
            &Type::Array(Arc::new(Type::Primitive(PrimitiveKind::Int))),
            &Type::Array(Arc::new(Type::Primitive(PrimitiveKind::Long)))
        ));
        assert!(is_castable(
            &h,
            &Type::Array(Arc::new(int_c.clone())),
            &Type::Array(Arc::new(num.clone()))
        ));
        assert!(is_castable(
            &h,
            &Type::Array(Arc::new(int_c.clone())),
            &cloneable
        ));
        assert!(is_castable(&h, &Type::Array(Arc::new(int_c.clone())), &ser));
        assert!(!is_castable(
            &h,
            &Type::Array(Arc::new(int_c.clone())),
            &str_c
        ));
        assert!(is_castable(&h, &ser, &Type::Array(Arc::new(int_c.clone()))));
        assert!(!is_castable(&h, &str_c, &Type::Array(Arc::new(int_c))));

        assert!(!is_castable(&h, &str_c, &other_i));
        assert!(!is_castable(&h, &other_i, &str_c));
        assert!(!is_castable(&h, &sealed_t, &other_i));
        assert!(!is_castable(&h, &other_i, &sealed_t));
        assert!(!is_castable(&h, &other_c, &num));
    }

    #[test]
    fn test_provably_distinct_parameterized_casts() {
        let h = MockHierarchy::new();
        let num = Type::class("java/lang/Number");
        let int_c = Type::class("java/lang/Integer");
        let str_c = Type::class("java/lang/String");
        let list_sym = Symbol::intern("java/util/List");
        let arr_list_sym = Symbol::intern("java/util/ArrayList");
        let set_sym = Symbol::intern("java/util/Set");
        let param = |sym, arg| Type::Class(ClassType::parameterized(sym, vec![arg]));
        let exact = |sym, ty| param(sym, TypeArg::Exact(ty));
        let ext = |sym, ty| {
            param(
                sym,
                TypeArg::Wildcard {
                    upper: Some(Arc::new(ty)),
                    lower: None,
                },
            )
        };
        let sup = |sym, ty| {
            param(
                sym,
                TypeArg::Wildcard {
                    upper: None,
                    lower: Some(Arc::new(ty)),
                },
            )
        };

        let list_raw = Type::Class(ClassType::raw_sym(list_sym));
        let list_str = exact(list_sym, str_c.clone());
        let list_int = exact(list_sym, int_c.clone());
        let list_num = exact(list_sym, num.clone());
        let arr_str = exact(arr_list_sym, str_c.clone());
        let arr_int = exact(arr_list_sym, int_c.clone());
        let list_wild = param(list_sym, TypeArg::unbounded());
        let list_ext_num = ext(list_sym, num.clone());
        let list_ext_str = ext(list_sym, str_c.clone());
        let list_sup_num = sup(list_sym, num.clone());
        let list_sup_int = sup(list_sym, int_c.clone());
        let list_err = exact(list_sym, Type::Error);
        let tv_u = Type::TypeVar(TypeVar {
            name: Symbol::intern("U"),
            owner: list_sym,
            upper_bound: Arc::new(num),
            lower_bound: Some(Arc::new(int_c)),
            capture_id: 0,
        });
        let list_nested_tv = exact(list_sym, exact(list_sym, tv_u.clone()));
        let list_nested_set = exact(list_sym, exact(set_sym, str_c.clone()));
        let list_nested_str = exact(list_sym, list_str.clone());
        let list_arr_tv = exact(list_sym, Type::Array(Arc::new(tv_u.clone())));
        let list_arr_str = exact(list_sym, Type::Array(Arc::new(str_c)));
        let list_tv = exact(list_sym, tv_u);

        assert!(is_castable(&h, &list_raw, &list_str));
        assert!(is_castable(&h, &list_wild, &list_str));
        assert!(is_castable(&h, &list_err, &list_str));
        assert!(!is_castable(&h, &list_str, &list_int));
        assert!(!is_castable(&h, &arr_str, &list_int));
        assert!(!is_castable(&h, &list_int, &arr_str));
        assert!(is_castable(&h, &arr_int, &list_int));
        assert!(!is_castable(&h, &list_str, &list_ext_num));
        assert!(!is_castable(&h, &list_ext_num, &list_str));
        assert!(!is_castable(&h, &list_int, &list_sup_num));
        assert!(!is_castable(&h, &list_sup_num, &list_int));
        assert!(is_castable(&h, &list_num, &list_sup_int));
        assert!(!is_castable(&h, &list_ext_num, &list_ext_str));
        assert!(!is_castable(&h, &list_sup_num, &list_ext_str));
        assert!(!is_castable(&h, &list_ext_str, &list_sup_num));
        assert!(!is_castable(&h, &list_nested_tv, &list_nested_set));
        assert!(!is_castable(&h, &list_nested_tv, &list_nested_str));
        assert!(!is_castable(&h, &list_arr_tv, &list_arr_str));
        assert!(!is_castable(&h, &list_nested_tv, &list_arr_str));
        assert!(!is_castable(&h, &list_tv, &list_ext_str));
    }

    #[test]
    fn test_common_superclass_and_lub() {
        let h = MockHierarchy::new();
        let int_c = Type::class("java/lang/Integer");
        let dbl_c = Type::class("java/lang/Double");
        let str_c = Type::class("java/lang/String");
        let ser = Type::class("java/io/Serializable");
        let list_sym = Symbol::intern("java/util/List");
        let list_str = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(str_c.clone())],
        ));
        let list_int = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(int_c.clone())],
        ));

        assert_eq!(common_superclass(&h, list_sym, list_sym), list_sym);
        assert_eq!(
            common_superclass(
                &h,
                Symbol::intern("java/lang/Integer"),
                Symbol::intern("java/lang/Double")
            ),
            Symbol::intern("java/lang/Number")
        );
        assert_eq!(
            common_superclass(&h, Symbol::intern("java/lang/Integer"), list_sym),
            Symbol::OBJECT
        );
        assert_eq!(lub(&h, &Type::Error, &str_c), str_c);
        assert_eq!(
            lub(
                &h,
                &Type::Primitive(PrimitiveKind::Boolean),
                &Type::Primitive(PrimitiveKind::Int)
            ),
            Type::object()
        );
        assert_eq!(
            lub(
                &h,
                &Type::Array(Arc::new(int_c.clone())),
                &Type::Array(Arc::new(dbl_c.clone()))
            ),
            Type::Array(Arc::new(lub(&h, &int_c, &dbl_c)))
        );
        let _ = lub(&h, &Type::Array(Arc::new(int_c)), &str_c);
        let _ = lub(
            &h,
            &Type::Intersection(Arc::from([list_str.clone(), ser])),
            &list_int,
        );
        let tv_list = Type::TypeVar(TypeVar {
            name: Symbol::intern("L"),
            owner: list_sym,
            upper_bound: Arc::new(list_str),
            lower_bound: None,
            capture_id: 0,
        });
        assert!(project_type_to_class(&h, &tv_list, list_sym).is_some());
        assert!(project_type_to_class(&h, &Type::Null, list_sym).is_none());
    }

    #[test]
    fn test_review_c8_h14_and_h15_captures() {
        // C8: common_superclass must terminate cleanly on cyclic hierarchies.
        struct CyclicHierarchy;
        impl TypeHierarchy for CyclicHierarchy {
            fn super_class_name(&self, internal_name: Symbol) -> Option<Symbol> {
                match internal_name.as_str() {
                    "A" => Some(Symbol::intern("B")),
                    "B" => Some(Symbol::intern("A")),
                    "C" => Some(Symbol::intern("D")),
                    "D" => Some(Symbol::intern("C")),
                    _ => None,
                }
            }
            fn interface_names(&self, _: Symbol) -> SmallVec<Symbol, 4> {
                SmallVec::new()
            }
            fn type_param_names(&self, _: Symbol) -> SmallVec<Symbol, 4> {
                SmallVec::new()
            }
            fn is_interface(&self, _: Symbol) -> bool {
                false
            }
            fn is_final(&self, _: Symbol) -> bool {
                false
            }
        }
        assert_eq!(
            common_superclass(&CyclicHierarchy, Symbol::intern("A"), Symbol::intern("C")),
            Symbol::OBJECT
        );
        let ab = common_superclass(&CyclicHierarchy, Symbol::intern("A"), Symbol::intern("B"));
        assert!(ab == Symbol::intern("A") || ab == Symbol::intern("B"));

        let mut h = MockHierarchy::new();
        let int_c = Type::class("java/lang/Integer");
        let list_sym = Symbol::intern("java/util/List");

        // H14: CAP#B <: CAP#A when CAP#B.upper_bound == CAP#A even though CAP#A has a lower_bound.
        let cap_a = Type::TypeVar(TypeVar {
            name: Symbol::intern("CAP#1"),
            owner: list_sym,
            upper_bound: Arc::new(Type::object()),
            lower_bound: Some(Arc::new(int_c)),
            capture_id: TypeVar::next_capture_id(),
        });
        let cap_b = Type::TypeVar(TypeVar {
            name: Symbol::intern("CAP#2"),
            owner: list_sym,
            upper_bound: Arc::new(cap_a.clone()),
            lower_bound: None,
            capture_id: TypeVar::next_capture_id(),
        });
        assert!(is_subtype(&h, &cap_b, &cap_a));

        // H15: project_supertype preserves shared capture identity for Same<?> -> BiBox<CAP#1, CAP#1>.
        let bibox = Symbol::intern("BiBox");
        let same = Symbol::intern("Same");
        let t_sym = Symbol::intern("T");
        h.supers.insert(bibox, Symbol::OBJECT);
        h.tparams.insert(
            bibox,
            SmallVec::from([Symbol::intern("A"), Symbol::intern("B")]),
        );
        h.supers.insert(same, bibox);
        h.tparams.insert(same, SmallVec::from([t_sym]));
        let tv_t = Type::TypeVar(TypeVar {
            name: t_sym,
            owner: same,
            upper_bound: Arc::new(Type::object()),
            lower_bound: None,
            capture_id: 0,
        });
        h.super_types.insert(
            same,
            Type::Class(ClassType::parameterized(
                bibox,
                vec![TypeArg::Exact(tv_t.clone()), TypeArg::Exact(tv_t)],
            )),
        );
        let same_wild = ClassType::parameterized(same, vec![TypeArg::unbounded()]);
        let proj = project_supertype(&h, &same_wild, bibox);
        assert!(proj.is_some());
        if let Some(ct) = proj {
            assert_eq!(ct.args.len(), 2);
            assert_eq!(ct.args.first(), ct.args.get(1));
            assert!(matches!(
                ct.args.first(),
                Some(TypeArg::Exact(Type::TypeVar(tv))) if tv.capture_id != 0
            ));
        }
    }

    #[test]
    fn test_review_h16_lub() {
        let h = MockHierarchy::new();
        let num = Type::class("java/lang/Number");
        let int_c = Type::class("java/lang/Integer");
        let str_c = Type::class("java/lang/String");
        let list_sym = Symbol::intern("java/util/List");

        // H16a: lub collects secondary Intersection bounds inside TypeVar.upper_bound.
        let list_str = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(str_c)],
        ));
        let list_int = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(int_c.clone())],
        ));
        let tv_inter = Type::TypeVar(TypeVar {
            name: Symbol::intern("V"),
            owner: Symbol::EMPTY,
            upper_bound: Arc::new(Type::Intersection(Arc::from([
                Type::object(),
                list_str.clone(),
            ]))),
            lower_bound: None,
            capture_id: 0,
        });
        let lub_inter = lub(&h, &tv_inter, &list_int);
        assert!(
            is_subtype(
                &h,
                &lub_inter,
                &Type::Class(ClassType::parameterized(
                    list_sym,
                    vec![TypeArg::unbounded()]
                ))
            ),
            "expected lub(T extends Object & List<String>, List<Integer>) <: List<?>, got {lub_inter}"
        );

        // H16b: lub lcta for ? super A + ? super B and Exact(A) + ? super B.
        let list_sup_int = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(int_c)),
            }],
        ));
        let list_sup_num = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(num)),
            }],
        ));
        assert_eq!(lub(&h, &list_sup_int, &list_sup_num), list_sup_int);
        assert_eq!(lub(&h, &list_int, &list_sup_num), list_sup_int);
        assert_eq!(
            lub(&h, &list_str, &list_sup_int),
            Type::Class(ClassType::parameterized(
                list_sym,
                vec![TypeArg::unbounded()]
            ))
        );
    }

    #[test]
    fn test_review_item13b_wildcard_bounds() {
        struct DepBoundHierarchy;
        impl TypeHierarchy for DepBoundHierarchy {
            fn super_class_name(&self, internal_name: Symbol) -> Option<Symbol> {
                match internal_name.as_str() {
                    "java/lang/Integer" => Some(Symbol::intern("java/lang/Number")),
                    "java/lang/Number" | "Pair" => Some(Symbol::OBJECT),
                    _ => None,
                }
            }
            fn interface_names(&self, _: Symbol) -> SmallVec<Symbol, 4> {
                SmallVec::new()
            }
            fn type_param_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
                if internal_name.as_str() == "Pair" {
                    SmallVec::from([Symbol::intern("X"), Symbol::intern("Y")])
                } else {
                    SmallVec::new()
                }
            }
            fn type_param_bounds(&self, internal_name: Symbol) -> SmallVec<Type, 4> {
                if internal_name.as_str() == "Pair" {
                    let x_tv = Type::TypeVar(TypeVar {
                        name: Symbol::intern("X"),
                        owner: internal_name,
                        upper_bound: Arc::new(Type::object()),
                        lower_bound: None,
                        capture_id: 0,
                    });
                    SmallVec::from([Type::object(), x_tv])
                } else {
                    SmallVec::new()
                }
            }
            fn is_interface(&self, _: Symbol) -> bool {
                false
            }
            fn is_final(&self, _: Symbol) -> bool {
                false
            }
        }

        let h = MockHierarchy::new();
        let num = Type::class("java/lang/Number");
        let list_sym = Symbol::intern("java/util/List");

        // Item 13b: nested List<?> vs List<? extends Object> are not provably distinct.
        let list_wild = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::unbounded()],
        ));
        let list_ext_obj = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: Some(Arc::new(Type::object())),
                lower: None,
            }],
        ));
        let nested_a = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(list_wild)],
        ));
        let nested_b = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(list_ext_obj)],
        ));
        assert!(is_castable(&h, &nested_a, &nested_b));

        // Item 13b: is_subtype substitutes dependent type-param bounds for unbounded wildcards.
        let pair_sym = Symbol::intern("Pair");
        let pair_wild = Type::Class(ClassType::parameterized(
            pair_sym,
            vec![TypeArg::Exact(num.clone()), TypeArg::unbounded()],
        ));
        let pair_ext_num = Type::Class(ClassType::parameterized(
            pair_sym,
            vec![
                TypeArg::Exact(num.clone()),
                TypeArg::Wildcard {
                    upper: Some(Arc::new(num)),
                    lower: None,
                },
            ],
        ));
        assert!(is_subtype(&DepBoundHierarchy, &pair_wild, &pair_ext_num));

        // Exercise DepBoundHierarchy unused trait methods directly
        let _ = is_erased_subtype(
            &DepBoundHierarchy,
            Symbol::intern("java/lang/Integer"),
            Symbol::OBJECT,
        );
        assert!(!DepBoundHierarchy.is_interface(Symbol::OBJECT));
        assert!(!DepBoundHierarchy.is_final(Symbol::OBJECT));
        assert!(DepBoundHierarchy.interface_names(Symbol::OBJECT).is_empty());
        assert!(
            DepBoundHierarchy
                .type_param_names(Symbol::OBJECT)
                .is_empty()
        );
        assert!(
            DepBoundHierarchy
                .type_param_bounds(Symbol::OBJECT)
                .is_empty()
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises glb, lcta, and castability edge cases in one unit test"
    )]
    fn test_hierarchy_edge_cases_glb_lcta_jls_equiv_and_castable() {
        let h = MockHierarchy::new();
        let num = Type::class("java/lang/Number");
        let int_c = Type::class("java/lang/Integer");
        let str_c = Type::string();
        let list_sym = Symbol::intern("java/util/List");
        let ser = Type::class("java/io/Serializable");
        let cmp = Type::class("java/lang/Comparable");

        // glb_pair with nested Intersection, Object, Error, and subtype collapse
        let inter_ser = Type::Intersection(Arc::from([ser.clone(), cmp.clone()]));
        assert_eq!(glb_pair(&h, &Type::object(), &Type::Error), Type::object());
        assert_eq!(glb_pair(&h, &num, &int_c), int_c);
        assert!(matches!(
            glb_pair(&h, &inter_ser, &num),
            Type::Intersection(_)
        ));

        // lub on primitives and unrelated types
        assert_eq!(
            lub(
                &h,
                &Type::Primitive(PrimitiveKind::Int),
                &Type::Primitive(PrimitiveKind::Long)
            ),
            Type::Primitive(PrimitiveKind::Long)
        );
        assert_eq!(
            lub(
                &h,
                &Type::Primitive(PrimitiveKind::Boolean),
                &Type::Primitive(PrimitiveKind::Int)
            ),
            Type::object()
        );

        // is_castable on Intersection target, Array with Error, raw/unbounded wildcards, and owner args
        assert!(is_castable(&h, &inter_ser, &Type::object()));
        assert!(is_castable(
            &h,
            &Type::Array(Arc::new(Type::Error)),
            &Type::Array(Arc::new(str_c.clone()))
        ));
        let outer_wild =
            ClassType::parameterized(Symbol::intern("Outer"), vec![TypeArg::unbounded()]);
        let inner_owned = Type::Class(
            ClassType::parameterized(Symbol::intern("Outer$Inner"), vec![TypeArg::unbounded()])
                .with_owner(outer_wild),
        );
        assert!(is_castable(&h, &inner_owned, &Type::class("Outer$Inner")));

        // LCTA with captured TypeVars (lower_bound = Some(Null), lower_bound = Some(Int), upper_bound != Object)
        let cap_unbounded = TypeArg::Exact(Type::TypeVar(TypeVar {
            name: Symbol::intern("T"),
            owner: list_sym,
            upper_bound: Arc::new(Type::object()),
            lower_bound: Some(Arc::new(Type::Null)),
            capture_id: 101,
        }));
        let cap_ext_num = TypeArg::Exact(Type::TypeVar(TypeVar {
            name: Symbol::intern("T"),
            owner: list_sym,
            upper_bound: Arc::new(num.clone()),
            lower_bound: Some(Arc::new(Type::Null)),
            capture_id: 102,
        }));
        let cap_sup_int = TypeArg::Exact(Type::TypeVar(TypeVar {
            name: Symbol::intern("T"),
            owner: list_sym,
            upper_bound: Arc::new(Type::object()),
            lower_bound: Some(Arc::new(int_c)),
            capture_id: 103,
        }));
        let l1 = Type::Class(ClassType::parameterized(list_sym, vec![cap_unbounded]));
        let l2 = Type::Class(ClassType::parameterized(list_sym, vec![cap_ext_num]));
        let l3 = Type::Class(ClassType::parameterized(list_sym, vec![cap_sup_int]));
        let l_ext_obj = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: Some(Arc::new(Type::object())),
                lower: None,
            }],
        ));
        let l_ext_ser = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: Some(Arc::new(ser.clone())),
                lower: None,
            }],
        ));
        let l_sup_ser = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(ser)),
            }],
        ));
        let l_sup_cmp = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(cmp)),
            }],
        ));
        let _ = lub(&h, &l1, &l2);
        let _ = lub(&h, &l2, &l3);
        let _ = lub(&h, &l3, &l_sup_ser);
        let _ = lub(&h, &l_sup_ser, &l_sup_cmp);
        let _ = lub(&h, &l_ext_obj, &l_ext_ser);
        let _ = lub(&h, &l_ext_ser, &l_sup_ser);

        // same_type_jls_equiv / provably distinct on arrays, intersections, owners, ? super Object
        let arr_str = Type::Array(Arc::new(str_c));
        let arr_num = Type::Array(Arc::new(num));
        let list_arr_s = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(arr_str)],
        ));
        let list_arr_n = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(arr_num)],
        ));
        assert!(!is_castable(&h, &list_arr_s, &list_arr_n));
        let list_sup_obj = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(Type::object())),
            }],
        ));
        let list_obj = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(Type::object())],
        ));
        let list_of_sup_obj = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(list_sup_obj)],
        ));
        let list_of_obj = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(list_obj)],
        ));
        assert!(is_castable(&h, &list_of_sup_obj, &list_of_obj));
        let list_inter_a = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(inter_ser.clone())],
        ));
        let list_inter_b = Type::Class(ClassType::parameterized(
            list_sym,
            vec![TypeArg::Exact(inter_ser)],
        ));
        assert!(is_castable(&h, &list_inter_a, &list_inter_b));
    }
}
