//! Loading constraints on reference types in resolved member descriptors (JVMS §5.3.4).
use crate::{Class, Error, Result};
use ahash::AHashMap;
use ristretto_classfile::{JavaStr, JavaString};
use ristretto_gc::sync::{Mutex, RwLock};
use std::sync::{Arc, Weak};

#[derive(Debug)]
enum Binding {
    Loaded(Weak<Class>),
    Constrained(Arc<Group>),
}

#[derive(Debug, Default)]
pub(crate) struct LoaderBindings(RwLock<AHashMap<JavaString, Binding>>);

impl LoaderBindings {
    pub(crate) fn record(&self, class: &Arc<Class>) -> Result<()> {
        let name = class.java_name();
        let constrained_group = {
            let bindings = self.0.read();
            match bindings.get(name) {
                Some(Binding::Loaded(old)) if std::ptr::eq(old.as_ptr(), Arc::as_ptr(class)) => {
                    return Ok(());
                }
                Some(Binding::Constrained(group)) => Some(group.clone()),
                _ => None,
            }
        };
        if let Some(group) = constrained_group {
            return Group::bind(group, class);
        }
        let mut bindings = self.0.write();
        match bindings.get_mut(name) {
            Some(Binding::Constrained(group)) => Group::bind(group.clone(), class),
            Some(Binding::Loaded(old)) => {
                *old = Arc::downgrade(class);
                Ok(())
            }
            None => {
                bindings.insert(name.to_owned(), Binding::Loaded(Arc::downgrade(class)));
                Ok(())
            }
        }
    }

    fn group(&self, name: &JavaStr) -> Arc<Group> {
        let mut bindings = self.0.write();
        let loaded = match bindings.get(name) {
            Some(Binding::Constrained(group)) => return group.clone(),
            Some(Binding::Loaded(class)) => class
                .upgrade()
                .filter(|c| !c.is_unloaded())
                .map(|c| Arc::downgrade(&c)),
            None => None,
        };
        let group = Arc::new(Group(Mutex::new(State::Root(loaded))));
        bindings.insert(name.to_owned(), Binding::Constrained(group.clone()));
        group
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.read().is_empty()
    }

    /// Return all live resolved classes recorded as initiated by this loader.
    pub(crate) fn loaded_classes(&self) -> Vec<Arc<Class>> {
        let bindings = self.0.read();
        let mut classes = Vec::with_capacity(bindings.len());
        for binding in bindings.values() {
            match binding {
                Binding::Loaded(class) => {
                    if let Some(class) = class.upgrade()
                        && !class.is_unloaded()
                    {
                        classes.push(class);
                    }
                }
                Binding::Constrained(group) => {
                    let root = Group::root(group.clone());
                    if let State::Root(Some(class)) = &*root.0.lock()
                        && let Some(class) = class.upgrade()
                        && !class.is_unloaded()
                    {
                        classes.push(class);
                    }
                }
            }
        }
        classes
    }

    /// Remove dead weak bindings for unloaded classes.
    pub(crate) fn prune_unloaded(&self) {
        let mut bindings = self.0.write();
        bindings.retain(|_, binding| match binding {
            Binding::Loaded(weak) => weak.strong_count() > 0,
            Binding::Constrained(group) => {
                let root = Group::root(group.clone());
                let mut state = root.0.lock();
                if let State::Root(Some(weak)) = &mut *state
                    && weak.strong_count() == 0
                {
                    *state = State::Root(None);
                }
                true
            }
        });
    }

    pub(crate) fn constrain(&self, other: &Self, name: &JavaStr) -> Result<()> {
        let mut left = self.group(name);
        let mut right = other.group(name);
        loop {
            left = Group::root(left);
            right = Group::root(right);
            if Arc::ptr_eq(&left, &right) {
                return Ok(());
            }
            // Merging roots takes both locks in identity order. Recheck in case another
            // thread joined either group while these locks were being acquired.
            if Arc::as_ptr(&left) > Arc::as_ptr(&right) {
                std::mem::swap(&mut left, &mut right);
            }
            let mut first = left.0.lock();
            let mut second = right.0.lock();
            if let (State::Root(a), State::Root(b)) = (&mut *first, &mut *second) {
                if let Some(class) = b
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .filter(|c| !c.is_unloaded())
                {
                    bind(a, &class)?;
                }
                *second = State::Joined(left.clone());
                return Ok(());
            }
        }
    }
}

#[derive(Debug)]
struct Group(Mutex<State>);

#[derive(Debug)]
enum State {
    Root(Option<Weak<Class>>),
    Joined(Arc<Group>),
}

impl Group {
    fn root(mut group: Arc<Self>) -> Arc<Self> {
        loop {
            let next = match &*group.0.lock() {
                State::Root(_) => None,
                State::Joined(next) => Some(next.clone()),
            };
            match next {
                Some(next) => group = next,
                None => return group,
            }
        }
    }

    fn bind(mut group: Arc<Self>, class: &Arc<Class>) -> Result<()> {
        loop {
            let next = match &mut *group.0.lock() {
                State::Root(current) => return bind(current, class),
                State::Joined(next) => next.clone(),
            };
            group = next;
        }
    }
}

