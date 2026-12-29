use crate::ast::PrimitiveKind;
use crate::classpath::signature::{SigType, SigTypeArg};
use crate::intern::Symbol;
use ahash::AHashMap;
use std::fmt::{self, Display, Formatter};
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

/// Dense handle to an arena-allocated / interned semantic [`Type`] (`Copy`, 4 bytes, `O(1)` equality & hashing).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TypeId(pub u32);

impl TypeId {
    /// Pre-interned `Type::Error` sentinel.
    pub const ERROR: Self = Self(0);
    /// Pre-interned `void`.
    pub const VOID: Self = Self(1);
    /// Pre-interned `<null>`.
    pub const NULL: Self = Self(2);
    /// Pre-interned `boolean`.
    pub const BOOLEAN: Self = Self(3);
    /// Pre-interned `byte`.
    pub const BYTE: Self = Self(4);
    /// Pre-interned `short`.
    pub const SHORT: Self = Self(5);
    /// Pre-interned `char`.
    pub const CHAR: Self = Self(6);
    /// Pre-interned `int`.
    pub const INT: Self = Self(7);
    /// Pre-interned `long`.
    pub const LONG: Self = Self(8);
    /// Pre-interned `float`.
    pub const FLOAT: Self = Self(9);
    /// Pre-interned `double`.
    pub const DOUBLE: Self = Self(10);
    /// Pre-interned `java.lang.Object`.
    pub const OBJECT: Self = Self(11);
    /// Pre-interned `java.lang.String`.
    pub const STRING: Self = Self(12);

    /// Return the underlying arena index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Flat contiguous arena storing deduplicated semantic [`Type`] values indexed by [`TypeId`].
///
/// Built-in primitives, `void`, `null`, `Error`, `java.lang.Object`, and `java.lang.String` are
/// pre-populated at fixed [`TypeId`] slots for zero-hash, zero-allocation `O(1)` interning, and
/// non-generic class types are deduplicated via an `O(1)` [`Symbol`]-keyed side table.
#[derive(Clone, Debug)]
pub struct TypeArena {
    types: Vec<Type>,
    simple_classes: AHashMap<Symbol, TypeId>,
    index: AHashMap<Type, TypeId>,
}

impl Default for TypeArena {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeArena {
    /// Construct a new [`TypeArena`] pre-seeded with built-in primitive and core `java.lang` types.
    #[must_use]
    pub fn new() -> Self {
        let types = vec![
            Type::Error,
            Type::Void,
            Type::Null,
            Type::Primitive(PrimitiveKind::Boolean),
            Type::Primitive(PrimitiveKind::Byte),
            Type::Primitive(PrimitiveKind::Short),
            Type::Primitive(PrimitiveKind::Char),
            Type::Primitive(PrimitiveKind::Int),
            Type::Primitive(PrimitiveKind::Long),
            Type::Primitive(PrimitiveKind::Float),
            Type::Primitive(PrimitiveKind::Double),
            Type::object(),
            Type::string(),
        ];
        Self {
            types,
            simple_classes: AHashMap::new(),
            index: AHashMap::new(),
        }
    }

    /// Intern `ty` in the arena and return its dense [`TypeId`].
    pub fn intern(&mut self, ty: Type) -> TypeId {
        match &ty {
            Type::Error => return TypeId::ERROR,
            Type::Void => return TypeId::VOID,
            Type::Null => return TypeId::NULL,
            Type::Primitive(p) => {
                return match p {
                    PrimitiveKind::Boolean => TypeId::BOOLEAN,
                    PrimitiveKind::Byte => TypeId::BYTE,
                    PrimitiveKind::Short => TypeId::SHORT,
                    PrimitiveKind::Char => TypeId::CHAR,
                    PrimitiveKind::Int => TypeId::INT,
                    PrimitiveKind::Long => TypeId::LONG,
                    PrimitiveKind::Float => TypeId::FLOAT,
                    PrimitiveKind::Double => TypeId::DOUBLE,
                };
            }
            Type::Class(ct) if ct.args.is_empty() && !ct.is_raw && ct.owner.is_none() => {
                if ct.internal_name == Symbol::OBJECT {
                    return TypeId::OBJECT;
                }
                if ct.internal_name == Symbol::STRING {
                    return TypeId::STRING;
                }
                if let Some(&id) = self.simple_classes.get(&ct.internal_name) {
                    return id;
                }
                let sym = ct.internal_name;
                let id = TypeId(u32::try_from(self.types.len()).unwrap_or(u32::MAX));
                self.types.push(ty);
                self.simple_classes.insert(sym, id);
                return id;
            }
            _ => {}
        }
        if ty.contains_type_var() {
            let id = TypeId(u32::try_from(self.types.len()).unwrap_or(u32::MAX));
            self.types.push(ty);
            return id;
        }
        if let Some(&id) = self.index.get(&ty) {
            return id;
        }
        let id = TypeId(u32::try_from(self.types.len()).unwrap_or(u32::MAX));
        self.types.push(ty.clone());
        self.index.insert(ty, id);
        id
    }

    /// Look up the [`Type`] referenced by `id` in `O(1)`.
    #[must_use]
    pub fn get(&self, id: TypeId) -> &Type {
        self.types.get(id.index()).unwrap_or(&Type::Error)
    }

    /// Return the total number of distinct types stored in this arena.
    #[must_use]
    pub fn len(&self) -> usize {
        self.types.len()
    }

    /// Return `true` if no types beyond built-ins have been interned.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.types.len() <= 13
    }
}

/// Shared, zero-alloc-when-empty slice of generic [`TypeArg`]s.
///
/// Non-generic and raw classes store `None` (zero heap allocations and zero atomic operations on
/// clone/drop). Parameterized classes share an immutable `Arc<[TypeArg]>` with `O(1)` cloning and
/// pointer-equality fast paths.
#[derive(Clone, Debug, Default)]
pub struct TypeArgs(Option<Arc<[TypeArg]>>);

impl TypeArgs {
    /// Empty generic type argument list (zero allocations).
    pub const EMPTY: Self = Self(None);

    /// Construct from a `Vec<TypeArg>`, storing `None` when empty.
    #[must_use]
    pub fn from_vec(args: Vec<TypeArg>) -> Self {
        if args.is_empty() {
            Self(None)
        } else {
            Self(Some(Arc::from(args)))
        }
    }

    /// Borrow the underlying slice of type arguments.
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[TypeArg] {
        self.0.as_deref().unwrap_or(&[])
    }

    /// Clear all type arguments (converting to empty).
    pub fn clear(&mut self) {
        self.0 = None;
    }
}

impl Deref for TypeArgs {
    type Target = [TypeArg];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl PartialEq for TypeArgs {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.as_ref() == b.as_ref(),
            _ => false,
        }
    }
}

impl Eq for TypeArgs {}

impl Hash for TypeArgs {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl From<Vec<TypeArg>> for TypeArgs {
    #[inline]
    fn from(args: Vec<TypeArg>) -> Self {
        Self::from_vec(args)
    }
}

impl FromIterator<TypeArg> for TypeArgs {
    fn from_iter<T: IntoIterator<Item = TypeArg>>(iter: T) -> Self {
        let vec: Vec<TypeArg> = iter.into_iter().collect();
        Self::from_vec(vec)
    }
}

impl<'a> IntoIterator for &'a TypeArgs {
    type Item = &'a TypeArg;
    type IntoIter = std::slice::Iter<'a, TypeArg>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

/// Canonical JVM / Java semantic type.
#[derive(Clone, Debug, Eq, Hash)]
#[expect(
    clippy::derived_hash_with_manual_eq,
    reason = "PartialEq is identical to structural equality with an Arc::ptr_eq fast path"
)]
pub enum Type {
    /// Primitive type (`boolean`, `byte`, `short`, `int`, `long`, `char`, `float`, `double`).
    Primitive(PrimitiveKind),
    /// `void`.
    Void,
    /// The null type (`null` literal).
    Null,
    /// Class, interface, enum, annotation, or record type (optionally parameterized or raw).
    Class(ClassType),
    /// Type variable (`T`).
    TypeVar(TypeVar),
    /// Array type (`T[]`).
    Array(Arc<Self>),
    /// Intersection type (`A & B`).
    Intersection(Arc<[Self]>),
    /// Error recovery sentinel type (assignable to/from everything to prevent cascading errors).
    Error,
}

impl PartialEq for Type {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Primitive(a), Self::Primitive(b)) => a == b,
            (Self::Void, Self::Void) | (Self::Null, Self::Null) | (Self::Error, Self::Error) => {
                true
            }
            (Self::Class(a), Self::Class(b)) => a == b,
            (Self::TypeVar(a), Self::TypeVar(b)) => a == b,
            (Self::Array(a), Self::Array(b)) => Arc::ptr_eq(a, b) || a == b,
            (Self::Intersection(a), Self::Intersection(b)) => {
                Arc::ptr_eq(a, b) || a.as_ref() == b.as_ref()
            }
            _ => false,
        }
    }
}

/// A class or interface type with optional generic type arguments.
#[derive(Clone, Debug, Eq, Hash)]
#[expect(
    clippy::derived_hash_with_manual_eq,
    reason = "PartialEq is identical to structural equality with an Arc::ptr_eq fast path"
)]
pub struct ClassType {
    /// Interned JVM internal name (e.g., `"java/util/List"`, `"java/util/Map$Entry"`).
    pub internal_name: Symbol,
    /// Type arguments (empty for non-generic or raw types).
    pub args: TypeArgs,
    /// `true` if this is explicitly a raw use of a generic class (suppresses generic substitution).
    pub is_raw: bool,
    /// Enclosing outer class type when this is a non-static inner class of a parameterized outer class
    /// (e.g. `ClassSpecializer<T, K, S>.SpeciesData` or `AbstractClassLoaderValue<CLV, V>.Sub<K>`).
    pub owner: Option<Arc<Self>>,
}

impl PartialEq for ClassType {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.internal_name == other.internal_name
            && self.is_raw == other.is_raw
            && self.args == other.args
            && match (&self.owner, &other.owner) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                _ => false,
            }
    }
}

impl ClassType {
    /// Construct a simple non-parameterized class type from an already-interned [`Symbol`].
    #[inline]
    #[must_use]
    pub const fn simple_sym(internal_name: Symbol) -> Self {
        Self {
            internal_name,
            args: TypeArgs::EMPTY,
            is_raw: false,
            owner: None,
        }
    }

    /// Construct a simple non-parameterized class type.
    #[inline]
    #[must_use]
    pub fn simple(internal_name: impl Into<Symbol>) -> Self {
        Self::simple_sym(internal_name.into())
    }

    /// Construct a parameterized class type.
    #[inline]
    #[must_use]
    pub fn parameterized(internal_name: impl Into<Symbol>, args: impl Into<TypeArgs>) -> Self {
        Self {
            internal_name: internal_name.into(),
            args: args.into(),
            is_raw: false,
            owner: None,
        }
    }

    /// Construct a raw class type from an already-interned [`Symbol`].
    #[inline]
    #[must_use]
    pub const fn raw_sym(internal_name: Symbol) -> Self {
        Self {
            internal_name,
            args: TypeArgs::EMPTY,
            is_raw: true,
            owner: None,
        }
    }

    /// Construct a raw class type.
    #[inline]
    #[must_use]
    pub fn raw(internal_name: impl Into<Symbol>) -> Self {
        Self::raw_sym(internal_name.into())
    }

    /// Attach an enclosing outer class type (for non-static inner classes of parameterized outer classes).
    #[must_use]
    pub fn with_owner(mut self, owner: Self) -> Self {
        self.owner = Some(Arc::new(owner));
        self
    }

    /// Return `true` if any type argument or enclosing owner contains a [`TypeVar`].
    #[must_use]
    pub fn contains_type_var(&self) -> bool {
        self.args.iter().any(|a| match a {
            TypeArg::Exact(t) => t.contains_type_var(),
            TypeArg::Wildcard { upper, lower } => {
                upper.as_deref().is_some_and(Type::contains_type_var)
                    || lower.as_deref().is_some_and(Type::contains_type_var)
            }
        }) || self.owner.as_deref().is_some_and(Self::contains_type_var)
    }

    /// Return `true` if any type argument or enclosing owner contains [`Type::Error`].
    #[must_use]
    pub fn contains_error(&self) -> bool {
        self.args.iter().any(TypeArg::contains_error)
            || self.owner.as_deref().is_some_and(Self::contains_error)
    }

    /// Substitute type variables within this class type's type arguments and enclosing owner.
    #[must_use]
    pub fn substitute(&self, map: &AHashMap<Symbol, Type>) -> Self {
        if map.is_empty()
            || (self.args.is_empty() && self.owner.is_none())
            || !self.contains_type_var()
        {
            return self.clone();
        }
        Self {
            internal_name: self.internal_name,
            args: self.args.iter().map(|a| a.substitute(map)).collect(),
            is_raw: self.is_raw,
            owner: self.owner.as_ref().map(|o| Arc::new(o.substitute(map))),
        }
    }
}

/// Generic type argument (`T`, `?`, `? extends T`, `? super T`).
#[derive(Clone, Debug, Eq, Hash)]
#[expect(
    clippy::derived_hash_with_manual_eq,
    reason = "PartialEq is identical to structural equality with an Arc::ptr_eq fast path"
)]
pub enum TypeArg {
    /// Exact type `T`.
    Exact(Type),
    /// Wildcard (`?`, `? extends U`, `? super L`).
    Wildcard {
        /// Optional upper bound (`? extends U`).
        upper: Option<Arc<Type>>,
        /// Optional lower bound (`? super L`).
        lower: Option<Arc<Type>>,
    },
}

impl PartialEq for TypeArg {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Exact(a), Self::Exact(b)) => a == b,
            (
                Self::Wildcard {
                    upper: ua,
                    lower: la,
                },
                Self::Wildcard {
                    upper: ub,
                    lower: lb,
                },
            ) => {
                let u_eq = match (ua, ub) {
                    (None, None) => true,
                    (Some(x), Some(y)) => Arc::ptr_eq(x, y) || x == y,
                    _ => false,
                };
                let l_eq = match (la, lb) {
                    (None, None) => true,
                    (Some(x), Some(y)) => Arc::ptr_eq(x, y) || x == y,
                    _ => false,
                };
                u_eq && l_eq
            }
            _ => false,
        }
    }
}

impl TypeArg {
    /// Return `true` if this type argument contains [`Type::Error`].
    #[must_use]
    pub fn contains_error(&self) -> bool {
        match self {
            Self::Exact(t) => t.contains_error(),
            Self::Wildcard { upper, lower } => {
                upper.as_deref().is_some_and(Type::contains_error)
                    || lower.as_deref().is_some_and(Type::contains_error)
            }
        }
    }

    /// Unbounded wildcard `?`.
    #[must_use]
    pub const fn unbounded() -> Self {
        Self::Wildcard {
            upper: None,
            lower: None,
        }
    }

    /// Substitute type variables within this type argument.
    #[must_use]
    pub fn substitute(&self, map: &AHashMap<Symbol, Type>) -> Self {
        match self {
            Self::Exact(t) => Self::Exact(t.substitute(map)),
            Self::Wildcard { upper, lower } => Self::Wildcard {
                upper: upper.as_ref().map(|u| Arc::new(u.substitute(map))),
                lower: lower.as_ref().map(|l| Arc::new(l.substitute(map))),
            },
        }
    }

    /// Format as a JVMS §4.7.9 type argument signature.
    #[must_use]
    pub fn generic_signature(&self) -> String {
        match self {
            Self::Exact(t) => t.generic_signature(),
            Self::Wildcard {
                upper: None,
                lower: None,
            } => "*".to_string(),
            Self::Wildcard { upper: Some(u), .. } => format!("+{}", u.generic_signature()),
            Self::Wildcard { lower: Some(l), .. } => format!("-{}", l.generic_signature()),
        }
    }

    /// Extract the upper bound type of this argument (for member access / capture projection).
    #[must_use]
    pub fn upper_bound(&self) -> Type {
        match self {
            Self::Exact(t) => t.clone(),
            Self::Wildcard { upper: Some(u), .. } => (**u).clone(),
            Self::Wildcard { upper: None, .. } => Type::object(),
        }
    }
}

/// A generic type variable (`T`).
///
/// Equality and hashing compare identity (`name`, `owner`) rather than `upper_bound` so
/// F-bounded recursive type variables (`<E extends Enum<E>>`) compare equal across unfoldings.
#[derive(Clone, Debug)]
pub struct TypeVar {
    /// Interned simple name (`"T"`, `"E"`, `"K"`).
    pub name: Symbol,
    /// Interned owning class or method key (for disambiguation; [`Symbol::EMPTY`] if unscoped).
    pub owner: Symbol,
    /// Upper bound (defaults to `java/lang/Object`; may be an `Intersection`).
    pub upper_bound: Arc<Type>,
    /// Fresh identity and lower bound for a wildcard capture (null for unbounded wildcards).
    pub lower_bound: Option<Arc<Type>>,
    /// Monotonic capture identity (`0` for declared type parameters; non-zero for wildcard captures).
    pub capture_id: u64,
}

impl TypeVar {
    /// Allocate a fresh monotonic capture variable identity (always non-zero).
    #[inline]
    #[must_use]
    pub fn next_capture_id() -> u64 {
        use portable_atomic::{AtomicU64, Ordering};
        static NEXT_CAPTURE_ID: AtomicU64 = AtomicU64::new(1);
        NEXT_CAPTURE_ID.fetch_add(1, Ordering::Relaxed)
    }
}

impl PartialEq for TypeVar {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        if self.capture_id != 0 || other.capture_id != 0 {
            return self.capture_id == other.capture_id;
        }
        self.name == other.name
            && self.owner == other.owner
            && match (&self.lower_bound, &other.lower_bound) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

impl Eq for TypeVar {}

impl Hash for TypeVar {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        if self.capture_id != 0 {
            self.capture_id.hash(state);
            return;
        }
        0u64.hash(state);
        self.name.hash(state);
        self.owner.hash(state);
        self.lower_bound.as_ref().map(Arc::as_ptr).hash(state);
    }
}

impl Type {
    /// `java.lang.Object`
    #[inline]
    #[must_use]
    pub const fn object() -> Self {
        Self::Class(ClassType::simple_sym(Symbol::OBJECT))
    }

    /// `java.lang.String`
    #[inline]
    #[must_use]
    pub const fn string() -> Self {
        Self::Class(ClassType::simple_sym(Symbol::STRING))
    }

    /// `java.lang.Class` (raw)
    #[inline]
    #[must_use]
    pub const fn class_raw() -> Self {
        Self::Class(ClassType::raw_sym(Symbol::CLASS))
    }

    /// `java.lang.Class<T>`
    #[must_use]
    pub fn class_of(arg: &Self) -> Self {
        Self::Class(ClassType::parameterized(
            Symbol::CLASS,
            vec![TypeArg::Exact(arg.boxed())],
        ))
    }

    /// `java.lang.Throwable`
    #[inline]
    #[must_use]
    pub const fn throwable() -> Self {
        Self::Class(ClassType::simple_sym(Symbol::THROWABLE))
    }

    /// `java.lang.RuntimeException`
    #[inline]
    #[must_use]
    pub const fn runtime_exception() -> Self {
        Self::Class(ClassType::simple_sym(Symbol::RUNTIME_EXCEPTION))
    }

    /// `java.lang.Error`
    #[inline]
    #[must_use]
    pub const fn java_error() -> Self {
        Self::Class(ClassType::simple_sym(Symbol::JAVA_ERROR))
    }

    /// Convenience constructor for a non-generic class type from an already-interned [`Symbol`].
    #[inline]
    #[must_use]
    pub const fn class_sym(internal_name: Symbol) -> Self {
        Self::Class(ClassType::simple_sym(internal_name))
    }

    /// Convenience constructor for a non-generic class type.
    #[inline]
    #[must_use]
    pub fn class(internal_name: impl Into<Symbol>) -> Self {
        Self::Class(ClassType::simple(internal_name))
    }

    /// Return `true` if this is a primitive type.
    #[must_use]
    pub const fn is_primitive(&self) -> bool {
        matches!(self, Self::Primitive(_))
    }

    /// Return `true` if this is a reference type (class, array, type var, intersection, or null).
    #[must_use]
    pub const fn is_reference(&self) -> bool {
        matches!(
            self,
            Self::Class(_) | Self::Array(_) | Self::TypeVar(_) | Self::Intersection(_) | Self::Null
        )
    }