fn bind(current: &mut Option<Weak<Class>>, class: &Arc<Class>) -> Result<()> {
    if let Some(existing) = current
        .as_ref()
        .and_then(Weak::upgrade)
        .filter(|c| !c.is_unloaded())
    {
        if !Arc::ptr_eq(&existing, class) {
            return Err(Error::LoadingConstraint(class.name().to_owned()));
        }
    } else {
        *current = Some(Arc::downgrade(class));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{ClassFile, ConstantPool};

    fn definition() -> Result<Arc<Class>> {
        let mut pool = ConstantPool::new();
        let this_class = pool.add_class("Value")?;
        Class::from(
            None,
            ClassFile {
                constant_pool: pool,
                this_class,
                ..Default::default()
            },
        )
    }

    #[test]
    fn constraints_bind_lazily_and_transitively() -> Result<()> {
        let value = definition()?;
        let other = definition()?;
        let (a, b, c, unrelated) = (
            LoaderBindings::default(),
            LoaderBindings::default(),
            LoaderBindings::default(),
            LoaderBindings::default(),
        );
        let name = value.java_name();
        a.constrain(&b, name)?;
        b.constrain(&c, name)?;
        c.record(&value)?;
        assert!(matches!(a.record(&other), Err(Error::LoadingConstraint(_))));
        unrelated.record(&other)?;
        assert!(matches!(
            unrelated.constrain(&b, name),
            Err(Error::LoadingConstraint(_))
        ));
        unrelated.record(&other)?;
        a.record(&value)?;
        b.record(&value)?;
        Ok(())
    }

    #[test]
    fn unloaded_custom_class_vacates_constraint_binding() -> Result<()> {
        let custom_loader =
            crate::ClassLoader::new_custom("custom", crate::ClassPath::new(Vec::new()));
        let mut pool = ConstantPool::new();
        let this_class = pool.add_class("Token")?;
        let unloaded = Class::from(
            Some(Arc::downgrade(&custom_loader)),
            ClassFile {
                constant_pool: pool,
                this_class,
                ..Default::default()
            },
        )?;
        let replacement = {
            let mut pool = ConstantPool::new();
            let this_class = pool.add_class("Token")?;
            Class::from(
                None,
                ClassFile {
                    constant_pool: pool,
                    this_class,
                    ..Default::default()
                },
            )?
        };
        let live_bindings = LoaderBindings::default();
        let dead_bindings = LoaderBindings::default();
        let name = unloaded.java_name();
        dead_bindings.record(&unloaded)?;
        dead_bindings.constrain(&live_bindings, name)?;
        assert!(matches!(
            live_bindings.record(&replacement),
            Err(Error::LoadingConstraint(_))
        ));

        custom_loader.mark_unloaded();
        assert!(unloaded.is_unloaded());
        assert_eq!(dead_bindings.loaded_classes().len(), 0);
        live_bindings.record(&replacement)?;
        assert_eq!(live_bindings.loaded_classes().len(), 1);
        Ok(())
    }

    #[test]
    fn constrained_group_rejoin_and_prune_dead_weak_root() -> Result<()> {
        let a = LoaderBindings::default();
        let b = LoaderBindings::default();
        let name = JavaString::from("Ephemeral");
        let name_ref = name.as_java_str();

        // Constrain twice to hit the same-root early return in `constrain`, plus both pointer orders.
        a.constrain(&b, name_ref)?;
        a.constrain(&b, name_ref)?;
        let c = LoaderBindings::default();
        let d = LoaderBindings::default();
        let name2 = JavaString::from("OrderTest");
        d.constrain(&c, name2.as_java_str())?;
        c.constrain(&a, name2.as_java_str())?;

        // Loaded binding with same class pointer hits fast-path read hit, and different class updates weak.
        let mut pool_s = ConstantPool::new();
        let idx_s = pool_s.add_class("SimpleLoaded")?;
        let cls_s = Class::from(
            None,
            ClassFile {
                constant_pool: pool_s,
                this_class: idx_s,
                ..Default::default()
            },
        )?;
        c.record(&cls_s)?;
        c.record(&cls_s)?;
        assert_eq!(c.loaded_classes().len(), 1);
        c.prune_unloaded();
        assert_eq!(c.loaded_classes().len(), 1);

        {
            let mut pool = ConstantPool::new();
            let this_class = pool.add_class("Ephemeral")?;
            let cls = Class::from(
                None,
                ClassFile {
                    constant_pool: pool,
                    this_class,
                    ..Default::default()
                },
            )?;
            a.record(&cls)?;
            // Constrained group has a live class.
            assert_eq!(b.loaded_classes().len(), 1);
            // Drop `cls` at end of scope so weak reference strong_count becomes 0.
        }
        a.prune_unloaded();
        assert_eq!(a.loaded_classes().len(), 0);
        assert_eq!(b.loaded_classes().len(), 0);
        Ok(())
    }
}