    /// Return `true` if this is `boolean`.
    #[must_use]
    pub const fn is_boolean(&self) -> bool {
        matches!(self, Self::Primitive(PrimitiveKind::Boolean))
    }

    /// Return `true` if this is a numeric primitive (`byte`, `short`, `char`, `int`, `long`, `float`, `double`).
    #[must_use]
    pub const fn is_numeric(&self) -> bool {
        matches!(
            self,
            Self::Primitive(
                PrimitiveKind::Byte
                    | PrimitiveKind::Short
                    | PrimitiveKind::Char
                    | PrimitiveKind::Int
                    | PrimitiveKind::Long
                    | PrimitiveKind::Float
                    | PrimitiveKind::Double
            )
        )
    }

    /// Return `true` if this is an integral primitive (`byte`, `short`, `char`, `int`, `long`).
    #[must_use]
    pub const fn is_integral(&self) -> bool {
        matches!(
            self,
            Self::Primitive(
                PrimitiveKind::Byte
                    | PrimitiveKind::Short
                    | PrimitiveKind::Char
                    | PrimitiveKind::Int
                    | PrimitiveKind::Long
            )
        )
    }

    /// Return `true` if this is a floating-point primitive (`float`, `double`).
    #[must_use]
    pub const fn is_floating(&self) -> bool {
        matches!(
            self,
            Self::Primitive(PrimitiveKind::Float | PrimitiveKind::Double)
        )
    }

    /// Return `true` if this is `java/lang/String`.
    #[inline]
    #[must_use]
    pub const fn is_string(&self) -> bool {
        matches!(self, Self::Class(c) if c.internal_name.0 == Symbol::STRING.0)
    }

    /// Return `true` if this is `java/lang/Object`.
    #[inline]
    #[must_use]
    pub const fn is_object(&self) -> bool {
        matches!(self, Self::Class(c) if c.internal_name.0 == Symbol::OBJECT.0)
    }

    /// Return `true` if this is the error sentinel type.
    #[must_use]
    pub const fn is_error(&self) -> bool {
        matches!(self, Self::Error)
    }

    /// Return `true` if this type or any nested component (array element, generic type argument,
    /// wildcard bound, enclosing owner, intersection bound, or type-variable bound) is [`Self::Error`].
    #[must_use]
    pub fn contains_error(&self) -> bool {
        match self {
            Self::Error => true,
            Self::Array(elem) => elem.contains_error(),
            Self::Class(c) => c.contains_error(),
            Self::Intersection(bounds) => bounds.iter().any(Self::contains_error),
            Self::TypeVar(tv) => {
                tv.upper_bound.contains_error()
                    || tv.lower_bound.as_deref().is_some_and(Self::contains_error)
            }
            Self::Primitive(_) | Self::Void | Self::Null => false,
        }
    }

    /// Return `true` if this type or any nested component contains a [`TypeVar`].
    ///
    /// Because [`TypeVar`]'s `PartialEq`/`Hash` intentionally ignore `upper_bound` (for
    /// F-bounded recursion), types containing `TypeVar`s must not be hash-deduplicated in
    /// [`TypeArena`] across distinct method scopes that share a parameter name (e.g. `T`).
    #[must_use]
    pub fn contains_type_var(&self) -> bool {
        match self {
            Self::TypeVar(_) => true,
            Self::Class(c) => c.contains_type_var(),
            Self::Array(elem) => elem.contains_type_var(),
            Self::Intersection(bounds) => bounds.iter().any(Self::contains_type_var),
            Self::Primitive(_) | Self::Void | Self::Null | Self::Error => false,
        }
    }

    /// JVM stack/local variable slot count (`0` for `void`, `2` for `long`/`double`, `1` otherwise).
    #[must_use]
    pub const fn slot_size(&self) -> u16 {
        match self {
            Self::Void => 0,
            Self::Primitive(PrimitiveKind::Long | PrimitiveKind::Double) => 2,
            _ => 1,
        }
    }

    /// Box a primitive type to its wrapper class (e.g., `int` -> `java/lang/Integer`); returns non-primitives unchanged.
    #[inline]
    #[must_use]
    pub fn boxed(&self) -> Self {
        match self {
            Self::Primitive(p) => Self::class_sym(boxed_internal_symbol(*p)),
            other => other.clone(),
        }
    }

    /// Unbox a wrapper class (`java/lang/Integer` -> `Some(PrimitiveKind::Int)`).
    #[inline]
    #[must_use]
    pub fn unboxed(&self) -> Option<PrimitiveKind> {
        match self {
            Self::Class(c) => unboxed_primitive_sym(c.internal_name),
            Self::TypeVar(tv) => tv.upper_bound.unboxed(),
            Self::Intersection(bounds) => bounds.iter().find_map(Self::unboxed),
            _ => None,
        }
    }

    /// Return `true` if `self` is already completely erased (so [`Self::erasure`] can clone
    /// without allocating new `Arc` nodes for arrays).
    #[must_use]
    fn is_already_erased(&self) -> bool {
        match self {
            Self::Primitive(_) | Self::Void | Self::Null | Self::Error => true,
            Self::Class(c) => c.args.is_empty() && !c.is_raw && c.owner.is_none(),
            Self::Array(elem) => elem.is_already_erased(),
            Self::TypeVar(_) | Self::Intersection(_) => false,
        }
    }

    /// Compute the JLS §4.6 type erasure.
    #[must_use]
    pub fn erasure(&self) -> Self {
        if self.is_already_erased() {
            return self.clone();
        }
        match self {
            Self::Primitive(_) | Self::Void | Self::Null | Self::Error => self.clone(),
            Self::Class(c) => Self::Class(ClassType::simple_sym(c.internal_name)),
            Self::TypeVar(tv) => tv.upper_bound.erasure(),
            Self::Array(elem) => Self::Array(Arc::new(elem.erasure())),
            Self::Intersection(bounds) => bounds.first().map_or_else(Self::object, Self::erasure),
        }
    }

    /// Append the erased JVM field/return descriptor (`I`, `Ljava/lang/String;`, `[I`, `V`) to `out`
    /// without intermediate `String` allocations.
    pub fn append_descriptor(&self, out: &mut String) {
        match self {
            Self::Primitive(PrimitiveKind::Boolean) => out.push('Z'),
            Self::Primitive(PrimitiveKind::Byte) => out.push('B'),
            Self::Primitive(PrimitiveKind::Short) => out.push('S'),
            Self::Primitive(PrimitiveKind::Char) => out.push('C'),
            Self::Primitive(PrimitiveKind::Int) => out.push('I'),
            Self::Primitive(PrimitiveKind::Long) => out.push('J'),
            Self::Primitive(PrimitiveKind::Float) => out.push('F'),
            Self::Primitive(PrimitiveKind::Double) => out.push('D'),
            Self::Void => out.push('V'),
            Self::Null | Self::Error => out.push_str("Ljava/lang/Object;"),
            Self::Class(c) => {
                out.push('L');
                out.push_str(c.internal_name.as_str());
                out.push(';');
            }
            Self::TypeVar(tv) => tv.upper_bound.append_descriptor(out),
            Self::Array(elem) => {
                out.push('[');
                elem.append_descriptor(out);
            }
            Self::Intersection(bounds) => {
                if let Some(first) = bounds.first() {
                    first.append_descriptor(out);
                } else {
                    out.push_str("Ljava/lang/Object;");
                }
            }
        }
    }

    /// Return the erased JVM field/return descriptor (`I`, `Ljava/lang/String;`, `[I`, `V`).
    #[must_use]
    pub fn descriptor(&self) -> String {
        match self {
            Self::Primitive(PrimitiveKind::Boolean) => "Z".to_string(),
            Self::Primitive(PrimitiveKind::Byte) => "B".to_string(),
            Self::Primitive(PrimitiveKind::Short) => "S".to_string(),
            Self::Primitive(PrimitiveKind::Char) => "C".to_string(),
            Self::Primitive(PrimitiveKind::Int) => "I".to_string(),
            Self::Primitive(PrimitiveKind::Long) => "J".to_string(),
            Self::Primitive(PrimitiveKind::Float) => "F".to_string(),
            Self::Primitive(PrimitiveKind::Double) => "D".to_string(),
            Self::Void => "V".to_string(),
            Self::Null | Self::Error => "Ljava/lang/Object;".to_string(),
            Self::Class(c) => {
                let s = c.internal_name.as_str();
                let mut out = String::with_capacity(s.len() + 2);
                out.push('L');
                out.push_str(s);
                out.push(';');
                out
            }
            Self::TypeVar(tv) => tv.upper_bound.descriptor(),
            Self::Array(_) => {
                let mut out = String::with_capacity(32);
                self.append_descriptor(&mut out);
                out
            }
            Self::Intersection(bounds) => bounds
                .first()
                .map_or_else(|| "Ljava/lang/Object;".to_string(), Self::descriptor),
        }
    }

    /// Return the erased JVM internal name as an interned [`Symbol`] (zero-alloc for classes/type vars).
    #[inline]
    #[must_use]
    pub fn internal_symbol(&self) -> Symbol {
        match self {
            Self::Class(c) => c.internal_name,
            Self::Array(elem) => {
                // Fast stack-buffer path for 1D primitive/class arrays (zero heap allocation).
                match elem.as_ref() {
                    Self::Primitive(PrimitiveKind::Boolean) => return Symbol::intern("[Z"),
                    Self::Primitive(PrimitiveKind::Byte) => return Symbol::intern("[B"),
                    Self::Primitive(PrimitiveKind::Short) => return Symbol::intern("[S"),
                    Self::Primitive(PrimitiveKind::Char) => return Symbol::intern("[C"),
                    Self::Primitive(PrimitiveKind::Int) => return Symbol::intern("[I"),
                    Self::Primitive(PrimitiveKind::Long) => return Symbol::intern("[J"),
                    Self::Primitive(PrimitiveKind::Float) => return Symbol::intern("[F"),
                    Self::Primitive(PrimitiveKind::Double) => return Symbol::intern("[D"),
                    Self::Class(c) => {
                        let name = c.internal_name.as_bytes();
                        let needed = 3 + name.len();
                        if needed <= 128 {
                            let mut buf = [0u8; 128];
                            let mut cursor = std::io::Cursor::new(&mut buf[..]);
                            let ok = std::io::Write::write_all(&mut cursor, b"[L").is_ok()
                                && std::io::Write::write_all(&mut cursor, name).is_ok()
                                && std::io::Write::write_all(&mut cursor, b";").is_ok();
                            if ok
                                && let Some(slice) = buf.get(..needed)
                                && let Ok(s) = std::str::from_utf8(slice)
                            {
                                return Symbol::intern(s);
                            }
                        }
                    }
                    _ => {}
                }
                Symbol::intern(&self.descriptor())
            }
            Self::TypeVar(tv) => tv.upper_bound.internal_symbol(),
            Self::Intersection(bounds) => {
                bounds.first().map_or(Symbol::OBJECT, Self::internal_symbol)
            }
            _ => Symbol::OBJECT,
        }
    }

    /// Return the erased JVM internal name suitable for `CONSTANT_Class_info` (e.g. `"java/lang/String"`, `"[I"`).
    #[must_use]
    pub fn internal_name(&self) -> String {
        match self {
            Self::Class(c) => c.internal_name.as_str().to_string(),
            Self::Array(_) => self.descriptor(),
            Self::TypeVar(tv) => tv.upper_bound.internal_name(),
            Self::Intersection(bounds) => bounds
                .first()
                .map_or_else(|| "java/lang/Object".to_string(), Self::internal_name),
            _ => "java/lang/Object".to_string(),
        }
    }

    /// Return `true` if this type contains generic type arguments or type variables requiring a `Signature` attribute.
    #[must_use]
    pub fn needs_generic_signature(&self) -> bool {
        match self {
            Self::Class(c) => {
                !c.args.is_empty()
                    || c.owner
                        .as_deref()
                        .is_some_and(|o| Self::Class(o.clone()).needs_generic_signature())
            }
            Self::TypeVar(_) => true,
            Self::Array(elem) => elem.needs_generic_signature(),
            Self::Intersection(bounds) => bounds.iter().any(Self::needs_generic_signature),
            _ => false,
        }
    }

    /// Format as a JVMS §4.7.9 generic type signature.
    #[must_use]
    pub fn generic_signature(&self) -> String {
        match self {
            Self::Primitive(_) | Self::Void | Self::Null | Self::Error => self.descriptor(),
            Self::TypeVar(tv) => format!("T{};", tv.name),
            Self::Array(elem) => format!("[{}", elem.generic_signature()),
            Self::Class(c) => {
                if let Some(owner) = &c.owner
                    && Self::Class((**owner).clone()).needs_generic_signature()
                    && let Some(suffix) = c
                        .internal_name
                        .strip_prefix(owner.internal_name.as_str())
                        .and_then(|rest| rest.strip_prefix('$'))
                {
                    let owner_sig = Self::Class((**owner).clone()).generic_signature();
                    let owner_base = owner_sig.strip_suffix(';').unwrap_or(&owner_sig);
                    let mut s = format!("{owner_base}.{suffix}");
                    if !c.args.is_empty() {
                        s.push('<');
                        for arg in &c.args {
                            s.push_str(&arg.generic_signature());
                        }
                        s.push('>');
                    }
                    s.push(';');
                    return s;
                }
                if c.args.is_empty() {
                    format!("L{};", c.internal_name)
                } else {
                    let mut s = format!("L{}<", c.internal_name);
                    for arg in &c.args {
                        s.push_str(&arg.generic_signature());
                    }
                    s.push_str(">;");
                    s
                }
            }
            Self::Intersection(bounds) => bounds
                .first()
                .map_or_else(|| "Ljava/lang/Object;".to_string(), Self::generic_signature),
        }
    }

    /// Substitute type variables by name using `map`.
    #[must_use]
    pub fn substitute(&self, map: &AHashMap<Symbol, Self>) -> Self {
        self.substitute_filtered(map, None)
    }

    /// Substitute only type variables whose `owner` matches `owner_filter` (prevents caller/callee
    /// type variable name collisions such as `ExchangeImpl.<U>` vs `CompletableFuture.thenCompose.<U>`).
    #[must_use]
    pub fn substitute_for_owner(&self, map: &AHashMap<Symbol, Self>, owner_filter: Symbol) -> Self {
        self.substitute_filtered(map, Some(owner_filter))
    }

    pub(crate) fn substitute_filtered(
        &self,
        map: &AHashMap<Symbol, Self>,
        owner_filter: Option<Symbol>,
    ) -> Self {
        if map.is_empty() || !self.contains_type_var() {
            return self.clone();
        }
        match self {
            Self::TypeVar(tv) => {
                if tv.lower_bound.is_none()
                    && owner_filter.is_none_or(|f| tv.owner == f)
                    && let Some(repl) = map.get(&tv.name)
                {
                    return repl.clone();
                }
                let has_upper_tv = tv.upper_bound.contains_type_var();
                let has_lower_tv = tv
                    .lower_bound
                    .as_deref()
                    .is_some_and(Self::contains_type_var);
                if has_upper_tv || has_lower_tv {
                    let upper_bound = if has_upper_tv {
                        let next = tv.upper_bound.substitute_filtered(map, owner_filter);
                        if next == *tv.upper_bound {
                            Arc::clone(&tv.upper_bound)
                        } else {
                            Arc::new(next)
                        }
                    } else {
                        Arc::clone(&tv.upper_bound)
                    };
                    let lower_bound = if has_lower_tv {
                        tv.lower_bound.as_ref().map(|l| {
                            let next = l.substitute_filtered(map, owner_filter);
                            if next == **l {
                                Arc::clone(l)
                            } else {
                                Arc::new(next)
                            }
                        })
                    } else {
                        tv.lower_bound.clone()
                    };
                    return Self::TypeVar(TypeVar {
                        name: tv.name,
                        owner: tv.owner,
                        upper_bound,
                        lower_bound,
                        capture_id: tv.capture_id,
                    });
                }
                self.clone()
            }
            Self::Class(c) => {
                if c.args.is_empty() && c.owner.is_none() {
                    self.clone()
                } else {
                    Self::Class(ClassType {
                        internal_name: c.internal_name,
                        args: c
                            .args
                            .iter()
                            .map(|a| match a {
                                TypeArg::Exact(t) => {
                                    TypeArg::Exact(t.substitute_filtered(map, owner_filter))
                                }
                                TypeArg::Wildcard { upper, lower } => TypeArg::Wildcard {
                                    upper: upper.as_ref().map(|u| {
                                        Arc::new(u.substitute_filtered(map, owner_filter))
                                    }),
                                    lower: lower.as_ref().map(|l| {
                                        Arc::new(l.substitute_filtered(map, owner_filter))
                                    }),
                                },
                            })
                            .collect(),
                        is_raw: c.is_raw,
                        owner: c.owner.as_ref().map(|o| {
                            if let Self::Class(oc) =
                                Self::Class((**o).clone()).substitute_filtered(map, owner_filter)
                            {
                                Arc::new(oc)
                            } else {
                                Arc::clone(o)
                            }
                        }),
                    })
                }
            }
            Self::Array(elem) => Self::Array(Arc::new(elem.substitute_filtered(map, owner_filter))),
            Self::Intersection(bounds) => Self::Intersection(Arc::from(
                bounds
                    .iter()
                    .map(|b| b.substitute_filtered(map, owner_filter))
                    .collect::<Vec<_>>(),
            )),
            _ => self.clone(),
        }
    }

    /// Owner-aware single-pass substitution used when a nested class's type parameters shadow
    /// enclosing class type parameters of the same name (e.g. `Cache<K, V>.CacheEntry<K, V>`).
    #[must_use]
    pub(crate) fn substitute_scoped(
        &self,
        scoped: &AHashMap<(Symbol, Symbol), Self>,
        fallback: &AHashMap<Symbol, Self>,
        skip_owner: Option<Symbol>,
    ) -> Self {
        if (scoped.is_empty() && fallback.is_empty()) || !self.contains_type_var() {
            return self.clone();
        }
        match self {
            Self::TypeVar(tv) => {
                if tv.lower_bound.is_none() && skip_owner.is_none_or(|skip| tv.owner != skip) {
                    if let Some(repl) = scoped.get(&(tv.owner, tv.name)) {
                        return repl.clone();
                    }
                    if let Some(repl) = fallback.get(&tv.name) {
                        return repl.clone();
                    }
                }
                let has_upper_tv = tv.upper_bound.contains_type_var();
                let has_lower_tv = tv
                    .lower_bound
                    .as_deref()
                    .is_some_and(Self::contains_type_var);
                if has_upper_tv || has_lower_tv {
                    let upper_bound = if has_upper_tv {
                        let next = tv
                            .upper_bound
                            .substitute_scoped(scoped, fallback, skip_owner);
                        if next == *tv.upper_bound {
                            Arc::clone(&tv.upper_bound)
                        } else {
                            Arc::new(next)
                        }
                    } else {
                        Arc::clone(&tv.upper_bound)
                    };
                    let lower_bound = if has_lower_tv {
                        tv.lower_bound.as_ref().map(|l| {
                            let next = l.substitute_scoped(scoped, fallback, skip_owner);
                            if next == **l {
                                Arc::clone(l)
                            } else {
                                Arc::new(next)
                            }
                        })
                    } else {
                        tv.lower_bound.clone()
                    };
                    return Self::TypeVar(TypeVar {
                        name: tv.name,
                        owner: tv.owner,
                        upper_bound,
                        lower_bound,
                        capture_id: tv.capture_id,
                    });
                }
                self.clone()
            }
            Self::Class(c) => {
                if c.args.is_empty() && c.owner.is_none() {
                    self.clone()
                } else {
                    Self::Class(ClassType {
                        internal_name: c.internal_name,
                        args: c
                            .args
                            .iter()
                            .map(|a| match a {
                                TypeArg::Exact(t) => TypeArg::Exact(
                                    t.substitute_scoped(scoped, fallback, skip_owner),
                                ),
                                TypeArg::Wildcard { upper, lower } => TypeArg::Wildcard {
                                    upper: upper.as_ref().map(|u| {
                                        Arc::new(u.substitute_scoped(scoped, fallback, skip_owner))
                                    }),
                                    lower: lower.as_ref().map(|l| {
                                        Arc::new(l.substitute_scoped(scoped, fallback, skip_owner))
                                    }),
                                },
                            })
                            .collect(),
                        is_raw: c.is_raw,
                        owner: c.owner.as_ref().map(|o| {
                            if let Self::Class(co) = Self::Class((**o).clone())
                                .substitute_scoped(scoped, fallback, skip_owner)
                            {
                                Arc::new(co)
                            } else {
                                Arc::clone(o)
                            }
                        }),
                    })
                }
            }
            Self::Array(e) => {
                Self::Array(Arc::new(e.substitute_scoped(scoped, fallback, skip_owner)))
            }
            Self::Intersection(bounds) => Self::Intersection(Arc::from(
                bounds
                    .iter()
                    .map(|b| b.substitute_scoped(scoped, fallback, skip_owner))
                    .collect::<Vec<_>>(),
            )),
            _ => self.clone(),
        }
    }

    /// Tag type variables listed in `names` with a distinct `owner` marker (used to distinguish
    /// callee method type parameters from caller type variables of the same name).
    #[must_use]
    pub fn tag_type_vars(&self, names: &[Symbol], tag: Symbol) -> Self {
        self.tag_type_vars_scoped(names, None, tag)
    }

    /// Tag type variables listed in `names` with `tag`, restricting re-tagging to variables whose
    /// `owner` is `Symbol::EMPTY`, `tag`, or matches `allowed_owner` when provided (and never
    /// re-tagging wildcard capture variables).
    #[expect(
        clippy::too_many_lines,
        reason = "recursively re-tags type variables across TypeVar, Class, Array, and Intersection variants"
    )]
    #[must_use]
    pub(crate) fn tag_type_vars_scoped(
        &self,
        names: &[Symbol],
        allowed_owner: Option<Symbol>,
        tag: Symbol,
    ) -> Self {
        if names.is_empty() || !self.contains_type_var() {
            return self.clone();
        }
        match self {
            Self::TypeVar(tv)
                if tv.lower_bound.is_none()
                    && tv.capture_id == 0
                    && names.contains(&tv.name)
                    && allowed_owner.is_none_or(|allowed| {
                        tv.owner == Symbol::EMPTY
                            || tv.owner == tag
                            || tv.owner == allowed
                            || tv
                                .owner
                                .as_str()
                                .strip_prefix(allowed.as_str())
                                .is_some_and(|rest| rest.starts_with('#'))
                    }) =>
            {
                Self::TypeVar(TypeVar {
                    name: tv.name,
                    owner: tag,
                    lower_bound: None,
                    upper_bound: Arc::new(tv.upper_bound.tag_type_vars_scoped(
                        names,
                        allowed_owner,
                        tag,
                    )),
                    capture_id: 0,
                })
            }
            Self::TypeVar(tv)
                if tv.upper_bound.contains_type_var()
                    || tv
                        .lower_bound
                        .as_deref()
                        .is_some_and(Self::contains_type_var) =>
            {
                Self::TypeVar(TypeVar {
                    name: tv.name,
                    owner: tv.owner,
                    lower_bound: tv
                        .lower_bound
                        .as_ref()
                        .map(|l| Arc::new(l.tag_type_vars_scoped(names, allowed_owner, tag))),
                    upper_bound: Arc::new(tv.upper_bound.tag_type_vars_scoped(
                        names,
                        allowed_owner,
                        tag,
                    )),
                    capture_id: tv.capture_id,
                })
            }
            Self::Class(c) => {
                if c.args.is_empty() && c.owner.is_none() {
                    self.clone()
                } else {
                    Self::Class(ClassType {
                        internal_name: c.internal_name,
                        args: c
                            .args
                            .iter()
                            .map(|a| match a {
                                TypeArg::Exact(t) => TypeArg::Exact(t.tag_type_vars_scoped(
                                    names,
                                    allowed_owner,
                                    tag,
                                )),
                                TypeArg::Wildcard { upper, lower } => TypeArg::Wildcard {
                                    upper: upper.as_ref().map(|u| {
                                        Arc::new(u.tag_type_vars_scoped(names, allowed_owner, tag))
                                    }),
                                    lower: lower.as_ref().map(|l| {
                                        Arc::new(l.tag_type_vars_scoped(names, allowed_owner, tag))
                                    }),
                                },
                            })
                            .collect(),
                        is_raw: c.is_raw,
                        owner: c.owner.as_ref().map(|o| {
                            if let Self::Class(oc) = Self::Class((**o).clone())
                                .tag_type_vars_scoped(names, allowed_owner, tag)
                            {
                                Arc::new(oc)
                            } else {
                                Arc::clone(o)
                            }
                        }),
                    })
                }
            }
            Self::Array(elem) => Self::Array(Arc::new(elem.tag_type_vars_scoped(
                names,
                allowed_owner,
                tag,
            ))),
            Self::Intersection(bounds) => Self::Intersection(Arc::from(
                bounds
                    .iter()
                    .map(|b| b.tag_type_vars_scoped(names, allowed_owner, tag))
                    .collect::<Vec<_>>(),
            )),
            _ => self.clone(),
        }
    }

    /// Parse an erased JVM field descriptor (`I`, `Ljava/lang/String;`, `[B`, `V`) into a [`Type`]
    /// in a single zero-intermediate-allocation pass.
    #[must_use]
    pub fn from_descriptor(desc: &str) -> Self {
        let mut p = DirectSigParser::new(desc);
        p.parse_type_no_tv().unwrap_or(Self::Error)
    }

    /// Parse a JVMS field type signature directly into a [`Type`] without allocating an
    /// intermediate [`SigType`] tree.
    #[must_use]
    pub(crate) fn parse_field_sig_direct(
        sig: &str,
        tv_bounds: &AHashMap<Symbol, Self>,
    ) -> Option<Self> {
        let mut p = DirectSigParser::new(sig);
        p.parse_type(tv_bounds)
    }

    /// An inner class can refer to a type variable declared only by its enclosing
    /// class. Retain the variable for substitution and recover its erased bound
    /// from the field descriptor when the local signature lacks that information.
    pub(crate) fn binary_field_type(
        descriptor: &str,
        signature: Option<&str>,
        tv_bounds: &AHashMap<Symbol, Self>,
    ) -> Self {
        let Some(mut ty) = signature.and_then(|s| Self::parse_field_sig_direct(s, tv_bounds))
        else {
            return Self::from_descriptor(descriptor);
        };
        if ty.needs_binary_bound() {
            ty.recover_binary_bound(&Self::from_descriptor(descriptor));
        }
        ty
    }

    fn needs_binary_bound(&self) -> bool {
        match self {
            Self::Array(element) => element.needs_binary_bound(),
            Self::TypeVar(_) => true,
            _ => false,
        }
    }

    /// A forward or enclosing variable may have been parsed before its bound
    /// was available. The JVM descriptor always supplies the actual erasure.
    fn recover_binary_bound(&mut self, erased: &Self) {
        match (self, erased) {
            (Self::Array(element), Self::Array(component)) => {
                Arc::make_mut(element).recover_binary_bound(component);
            }
            (Self::TypeVar(tv), _) if tv.upper_bound.erasure() != *erased => {
                tv.upper_bound = Arc::new(erased.clone());
            }
            _ => {}
        }
    }

    /// Parse an erased JVM method descriptor (`(ILjava/lang/String;)V`) directly into
    /// `(params, return_type)` without allocating intermediate [`SigType`] nodes.
    #[must_use]
    pub(crate) fn parse_method_descriptor_direct(desc: &str) -> Option<(Vec<Self>, Self)> {
        let mut p = DirectSigParser::new(desc);
        if !p.eat(b'(') {
            return None;
        }
        let mut params = Vec::new();
        while p.peek().is_some_and(|c| c != b')') {
            params.push(p.parse_type_no_tv()?);
        }
        if !p.eat(b')') {
            return None;
        }
        let ret = p.parse_type_no_tv()?;
        Some((params, ret))
    }

    /// Parse a JVMS `ClassSignature` directly into `(type_params, tv_bounds, super_class, interfaces)`
    /// without allocating an intermediate `ClassSignature` AST.
    #[must_use]
    pub(crate) fn parse_class_sig_direct(sig: &str, has_super: bool) -> Option<ParsedClassSig> {
        let mut p = DirectSigParser::new(sig);
        let mut tv_bounds = AHashMap::new();
        let mut type_params = Vec::new();
        p.parse_type_params_into(&mut tv_bounds, &mut type_params)?;
        let super_ty = p.parse_type(&tv_bounds)?;
        let super_class = has_super.then_some(super_ty);
        let mut interfaces = Vec::new();
        while p.peek().is_some() {
            interfaces.push(p.parse_type(&tv_bounds)?);
        }
        Some((type_params, tv_bounds, super_class, interfaces))
    }

    /// Parse a JVMS `MethodSignature` directly into `(type_params, params, return_type, throws)`
    /// without allocating an intermediate `MethodSignature` AST.
    #[must_use]
    pub(crate) fn parse_method_sig_direct(
        sig: &str,
        descriptor: &str,
        has_outer_param: bool,
        class_tv_bounds: &AHashMap<Symbol, Self>,
    ) -> Option<ParsedMethodSig> {
        let mut p = DirectSigParser::new(sig);
        let mut m_type_params = Vec::new();
        let mut owned_tv_bounds;
        let effective_tv_bounds: &AHashMap<Symbol, Self> = if p.peek() == Some(b'<') {
            owned_tv_bounds = class_tv_bounds.clone();
            p.parse_type_params_into(&mut owned_tv_bounds, &mut m_type_params)?;
            &owned_tv_bounds
        } else {
            class_tv_bounds
        };
        if !p.eat(b'(') {
            return None;
        }
        let mut params = Vec::new();
        while p.peek().is_some_and(|c| c != b')') {
            params.push(p.parse_type(effective_tv_bounds)?);
        }
        if !p.eat(b')') {
            return None;
        }
        let mut ret = p.parse_type(effective_tv_bounds)?;
        if (ret.needs_binary_bound() || params.iter().any(Self::needs_binary_bound))
            && let Some((erased, result)) = Self::parse_method_descriptor_direct(descriptor)
        {
            // Inner constructor signatures omit the leading outer instance.
            let skip = usize::from(has_outer_param);
            if erased.len() == params.len() + skip {
                for (param, desc) in params.iter_mut().zip(erased.iter().skip(skip)) {
                    param.recover_binary_bound(desc);
                }
            }
            ret.recover_binary_bound(&result);
        }
        let mut throws = Vec::new();
        while p.eat(b'^') {
            throws.push(p.parse_type(effective_tv_bounds)?);
        }
        Some((m_type_params, params, ret, throws))
    }

    /// Convert a parsed JVMS [`SigType`] into a canonical [`Type`], resolving type variable upper bounds.
    #[must_use]
    pub fn from_sig_type(sig: &SigType, tv_bounds: &AHashMap<Symbol, Self>) -> Self {
        match sig {
            SigType::Base('Z') => Self::Primitive(PrimitiveKind::Boolean),
            SigType::Base('B') => Self::Primitive(PrimitiveKind::Byte),
            SigType::Base('S') => Self::Primitive(PrimitiveKind::Short),
            SigType::Base('C') => Self::Primitive(PrimitiveKind::Char),
            SigType::Base('I') => Self::Primitive(PrimitiveKind::Int),
            SigType::Base('J') => Self::Primitive(PrimitiveKind::Long),
            SigType::Base('F') => Self::Primitive(PrimitiveKind::Float),
            SigType::Base('D') => Self::Primitive(PrimitiveKind::Double),
            SigType::Void => Self::Void,
            SigType::Array(elem) => Self::Array(Arc::new(Self::from_sig_type(elem, tv_bounds))),
            SigType::TypeVar(name) => {
                let sym = Symbol::intern(name);
                let bound = tv_bounds.get(&sym).cloned().unwrap_or_else(Self::object);
                Self::TypeVar(TypeVar {
                    name: sym,
                    owner: Symbol::EMPTY,
                    lower_bound: None,
                    upper_bound: Arc::new(bound),
                    capture_id: 0,
                })
            }
            SigType::Class { segments } => {
                if let [only] = segments.as_slice() {
                    let args: TypeArgs = only
                        .type_args
                        .iter()
                        .map(|a| sig_type_arg_to_type_arg(a, tv_bounds))
                        .collect();
                    return Self::Class(ClassType {
                        internal_name: Symbol::intern(&only.name),
                        args,
                        is_raw: false,
                        owner: None,
                    });
                }
                let mut internal_name = String::new();
                let mut owner: Option<Arc<ClassType>> = None;
                let mut cur_args = TypeArgs::EMPTY;
                for (idx, seg) in segments.iter().enumerate() {
                    if idx > 0 {
                        if !cur_args.is_empty() || owner.is_some() {
                            owner = Some(Arc::new(ClassType {
                                internal_name: Symbol::intern(&internal_name),
                                args: std::mem::take(&mut cur_args),
                                is_raw: false,
                                owner,
                            }));
                        }
                        internal_name.push('$');
                    }
                    internal_name.push_str(&seg.name);
                    cur_args = seg
                        .type_args
                        .iter()
                        .map(|a| sig_type_arg_to_type_arg(a, tv_bounds))
                        .collect();
                }
                Self::Class(ClassType {
                    internal_name: Symbol::intern(&internal_name),
                    args: cur_args,
                    is_raw: false,
                    owner,
                })
            }
            SigType::Base(_) => Self::Error,
        }
    }
}

fn sig_type_arg_to_type_arg(a: &SigTypeArg, tv_bounds: &AHashMap<Symbol, Type>) -> TypeArg {
    match a {
        SigTypeArg::Star => TypeArg::unbounded(),
        SigTypeArg::Extends(t) => TypeArg::Wildcard {
            upper: Some(Arc::new(Type::from_sig_type(t, tv_bounds))),
            lower: None,
        },
        SigTypeArg::Super(t) => TypeArg::Wildcard {
            upper: None,
            lower: Some(Arc::new(Type::from_sig_type(t, tv_bounds))),
        },
        SigTypeArg::Exact(t) => TypeArg::Exact(Type::from_sig_type(t, tv_bounds)),
    }
}

/// Interned internal name of the wrapper class for a primitive kind.
#[inline]
#[must_use]
pub const fn boxed_internal_symbol(p: PrimitiveKind) -> Symbol {
    match p {
        PrimitiveKind::Boolean => Symbol::BOOLEAN_WRAPPER,
        PrimitiveKind::Byte => Symbol::BYTE_WRAPPER,
        PrimitiveKind::Short => Symbol::SHORT_WRAPPER,
        PrimitiveKind::Char => Symbol::CHARACTER_WRAPPER,
        PrimitiveKind::Int => Symbol::INTEGER_WRAPPER,
        PrimitiveKind::Long => Symbol::LONG_WRAPPER,
        PrimitiveKind::Float => Symbol::FLOAT_WRAPPER,
        PrimitiveKind::Double => Symbol::DOUBLE_WRAPPER,
    }
}

/// Internal name of the wrapper class for a primitive kind.
#[must_use]
pub const fn boxed_internal_name(p: PrimitiveKind) -> &'static str {
    match p {
        PrimitiveKind::Boolean => "java/lang/Boolean",
        PrimitiveKind::Byte => "java/lang/Byte",
        PrimitiveKind::Short => "java/lang/Short",
        PrimitiveKind::Char => "java/lang/Character",
        PrimitiveKind::Int => "java/lang/Integer",
        PrimitiveKind::Long => "java/lang/Long",
        PrimitiveKind::Float => "java/lang/Float",
        PrimitiveKind::Double => "java/lang/Double",
    }
}

/// Primitive kind corresponding to an interned wrapper class [`Symbol`], if any.
#[inline]
#[must_use]
pub const fn unboxed_primitive_sym(internal_name: Symbol) -> Option<PrimitiveKind> {
    match internal_name.0 {
        x if x == Symbol::BOOLEAN_WRAPPER.0 => Some(PrimitiveKind::Boolean),
        x if x == Symbol::BYTE_WRAPPER.0 => Some(PrimitiveKind::Byte),
        x if x == Symbol::SHORT_WRAPPER.0 => Some(PrimitiveKind::Short),
        x if x == Symbol::CHARACTER_WRAPPER.0 => Some(PrimitiveKind::Char),
        x if x == Symbol::INTEGER_WRAPPER.0 => Some(PrimitiveKind::Int),
        x if x == Symbol::LONG_WRAPPER.0 => Some(PrimitiveKind::Long),
        x if x == Symbol::FLOAT_WRAPPER.0 => Some(PrimitiveKind::Float),
        x if x == Symbol::DOUBLE_WRAPPER.0 => Some(PrimitiveKind::Double),
        _ => None,
    }
}

/// Primitive kind corresponding to a wrapper class internal name, if any.
#[must_use]
pub fn unboxed_primitive(internal_name: &str) -> Option<PrimitiveKind> {
    match internal_name {
        "java/lang/Boolean" => Some(PrimitiveKind::Boolean),
        "java/lang/Byte" => Some(PrimitiveKind::Byte),
        "java/lang/Short" => Some(PrimitiveKind::Short),
        "java/lang/Character" => Some(PrimitiveKind::Char),
        "java/lang/Integer" => Some(PrimitiveKind::Int),
        "java/lang/Long" => Some(PrimitiveKind::Long),
        "java/lang/Float" => Some(PrimitiveKind::Float),
        "java/lang/Double" => Some(PrimitiveKind::Double),
        _ => None,
    }
}

/// Format a JVM method descriptor from parameter types and return type.
#[must_use]
pub fn method_descriptor(params: &[Type], ret: &Type) -> String {
    let mut out = String::with_capacity(params.len() * 16 + 16);
    out.push('(');
    for p in params {
        p.append_descriptor(&mut out);
    }
    out.push(')');
    ret.append_descriptor(&mut out);
    out
}

/// Zero-intermediate-AST parser for JVMS descriptors and §4.7.9 generic signatures directly into [`Type`].
/// Direct-parsed JVMS `ClassSignature` components: `(type_params, tv_bounds, super_class, interfaces)`.
pub(crate) type ParsedClassSig = (
    Vec<crate::sema::env::TypeParamSymbol>,
    AHashMap<Symbol, Type>,
    Option<Type>,
    Vec<Type>,
);

/// Direct-parsed JVMS `MethodSignature` components: `(type_params, params, return_type, throws)`.
pub(crate) type ParsedMethodSig = (
    Vec<crate::sema::env::TypeParamSymbol>,
    Vec<Type>,
    Type,
    Vec<Type>,
);

struct DirectSigParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> DirectSigParser<'a> {
    const fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    #[inline]
    fn take_until(&mut self, stop: impl Fn(u8) -> bool) -> &'a str {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if stop(b) {
                break;
            }
            self.pos += 1;
        }
        std::str::from_utf8(self.bytes.get(start..self.pos).unwrap_or(&[])).unwrap_or("")
    }

    fn parse_type_params_into(
        &mut self,
        tv_bounds: &mut AHashMap<Symbol, Type>,
        out: &mut Vec<crate::sema::env::TypeParamSymbol>,
    ) -> Option<()> {
        if !self.eat(b'<') {
            return Some(());
        }
        while self.peek().is_some_and(|b| b != b'>') {
            let name = self.take_until(|b| b == b':');
            if !self.eat(b':') {
                return None;
            }
            let mut bounds = Vec::new();
            if matches!(self.peek(), Some(b'L' | b'T' | b'[')) {
                bounds.push(self.parse_type(tv_bounds)?);
            }
            while self.eat(b':') {
                bounds.push(self.parse_type(tv_bounds)?);
            }
            let tp_name = Symbol::intern(name);
            let sym = crate::sema::env::TypeParamSymbol {
                name: tp_name,
                bounds,
                span: crate::span::Span::SYNTHETIC,
            };
            tv_bounds.insert(tp_name, sym.upper_bound());
            out.push(sym);
        }
        if !self.eat(b'>') {
            return None;
        }
        Some(())
    }

    fn parse_type_no_tv(&mut self) -> Option<Type> {
        let b = self.peek()?;
        match b {
            b'Z' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Boolean))
            }
            b'B' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Byte))
            }
            b'S' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Short))
            }
            b'C' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Char))
            }
            b'I' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Int))
            }
            b'J' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Long))
            }
            b'F' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Float))
            }
            b'D' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Double))
            }
            b'V' => {
                self.pos += 1;
                Some(Type::Void)
            }
            b'[' => {
                self.pos += 1;
                Some(Type::Array(Arc::new(self.parse_type_no_tv()?)))
            }
            b'L' => {
                self.pos += 1;
                let name = self.take_until(|c| matches!(c, b';' | b'<' | b'.'));
                if self.eat(b';') {
                    return Some(Type::Class(ClassType::simple_sym(Symbol::intern(name))));
                }
                // Fallback if a generic class signature was passed here.
                self.pos = self.pos.saturating_sub(name.len() + 1);
                let empty = AHashMap::new();
                self.parse_class_type(&empty)
            }
            b'T' => {
                let empty = AHashMap::new();
                self.parse_type(&empty)
            }
            _ => None,
        }
    }

    fn parse_type(&mut self, tv_bounds: &AHashMap<Symbol, Type>) -> Option<Type> {
        let b = self.peek()?;
        match b {
            b'Z' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Boolean))
            }
            b'B' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Byte))
            }
            b'S' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Short))
            }
            b'C' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Char))
            }
            b'I' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Int))
            }
            b'J' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Long))
            }
            b'F' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Float))
            }
            b'D' => {
                self.pos += 1;
                Some(Type::Primitive(PrimitiveKind::Double))
            }
            b'V' => {
                self.pos += 1;
                Some(Type::Void)
            }
            b'[' => {
                self.pos += 1;
                Some(Type::Array(Arc::new(self.parse_type(tv_bounds)?)))
            }
            b'T' => {
                self.pos += 1;
                let name = self.take_until(|c| c == b';');
                if !self.eat(b';') {
                    return None;
                }
                let sym = Symbol::intern(name);
                let bound = tv_bounds.get(&sym).cloned().unwrap_or_else(Type::object);
                Some(Type::TypeVar(TypeVar {
                    name: sym,
                    owner: Symbol::EMPTY,
                    lower_bound: None,
                    upper_bound: Arc::new(bound),
                    capture_id: 0,
                }))
            }
            b'L' => self.parse_class_type(tv_bounds),
            _ => None,
        }
    }

    fn parse_type_args(&mut self, tv_bounds: &AHashMap<Symbol, Type>) -> Option<TypeArgs> {
        if !self.eat(b'<') {
            return Some(TypeArgs::EMPTY);
        }
        let mut args = Vec::new();
        while self.peek().is_some_and(|c| c != b'>') {
            match self.peek()? {
                b'*' => {
                    self.pos += 1;
                    args.push(TypeArg::unbounded());
                }
                b'+' => {
                    self.pos += 1;
                    args.push(TypeArg::Wildcard {
                        upper: Some(Arc::new(self.parse_type(tv_bounds)?)),
                        lower: None,
                    });
                }
                b'-' => {
                    self.pos += 1;
                    args.push(TypeArg::Wildcard {
                        upper: None,
                        lower: Some(Arc::new(self.parse_type(tv_bounds)?)),
                    });
                }
                _ => {
                    args.push(TypeArg::Exact(self.parse_type(tv_bounds)?));
                }
            }
        }
        if !self.eat(b'>') {
            return None;
        }
        Some(TypeArgs::from_vec(args))
    }

    fn parse_class_type(&mut self, tv_bounds: &AHashMap<Symbol, Type>) -> Option<Type> {
        if !self.eat(b'L') {
            return None;
        }
        let first_name = self.take_until(|c| matches!(c, b'<' | b';' | b'.'));
        let first_args = self.parse_type_args(tv_bounds)?;
        if !self.eat(b'.') {
            if !self.eat(b';') {
                return None;
            }
            return Some(Type::Class(ClassType {
                internal_name: Symbol::intern(first_name),
                args: first_args,
                is_raw: false,
                owner: None,
            }));
        }
        let mut internal_name = String::with_capacity(first_name.len() + 24);
        internal_name.push_str(first_name);
        let mut owner: Option<Arc<ClassType>> = None;
        let mut cur_args = first_args;
        loop {
            if !cur_args.is_empty() || owner.is_some() {
                owner = Some(Arc::new(ClassType {
                    internal_name: Symbol::intern(&internal_name),
                    args: std::mem::take(&mut cur_args),
                    is_raw: false,
                    owner,
                }));
            }
            internal_name.push('$');
            let seg_name = self.take_until(|c| matches!(c, b'<' | b';' | b'.'));
            internal_name.push_str(seg_name);
            cur_args = self.parse_type_args(tv_bounds)?;
            if !self.eat(b'.') {
                break;
            }
        }
        if !self.eat(b';') {
            return None;
        }
        Some(Type::Class(ClassType {
            internal_name: Symbol::intern(&internal_name),
            args: cur_args,
            is_raw: false,
            owner,
        }))
    }
}

impl Display for Type {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Primitive(PrimitiveKind::Boolean) => f.write_str("boolean"),
            Self::Primitive(PrimitiveKind::Byte) => f.write_str("byte"),
            Self::Primitive(PrimitiveKind::Short) => f.write_str("short"),
            Self::Primitive(PrimitiveKind::Char) => f.write_str("char"),
            Self::Primitive(PrimitiveKind::Int) => f.write_str("int"),
            Self::Primitive(PrimitiveKind::Long) => f.write_str("long"),
            Self::Primitive(PrimitiveKind::Float) => f.write_str("float"),
            Self::Primitive(PrimitiveKind::Double) => f.write_str("double"),
            Self::Void => f.write_str("void"),
            Self::Null => f.write_str("<null>"),
            Self::Error => f.write_str("<error>"),
            Self::TypeVar(tv) => f.write_str(tv.name.as_str()),
            Self::Array(elem) => write!(f, "{elem}[]"),
            Self::Class(c) => {
                let dotted = c.internal_name.replace('/', ".");
                f.write_str(&dotted)?;
                if !c.args.is_empty() {
                    f.write_str("<")?;
                    for (idx, arg) in c.args.iter().enumerate() {
                        if idx > 0 {
                            f.write_str(", ")?;
                        }
                        match arg {
                            TypeArg::Exact(t) => write!(f, "{t}")?,
                            TypeArg::Wildcard {
                                upper: None,
                                lower: None,
                            } => f.write_str("?")?,
                            TypeArg::Wildcard { upper: Some(u), .. } => write!(f, "? extends {u}")?,
                            TypeArg::Wildcard { lower: Some(l), .. } => write!(f, "? super {l}")?,
                        }
                    }
                    f.write_str(">")?;
                }
                Ok(())
            }
            Self::Intersection(bounds) => {
                for (idx, b) in bounds.iter().enumerate() {
                    if idx > 0 {
                        f.write_str(" & ")?;
                    }
                    write!(f, "{b}")?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_arena_preserves_distinct_type_var_upper_bounds() {
        let mut arena = TypeArena::new();
        let t_obj = Type::TypeVar(TypeVar {
            name: Symbol::intern("T"),
            owner: Symbol::EMPTY,
            lower_bound: None,
            upper_bound: Arc::new(Type::object()),
            capture_id: 0,
        });
        let t_str = Type::TypeVar(TypeVar {
            name: Symbol::intern("T"),
            owner: Symbol::EMPTY,
            lower_bound: None,
            upper_bound: Arc::new(Type::string()),
            capture_id: 0,
        });
        let id_obj = arena.intern(t_obj);
        let id_str = arena.intern(t_str);
        assert_ne!(id_obj, id_str);
        assert_eq!(arena.get(id_obj).internal_symbol(), Symbol::OBJECT);
        assert_eq!(arena.get(id_str).internal_symbol(), Symbol::STRING);
    }

    #[test]
    fn unboxed_supports_intersection_types() {
        let int_box = Type::class("java/lang/Integer");
        let ser = Type::class("java/io/Serializable");
        let cmp = Type::class("java/lang/Comparable");
        assert_eq!(
            Type::Intersection(Arc::from([int_box.clone(), ser.clone()])).unboxed(),
            Some(PrimitiveKind::Int)
        );
        assert_eq!(
            Type::Intersection(Arc::from([ser.clone(), int_box])).unboxed(),
            Some(PrimitiveKind::Int)
        );
        assert_eq!(Type::Intersection(Arc::from([ser, cmp])).unboxed(), None);
    }

    #[test]
    fn tag_type_vars_scoped_preserves_captures_and_unrelated_owners() {
        let t = Symbol::intern("T");
        let box_sym = Symbol::intern("Box");
        let box_ctor = Symbol::intern("Box#18");
        let caller = Symbol::intern("Caller");
        let tag = Symbol::intern("#method#");

        let cap = Type::TypeVar(TypeVar {
            name: t,
            owner: box_sym,
            lower_bound: None,
            upper_bound: Arc::new(Type::object()),
            capture_id: TypeVar::next_capture_id(),
        });
        assert_eq!(cap.tag_type_vars_scoped(&[t], Some(box_sym), tag), cap);

        let caller_tv = Type::TypeVar(TypeVar {
            name: t,
            owner: caller,
            lower_bound: None,
            upper_bound: Arc::new(Type::object()),
            capture_id: 0,
        });
        assert_eq!(
            caller_tv.tag_type_vars_scoped(&[t], Some(box_sym), tag),
            caller_tv
        );

        let ctor_tv = Type::TypeVar(TypeVar {
            name: t,
            owner: box_ctor,
            lower_bound: None,
            upper_bound: Arc::new(Type::object()),
            capture_id: 0,
        });
        assert!(matches!(
            ctor_tv.tag_type_vars_scoped(&[t], Some(box_sym), tag),
            Type::TypeVar(tagged) if tagged.owner == tag
        ));
    }

    #[test]
    fn test_substitute_scoped_and_from_sig_type() {
        let t_sym = Symbol::intern("T");
        let u_sym = Symbol::intern("U");
        let owner_a = Symbol::intern("pkg/A");
        let owner_b = Symbol::intern("pkg/B");
        let tv_u = Type::TypeVar(TypeVar {
            name: u_sym,
            owner: owner_a,
            lower_bound: None,
            upper_bound: Arc::new(Type::object()),
            capture_id: 0,
        });
        let tv_bounded = Type::TypeVar(TypeVar {
            name: t_sym,
            owner: owner_b,
            lower_bound: Some(Arc::new(tv_u.clone())),
            upper_bound: Arc::new(tv_u.clone()),
            capture_id: 0,
        });
        let owner_ct = ClassType::parameterized(owner_a, vec![TypeArg::Exact(tv_u.clone())]);
        let nested_ct = Type::Class(ClassType {
            internal_name: Symbol::intern("pkg/A$Inner"),
            args: vec![
                TypeArg::Exact(tv_bounded.clone()),
                TypeArg::Wildcard {
                    upper: Some(Arc::new(tv_u.clone())),
                    lower: Some(Arc::new(tv_u)),
                },
            ]
            .into(),
            is_raw: false,
            owner: Some(Arc::new(owner_ct)),
        });
        let scoped = AHashMap::from([((owner_a, u_sym), Type::string())]);
        let fallback = AHashMap::from([(t_sym, Type::object())]);
        let sub_cls = nested_ct.substitute_scoped(&scoped, &fallback, Some(owner_b));
        assert!(format!("{sub_cls}").contains("java.lang.String"));
        let arr_sub = Type::Array(Arc::new(Type::Intersection(Arc::from([
            Type::class("java/lang/Number"),
            tv_bounded,
        ]))))
        .substitute_scoped(&scoped, &fallback, None);
        assert!(matches!(arr_sub, Type::Array(_)));
        assert_eq!(
            Type::Primitive(PrimitiveKind::Int).substitute_scoped(&scoped, &fallback, None),
            Type::Primitive(PrimitiveKind::Int)
        );

        let tv_bounds = AHashMap::from([(t_sym, Type::string())]);
        for ch in ['Z', 'B', 'S', 'C', 'I', 'J', 'F', 'D'] {
            assert!(matches!(
                Type::from_sig_type(&SigType::Base(ch), &tv_bounds),
                Type::Primitive(_)
            ));
        }
        assert_eq!(
            Type::from_sig_type(&SigType::Base('?'), &tv_bounds),
            Type::Error
        );
        assert_eq!(Type::from_sig_type(&SigType::Void, &tv_bounds), Type::Void);
        assert!(matches!(
            Type::from_sig_type(
                &SigType::Array(Box::new(SigType::TypeVar("T".into()))),
                &tv_bounds
            ),
            Type::Array(_)
        ));
        let single_cls = SigType::Class {
            segments: vec![crate::classpath::signature::SigClassSegment {
                name: "java/util/List".to_string(),
                type_args: vec![SigTypeArg::Star],
            }],
        };
        assert!(matches!(
            Type::from_sig_type(&single_cls, &tv_bounds),
            Type::Class(_)
        ));
        let multi_cls = SigType::Class {
            segments: vec![
                crate::classpath::signature::SigClassSegment {
                    name: "pkg/Outer".to_string(),
                    type_args: vec![SigTypeArg::Extends(SigType::TypeVar("T".into()))],
                },
                crate::classpath::signature::SigClassSegment {
                    name: "Inner".to_string(),
                    type_args: vec![
                        SigTypeArg::Super(SigType::Base('I')),
                        SigTypeArg::Exact(SigType::TypeVar("T".into())),
                    ],
                },
            ],
        };
        let multi_ty = Type::from_sig_type(&multi_cls, &tv_bounds);
        assert!(matches!(multi_ty, Type::Class(ct) if ct.owner.is_some()));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises model descriptor, substitution, and parser edge cases in one unit test"
    )]
    fn test_model_edge_cases_descriptors_substitution_and_parsers() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        // is_boolean, erasure on primitives/void/null/error, descriptor on Intersection & [F/[D
        assert!(Type::Primitive(PrimitiveKind::Boolean).is_boolean());
        assert!(!Type::Primitive(PrimitiveKind::Int).is_boolean());
        assert_eq!(Type::Void.erasure(), Type::Void);
        assert_eq!(Type::Null.erasure(), Type::Null);
        assert_eq!(Type::Error.erasure(), Type::Error);
        assert_eq!(
            Type::Primitive(PrimitiveKind::Short).erasure(),
            Type::Primitive(PrimitiveKind::Short)
        );
        let inter = Type::Intersection(Arc::from([Type::string(), Type::object()]));
        assert_eq!(inter.descriptor(), "Ljava/lang/String;");
        assert_eq!(
            Type::Intersection(Arc::from([])).descriptor(),
            "Ljava/lang/Object;"
        );
        assert_eq!(
            Type::Array(Arc::new(Type::Primitive(PrimitiveKind::Float))).internal_symbol(),
            Symbol::intern("[F")
        );
        assert_eq!(
            Type::Array(Arc::new(Type::Primitive(PrimitiveKind::Double))).internal_symbol(),
            Symbol::intern("[D")
        );

        // TypeVar equality & hashing with capture_id != 0 and lower_bound
        let t_sym = Symbol::intern("T");
        let u_sym = Symbol::intern("U");
        let owner = Symbol::intern("pkg/C");
        let lb = Arc::new(Type::string());
        let tv1 = TypeVar {
            name: t_sym,
            owner,
            upper_bound: Arc::new(Type::object()),
            lower_bound: Some(Arc::clone(&lb)),
            capture_id: 0,
        };
        let tv2 = TypeVar {
            name: t_sym,
            owner,
            upper_bound: Arc::new(Type::object()),
            lower_bound: Some(Arc::clone(&lb)),
            capture_id: 0,
        };
        let tv3 = TypeVar {
            lower_bound: None,
            ..tv1.clone()
        };
        assert_eq!(tv1, tv2);
        assert_ne!(tv1, tv3);
        let cap1 = TypeVar {
            capture_id: 99,
            ..tv1
        };
        let cap2 = TypeVar {
            capture_id: 99,
            ..tv2
        };
        assert_eq!(cap1, cap2);
        let mut h1 = DefaultHasher::new();
        cap1.hash(&mut h1);
        let mut h2 = DefaultHasher::new();
        cap2.hash(&mut h2);
        assert_eq!(h1.finish(), h2.finish());

        // substitute_filtered / substitute_scoped / tag_type_vars_scoped on lower_bound, owner, Intersection, simple class
        let inner_tv = Type::TypeVar(TypeVar {
            name: u_sym,
            owner,
            upper_bound: Arc::new(Type::object()),
            lower_bound: None,
            capture_id: 0,
        });
        let cap_with_lower = Type::TypeVar(TypeVar {
            name: t_sym,
            owner: Symbol::intern("pkg/Other"),
            upper_bound: Arc::new(Type::object()),
            lower_bound: Some(Arc::new(inner_tv.clone())),
            capture_id: 0,
        });
        let map = AHashMap::from([(u_sym, Type::string())]);
        let sub_f = cap_with_lower.substitute_for_owner(&map, owner);
        assert!(
            matches!(sub_f, Type::TypeVar(tv) if tv.lower_bound.as_deref() == Some(&Type::string()))
        );
        let sub_same = cap_with_lower
            .substitute_for_owner(&AHashMap::from([(u_sym, inner_tv.clone())]), owner);
        assert_eq!(sub_same, cap_with_lower);
        let sub_inter = Type::Intersection(Arc::from([inner_tv.clone(), Type::object()]))
            .substitute_for_owner(&map, owner);
        assert!(matches!(sub_inter, Type::Intersection(_)));
        assert_eq!(
            Type::string().substitute_for_owner(&map, owner),
            Type::string()
        );
        assert_eq!(Type::Void.substitute_for_owner(&map, owner), Type::Void);

        let empty_scoped: AHashMap<(Symbol, Symbol), Type> = AHashMap::new();
        assert_eq!(
            inner_tv.substitute_scoped(&empty_scoped, &map, None),
            Type::string()
        );
        assert_eq!(
            Type::string().substitute_scoped(&empty_scoped, &map, None),
            Type::string()
        );
        assert_eq!(
            Type::Void.substitute_scoped(&empty_scoped, &map, None),
            Type::Void
        );
        assert!(matches!(
            cap_with_lower.substitute_scoped(&empty_scoped, &map, None),
            Type::TypeVar(_)
        ));
        let unchanged_fb = AHashMap::from([(u_sym, inner_tv)]);
        assert_eq!(
            cap_with_lower.substitute_scoped(&empty_scoped, &unchanged_fb, None),
            cap_with_lower
        );

        let owned_ct = Type::Class(
            ClassType::simple("pkg/Outer$Inner").with_owner(ClassType::simple("pkg/Outer")),
        );
        assert_eq!(owned_ct.substitute_for_owner(&map, owner), owned_ct);
        assert_eq!(
            owned_ct.substitute_scoped(&empty_scoped, &map, None),
            owned_ct
        );
        assert_eq!(
            owned_ct.tag_type_vars_scoped(&[u_sym], Some(owner), Symbol::intern("#m")),
            owned_ct
        );
        let tagged_lower =
            cap_with_lower.tag_type_vars_scoped(&[u_sym], Some(owner), Symbol::intern("#m"));
        assert!(matches!(tagged_lower, Type::TypeVar(_)));
        assert_eq!(
            Type::string().tag_type_vars_scoped(&[u_sym], Some(owner), Symbol::intern("#m")),
            Type::string()
        );

        // Descriptor & signature parsing edge cases (short S, generic class sig, T, malformed)
        assert_eq!(
            Type::from_descriptor("S"),
            Type::Primitive(PrimitiveKind::Short)
        );
        assert_eq!(
            Type::from_descriptor("Lpkg/Foo<Ljava/lang/String;>;").internal_name(),
            "pkg/Foo"
        );
        assert!(matches!(Type::from_descriptor("TT;"), Type::TypeVar(_)));
        assert!(Type::parse_method_descriptor_direct("(I").is_none());
        assert!(Type::parse_method_descriptor_direct("I)V").is_none());
        assert!(Type::parse_method_descriptor_direct("(S)V").is_some());
        let empty_tv = AHashMap::new();
        assert!(Type::parse_method_sig_direct("()V", "()V", false, &empty_tv).is_some());
        assert!(Type::parse_method_sig_direct("I)V", "()V", false, &empty_tv).is_none());
        assert!(Type::parse_method_sig_direct("(I", "()V", false, &empty_tv).is_none());
        assert!(Type::parse_method_sig_direct("<T>()V", "()V", false, &empty_tv).is_none());
        assert!(
            Type::parse_method_sig_direct("<T:Ljava/lang/Object;()V", "()V", false, &empty_tv)
                .is_none()
        );
        assert!(
            Type::parse_method_sig_direct("(LA<Ljava/lang/String;)V", "()V", false, &empty_tv)
                .is_none()
        );
        assert!(Type::parse_method_sig_direct("(LA)V", "()V", false, &empty_tv).is_none());
        assert!(Type::parse_method_sig_direct("(TT)V", "()V", false, &empty_tv).is_none());
        assert!(Type::parse_method_sig_direct("(? )V", "()V", false, &empty_tv).is_none());
        assert!(
            Type::parse_class_sig_direct(
                "LA<Ljava/lang/String;>.Inner<Ljava/lang/Integer;>;",
                true
            )
            .is_some()
        );
        assert!(Type::parse_class_sig_direct("BAD", true).is_none());
    }
}
