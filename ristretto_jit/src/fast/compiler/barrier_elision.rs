//! Intra-procedural write-barrier elision and dominator-tree SSA fact propagation.

use super::ea::AllocKey;
use ahash::{AHashMap, AHashSet};
use cranelift::prelude::Value;

/// Compile-time known pure-ASCII (`1..=0x7F`, length `0..=8`) constant `java/lang/String`
/// bytes propagated from `ldc` string literals through dominators and inlined callees.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ConstAsciiString {
    pub(super) len: u8,
    pub(super) bytes: [u8; 8],
}

impl ConstAsciiString {
    pub(super) fn from_ascii_bytes(src: &[u8]) -> Option<Self> {
        if src.len() > 8 || !src.iter().all(|&b| b != 0 && b < 0x80) {
            return None;
        }
        let mut bytes = [0u8; 8];
        bytes[..src.len()].copy_from_slice(src);
        Some(Self {
            len: src.len() as u8,
            bytes,
        })
    }
}

/// Immutable reference properties tracked on a single-write scalar-replaced field or return value.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct VobjRefFact {
    pub(super) non_null: bool,
    pub(super) const_array_len: Option<u32>,
    pub(super) type_id: Option<u32>,
}

impl VobjRefFact {
    pub(super) fn is_empty(self) -> bool {
        !self.non_null && self.const_array_len.is_none() && self.type_id.is_none()
    }

    pub(super) fn intersect(self, other: Self) -> Self {
        Self {
            non_null: self.non_null && other.non_null,
            const_array_len: (self.const_array_len == other.const_array_len)
                .then_some(self.const_array_len)
                .flatten(),
            type_id: (self.type_id == other.type_id)
                .then_some(self.type_id)
                .flatten(),
        }
    }
}

/// Immutable SSA facts propagated down the bytecode CFG dominator tree.
#[derive(Clone, Default)]
pub(super) struct ImmutableFacts {
    pub(super) known_non_null: AHashSet<Value>,
    pub(super) known_nulls: AHashSet<Value>,
    pub(super) known_array_length: AHashMap<Value, Value>,
    pub(super) known_const_array_length: AHashMap<Value, u32>,
    pub(super) known_in_bounds: AHashSet<(Value, Value)>,
    pub(super) known_uint_upper_bound: AHashMap<Value, u32>,
    pub(super) vobj_ref_facts: AHashMap<(AllocKey, u32), VobjRefFact>,
    pub(super) known_type_id: AHashMap<Value, u32>,
    pub(super) known_type_id_set: AHashMap<Value, Vec<u32>>,
    pub(super) cha_verified_receivers: AHashSet<Value>,
    pub(super) immutable_fields: AHashMap<(Value, i32), Value>,
    pub(super) preexisting_objs: AHashSet<Value>,
    pub(super) known_const_ascii_string: AHashMap<Value, ConstAsciiString>,
}

impl ImmutableFacts {
    /// Intersects `other` into `self` (used when merging facts across multiple normal return sites
    /// of an inlined callee).
    pub(super) fn intersect_with(&mut self, other: &Self) {
        self.known_non_null
            .retain(|v| other.known_non_null.contains(v));
        self.known_nulls.retain(|v| other.known_nulls.contains(v));
        self.known_array_length
            .retain(|v, len| other.known_array_length.get(v) == Some(len));
        self.known_const_array_length
            .retain(|v, len| other.known_const_array_length.get(v) == Some(len));
        self.known_in_bounds
            .retain(|pair| other.known_in_bounds.contains(pair));
        self.known_uint_upper_bound.retain(|v, ub| {
            if let Some(&other_ub) = other.known_uint_upper_bound.get(v) {
                *ub = (*ub).max(other_ub);
                true
            } else {
                false
            }
        });
        self.vobj_ref_facts.retain(|k, fact| {
            if let Some(&other_fact) = other.vobj_ref_facts.get(k) {
                let merged = fact.intersect(other_fact);
                if merged.is_empty() {
                    false
                } else {
                    *fact = merged;
                    true
                }
            } else {
                false
            }
        });
        self.known_type_id
            .retain(|v, tid| other.known_type_id.get(v) == Some(tid));
        self.known_type_id_set
            .retain(|v, tids| other.known_type_id_set.get(v) == Some(tids));
        self.cha_verified_receivers
            .retain(|v| other.cha_verified_receivers.contains(v));
        self.immutable_fields
            .retain(|k, val| other.immutable_fields.get(k) == Some(val));
        self.preexisting_objs
            .retain(|v| other.preexisting_objs.contains(v));
        self.known_const_ascii_string
            .retain(|v, s| other.known_const_ascii_string.get(v) == Some(s));
    }
}

/// Flow-sensitive facts valid strictly across single-predecessor block edges (where no other path
/// can interleave calls, safepoints, local reassignments, or field stores).
#[derive(Clone, Default)]
pub(super) struct TransientFacts {
    pub(super) cha_epoch_verified: bool,
    pub(super) cached_fields: AHashMap<(Value, i32), (Value, bool)>,
    pub(super) known_non_null_locals: AHashSet<usize>,
}

impl TransientFacts {
    /// Intersects `other` into `self` across forward diamond merges whose predecessors have all
    /// already been emitted, preserving reference-typed cached field loads (which unlock downstream
    /// null/length/bounds-check elision) without extending primitive field live ranges across
    /// branches into register spills.
    pub(super) fn intersect_with(&mut self, other: &Self) {
        self.cha_epoch_verified &= other.cha_epoch_verified;
        self.cached_fields.retain(|k, &mut (val, is_ref)| {
            is_ref && other.cached_fields.get(k) == Some(&(val, true))
        });
        self.known_non_null_locals
            .retain(|slot| other.known_non_null_locals.contains(slot));
    }
}

/// Intra-procedural state for V8-style write-barrier elision and dominator-tree SSA fact
/// propagation (`known_non_null`, `known_array_length`, `known_type_id`, `cha_verified_receivers`).
#[derive(Default)]
pub(super) struct BarrierElisionState {
    fresh_young: AHashSet<Value>,
    unescaped_fresh: AHashSet<Value>,
    fresh_written_fields: AHashSet<(Value, u32)>,
    dirty_slots: AHashSet<(Value, u32)>,
    known_non_null: AHashSet<Value>,
    known_non_null_locals: AHashSet<usize>,
    val_local_slot: AHashMap<Value, usize>,
    known_nulls: AHashSet<Value>,
    known_array_length: AHashMap<Value, Value>,
    known_const_array_length: AHashMap<Value, u32>,
    known_in_bounds: AHashSet<(Value, Value)>,
    known_uint_upper_bound: AHashMap<Value, u32>,
    vobj_ref_facts: AHashMap<(AllocKey, u32), VobjRefFact>,
    known_type_id: AHashMap<Value, u32>,
    known_type_id_set: AHashMap<Value, Vec<u32>>,
    cha_verified_receivers: AHashSet<Value>,
    /// Single-threaded `wasm32` optimization: `true` after `cha_valid != 0` has been verified and
    /// no call, safepoint, or runtime helper capable of class loading has executed since.
    cha_epoch_verified: bool,
    /// Sticky flag recording whether `on_safepoint_or_call()` occurred anywhere in the current scope
    /// (used to preserve caller `cha_epoch_verified` across pure/call-free inlined callees).
    any_safepoint_or_call: bool,
    /// Intra-block / single-predecessor plain instance field load cache `(obj, byte_offset) -> (val, is_ref)`.
    cached_fields: AHashMap<(Value, i32), (Value, bool)>,
    /// Dominator-propagated trusted `final` field load cache `(obj, byte_offset) -> val`
    /// (persists across calls, safepoints, and loop backedges).
    immutable_fields: AHashMap<(Value, i32), Value>,
    /// Objects provably constructed before the current root method began (incoming parameters and
    /// references loaded from their trusted `final` fields), so their `final` fields cannot alias
    /// any local `<init>` write even when the method contains allocations.
    preexisting_objs: AHashSet<Value>,
    known_const_ascii_string: AHashMap<Value, ConstAsciiString>,
}

impl BarrierElisionState {
    pub(super) fn snapshot_immutable(&self) -> ImmutableFacts {
        ImmutableFacts {
            known_non_null: self.known_non_null.clone(),
            known_nulls: self.known_nulls.clone(),
            known_array_length: self.known_array_length.clone(),
            known_const_array_length: self.known_const_array_length.clone(),
            known_in_bounds: self.known_in_bounds.clone(),
            known_uint_upper_bound: self.known_uint_upper_bound.clone(),
            vobj_ref_facts: self.vobj_ref_facts.clone(),
            known_type_id: self.known_type_id.clone(),
            known_type_id_set: self.known_type_id_set.clone(),
            cha_verified_receivers: self.cha_verified_receivers.clone(),
            immutable_fields: self.immutable_fields.clone(),
            preexisting_objs: self.preexisting_objs.clone(),
            known_const_ascii_string: self.known_const_ascii_string.clone(),
        }
    }

    pub(super) fn snapshot_transient(&self) -> TransientFacts {
        TransientFacts {
            cha_epoch_verified: self.cha_epoch_verified,
            cached_fields: self.cached_fields.clone(),
            known_non_null_locals: self.known_non_null_locals.clone(),
        }
    }

    pub(super) fn restore_from_dominator(&mut self, dom: &ImmutableFacts) {
        self.fresh_young.clear();
        self.unescaped_fresh.clear();
        self.fresh_written_fields.clear();
        self.dirty_slots.clear();
        self.cha_epoch_verified = false;
        self.cached_fields.clear();
        self.val_local_slot.clear();
        self.known_non_null_locals.clear();
        self.known_non_null.clone_from(&dom.known_non_null);
        self.known_nulls.clone_from(&dom.known_nulls);
        self.known_array_length.clone_from(&dom.known_array_length);
        self.known_const_array_length
            .clone_from(&dom.known_const_array_length);
        self.known_in_bounds.clone_from(&dom.known_in_bounds);
        self.known_uint_upper_bound
            .clone_from(&dom.known_uint_upper_bound);
        self.vobj_ref_facts.clone_from(&dom.vobj_ref_facts);
        self.known_type_id.clone_from(&dom.known_type_id);
        self.known_type_id_set.clone_from(&dom.known_type_id_set);
        self.cha_verified_receivers
            .clone_from(&dom.cha_verified_receivers);
        self.immutable_fields.clone_from(&dom.immutable_fields);
        self.preexisting_objs.clone_from(&dom.preexisting_objs);
        self.known_const_ascii_string
            .clone_from(&dom.known_const_ascii_string);
    }

    pub(super) fn restore_transient(&mut self, trans: &TransientFacts) {
        self.cha_epoch_verified = trans.cha_epoch_verified;
        self.cached_fields.clone_from(&trans.cached_fields);
        self.known_non_null_locals
            .clone_from(&trans.known_non_null_locals);
    }

    #[cfg(test)]
    pub(super) fn on_block_boundary(&mut self) {
        self.fresh_young.clear();
        self.unescaped_fresh.clear();
        self.fresh_written_fields.clear();
        self.dirty_slots.clear();
        self.known_non_null.clear();
        self.known_array_length.clear();
        self.known_const_array_length.clear();
        self.known_in_bounds.clear();
        self.known_uint_upper_bound.clear();
        self.vobj_ref_facts.clear();
        self.known_type_id.clear();
        self.known_type_id_set.clear();
        self.cha_verified_receivers.clear();
        self.cha_epoch_verified = false;
        self.cached_fields.clear();
        self.immutable_fields.clear();
        self.preexisting_objs.clear();
        self.known_const_ascii_string.clear();
    }

    pub(super) fn on_safepoint_or_call(&mut self) {
        self.fresh_young.clear();
        self.unescaped_fresh.clear();
        self.fresh_written_fields.clear();
        self.dirty_slots.clear();
        self.cha_epoch_verified = false;
        self.any_safepoint_or_call = true;
        self.cached_fields.clear();
    }

    pub(super) fn had_safepoint_or_call(&self) -> bool {
        self.any_safepoint_or_call
    }

    pub(super) fn record_cha_epoch_verified(&mut self) {
        self.cha_epoch_verified = true;
    }

    pub(super) fn is_cha_epoch_verified(&self) -> bool {
        self.cha_epoch_verified
    }

    pub(super) fn record_field_load(&mut self, obj: Value, offset: i32, val: Value, is_ref: bool) {
        self.cached_fields.insert((obj, offset), (val, is_ref));
    }

    pub(super) fn record_immutable_field(&mut self, obj: Value, offset: i32, val: Value) {
        self.immutable_fields.insert((obj, offset), val);
    }

    pub(super) fn record_preexisting(&mut self, obj: Value) {
        self.preexisting_objs.insert(obj);
    }

    pub(super) fn is_preexisting(&self, obj: Value) -> bool {
        self.preexisting_objs.contains(&obj)
    }

    pub(super) fn record_const_ascii_string(&mut self, obj: Value, ascii: ConstAsciiString) {
        self.known_const_ascii_string.insert(obj, ascii);
    }

    pub(super) fn known_const_ascii_string(&self, obj: Value) -> Option<ConstAsciiString> {
        self.known_const_ascii_string.get(&obj).copied()
    }

    pub(super) fn known_field_load(&self, obj: Value, offset: i32) -> Option<Value> {
        self.cached_fields
            .get(&(obj, offset))
            .map(|&(v, _)| v)
            .or_else(|| self.immutable_fields.get(&(obj, offset)).copied())
    }

    pub(super) fn invalidate_field_offset(&mut self, offset: i32) {
        self.cached_fields.retain(|&(_, off), _| off != offset);
        self.immutable_fields.retain(|&(_, off), _| off != offset);
    }

    pub(super) fn invalidate_all_fields(&mut self) {
        self.cached_fields.clear();
    }

    pub(super) fn record_fresh_young(&mut self, obj: Value) {
        self.fresh_young.insert(obj);
        self.unescaped_fresh.insert(obj);
        self.known_non_null.insert(obj);
    }

    pub(super) fn is_fresh_young(&self, obj: Value) -> bool {
        self.fresh_young.contains(&obj)
    }

    pub(super) fn record_non_null(&mut self, obj: Value) {
        self.known_non_null.insert(obj);
        if let Some(&slot) = self.val_local_slot.get(&obj) {
            self.known_non_null_locals.insert(slot);
        }
    }

    pub(super) fn record_aload(&mut self, slot: usize, val: Value) {
        self.val_local_slot.insert(val, slot);
        if self.known_non_null_locals.contains(&slot) {
            self.known_non_null.insert(val);
        }
    }

    pub(super) fn record_astore(&mut self, slot: usize, val: Value) {
        self.val_local_slot.retain(|_, s| *s != slot);
        if self.known_non_null.contains(&val) {
            self.known_non_null_locals.insert(slot);
        } else {
            self.known_non_null_locals.remove(&slot);
        }
    }

    pub(super) fn record_known_null(&mut self, val: Value) {
        self.known_nulls.insert(val);
    }

    pub(super) fn is_known_null(&self, val: Value) -> bool {
        self.known_nulls.contains(&val)
    }

    pub(super) fn is_known_non_null(&self, obj: Value) -> bool {
        self.known_non_null.contains(&obj)
    }

    pub(super) fn record_array_length(&mut self, arr: Value, len: Value) {
        self.known_array_length.entry(arr).or_insert(len);
    }

    pub(super) fn known_array_length(&self, arr: Value) -> Option<Value> {
        self.known_array_length.get(&arr).copied()
    }

    pub(super) fn record_const_array_length(&mut self, arr: Value, len: u32) {
        self.known_const_array_length.insert(arr, len);
    }

    pub(super) fn known_const_array_length(&self, arr: Value) -> Option<u32> {
        self.known_const_array_length.get(&arr).copied()
    }

    pub(super) fn record_in_bounds(&mut self, arr: Value, index: Value) {
        self.known_in_bounds.insert((arr, index));
    }

    pub(super) fn is_known_in_bounds(&self, arr: Value, index: Value) -> bool {
        self.known_in_bounds.contains(&(arr, index))
    }

    pub(super) fn record_uint_upper_bound(&mut self, val: Value, upper: u32) {
        self.known_uint_upper_bound
            .entry(val)
            .and_modify(|cur| *cur = (*cur).min(upper))
            .or_insert(upper);
    }

    pub(super) fn known_uint_upper_bound(&self, val: Value) -> Option<u32> {
        self.known_uint_upper_bound.get(&val).copied()
    }

    pub(super) fn record_vobj_ref_fact(&mut self, key: (AllocKey, u32), fact: VobjRefFact) {
        if fact.is_empty() {
            self.vobj_ref_facts.remove(&key);
        } else {
            self.vobj_ref_facts.insert(key, fact);
        }
    }

    pub(super) fn clear_vobj_facts_for(&mut self, alloc_key: AllocKey) {
        self.vobj_ref_facts.retain(|&(ak, _), _| ak != alloc_key);
    }

    pub(super) fn known_vobj_ref_fact(&self, key: (AllocKey, u32)) -> Option<VobjRefFact> {
        self.vobj_ref_facts.get(&key).copied()
    }

    pub(super) fn ref_fact_for_value(&self, val: Value) -> VobjRefFact {
        VobjRefFact {
            non_null: self.known_non_null.contains(&val),
            const_array_len: self.known_const_array_length.get(&val).copied(),
            type_id: self.known_type_id.get(&val).copied(),
        }
    }

    pub(super) fn apply_ref_fact(&mut self, val: Value, fact: VobjRefFact) {
        if fact.non_null {
            self.record_non_null(val);
        }
        if let Some(len) = fact.const_array_len {
            self.record_const_array_length(val, len);
        }
        if let Some(tid) = fact.type_id {
            self.record_type_id(val, tid);
        }
    }

    /// Merges sound inter-procedural exit facts returned by an inlined callee back into the
    /// caller: single-write scalar-replaced field facts, caller-argument immutable facts, and
    /// optional return-value reference facts.
    pub(super) fn merge_inlined_exit_facts(
        &mut self,
        exit_facts: &ImmutableFacts,
        typed_args: &[(crate::control_flow_graph::StackType, Value)],
        ret_val_and_fact: Option<(Value, VobjRefFact)>,
    ) {
        for (&k, &fact) in &exit_facts.vobj_ref_facts {
            if !fact.is_empty() {
                self.vobj_ref_facts.insert(k, fact);
            }
        }
        for &(kind, val) in typed_args {
            if !matches!(kind, crate::control_flow_graph::StackType::Reference) {
                continue;
            }
            if exit_facts.known_non_null.contains(&val) {
                self.record_non_null(val);
            }
            if let Some(&len) = exit_facts.known_const_array_length.get(&val) {
                self.record_const_array_length(val, len);
            }
            if let Some(&tid) = exit_facts.known_type_id.get(&val) {
                self.record_type_id(val, tid);
            }
        }
        if let Some((ret_val, fact)) = ret_val_and_fact {
            self.apply_ref_fact(ret_val, fact);
        }
    }

    pub(super) fn record_type_id(&mut self, obj: Value, tid: u32) {
        self.known_type_id.insert(obj, tid);
        self.known_type_id_set.remove(&obj);
    }

    pub(super) fn known_type_id(&self, obj: Value) -> Option<u32> {
        self.known_type_id.get(&obj).copied()
    }

    pub(super) fn record_type_id_set(&mut self, obj: Value, tids: &[u32]) {
        if tids.len() == 1 {
            self.record_type_id(obj, tids[0]);
        } else if !tids.is_empty() && !self.known_type_id.contains_key(&obj) {
            self.known_type_id_set.insert(obj, tids.to_vec());
        }
    }

    pub(super) fn known_type_id_set(&self, obj: Value) -> Option<&[u32]> {
        self.known_type_id_set.get(&obj).map(Vec::as_slice)
    }

    pub(super) fn record_cha_verified(&mut self, obj: Value) {
        self.cha_verified_receivers.insert(obj);
    }

    /// Marks every object already proven to have existed before the current method began
    /// (`preexisting_objs`) as CHA-verified after `cha_valid != 0` passes: because JVM object
    /// runtime classes are immutable and CHA invalidation executes a fence/handshake before any
    /// overriding subclass can be instantiated, none of these objects can ever be an instance of
    /// a future overriding subclass.
    pub(super) fn record_all_preexisting_cha_verified(&mut self) {
        self.cha_verified_receivers
            .extend(self.preexisting_objs.iter().copied());
    }

    pub(super) fn is_cha_verified(&self, obj: Value) -> bool {
        self.cha_verified_receivers.contains(&obj)
    }

    pub(super) fn can_elide_satb_and_record_write(
        &mut self,
        owner_obj: Value,
        const_offset: Option<u32>,
        new_val: Value,
    ) -> bool {
        let elide = if let Some(off) = const_offset {
            self.unescaped_fresh.contains(&owner_obj)
                && self.fresh_written_fields.insert((owner_obj, off))
        } else {
            // A dynamic-offset store may write any field of `owner_obj`; stop assuming
            // remaining fields of `owner_obj` are untouched `null`.
            self.unescaped_fresh.remove(&owner_obj);
            false
        };
        // Once `new_val` is stored into any heap slot, treat it as escaped for subsequent stores.
        self.unescaped_fresh.remove(&new_val);
        elide
    }

    pub(super) fn can_elide_card_mark_and_record(
        &mut self,
        owner_obj: Value,
        const_offset: Option<u32>,
        new_val: Value,
    ) -> bool {
        if self.fresh_young.contains(&owner_obj) || self.known_nulls.contains(&new_val) {
            return true;
        }
        if let Some(off) = const_offset
            && !self.dirty_slots.insert((owner_obj, off))
        {
            return true;
        }
        false
    }

    pub(super) fn seed_for_inline(
        &self,
        typed_args: &[(crate::control_flow_graph::StackType, Value)],
    ) -> Self {
        let mut child = Self {
            cha_epoch_verified: self.cha_epoch_verified,
            vobj_ref_facts: self.vobj_ref_facts.clone(),
            ..Self::default()
        };
        for &(kind, val) in typed_args {
            if !matches!(kind, crate::control_flow_graph::StackType::Reference) {
                if let Some(&ub) = self.known_uint_upper_bound.get(&val) {
                    child.known_uint_upper_bound.insert(val, ub);
                }
                continue;
            }
            if self.fresh_young.contains(&val) {
                child.fresh_young.insert(val);
            }
            if self.unescaped_fresh.contains(&val) {
                child.unescaped_fresh.insert(val);
                for &(obj, off) in &self.fresh_written_fields {
                    if obj == val {
                        child.fresh_written_fields.insert((obj, off));
                    }
                }
            }
            if self.known_non_null.contains(&val) {
                child.known_non_null.insert(val);
            }
            if self.known_nulls.contains(&val) {
                child.known_nulls.insert(val);
            }
            if let Some(&len) = self.known_array_length.get(&val) {
                child.known_array_length.insert(val, len);
            }
            if let Some(&clen) = self.known_const_array_length.get(&val) {
                child.known_const_array_length.insert(val, clen);
            }
            if let Some(&tid) = self.known_type_id.get(&val) {
                child.known_type_id.insert(val, tid);
            }
            if let Some(tids) = self.known_type_id_set.get(&val) {
                child.known_type_id_set.insert(val, tids.clone());
            }
            if self.cha_verified_receivers.contains(&val) {
                child.cha_verified_receivers.insert(val);
            }
            if self.preexisting_objs.contains(&val) {
                child.preexisting_objs.insert(val);
            }
            if let Some(&ascii) = self.known_const_ascii_string.get(&val) {
                child.known_const_ascii_string.insert(val, ascii);
            }
            for &(obj, off) in &self.dirty_slots {
                if obj == val {
                    child.dirty_slots.insert((obj, off));
                }
            }
            let mut propagated_vals: Vec<Value> = Vec::new();
            for (&(obj, off), &cached) in &self.cached_fields {
                if obj == val {
                    child.cached_fields.insert((obj, off), cached);
                    propagated_vals.push(cached.0);
                }
            }
            for (&(obj, off), &cached) in &self.immutable_fields {
                if obj == val {
                    child.immutable_fields.insert((obj, off), cached);
                    propagated_vals.push(cached);
                }
            }
            for pv in propagated_vals {
                if self.known_non_null.contains(&pv) {
                    child.known_non_null.insert(pv);
                }
                if self.known_nulls.contains(&pv) {
                    child.known_nulls.insert(pv);
                }
                if let Some(&len) = self.known_array_length.get(&pv) {
                    child.known_array_length.insert(pv, len);
                }
                if let Some(&clen) = self.known_const_array_length.get(&pv) {
                    child.known_const_array_length.insert(pv, clen);
                }
                if let Some(&tid) = self.known_type_id.get(&pv) {
                    child.known_type_id.insert(pv, tid);
                }
                if let Some(tids) = self.known_type_id_set.get(&pv) {
                    child.known_type_id_set.insert(pv, tids.clone());
                }
                if self.cha_verified_receivers.contains(&pv) {
                    child.cha_verified_receivers.insert(pv);
                }
                if self.preexisting_objs.contains(&pv) {
                    child.preexisting_objs.insert(pv);
                }
                if let Some(&ascii) = self.known_const_ascii_string.get(&pv) {
                    child.known_const_ascii_string.insert(pv, ascii);
                }
            }
        }
        child
    }
}

#[cfg(test)]
mod barrier_elision_tests {
    use super::BarrierElisionState;
    use crate::control_flow_graph::StackType;
    use cranelift::prelude::Value;

    #[test]
    fn fresh_young_elides_first_satb_and_all_card_marks_until_safepoint() {
        let mut state = BarrierElisionState::default();
        let obj = Value::from_u32(1);
        let child = Value::from_u32(2);
        state.record_fresh_young(obj);

        assert!(state.is_known_non_null(obj));
        // First write to field +16 on unescaped fresh object: elides both SATB and card mark.
        assert!(state.can_elide_satb_and_record_write(obj, Some(16), child));
        assert!(state.can_elide_card_mark_and_record(obj, Some(16), child));
        // First write to distinct field +24: still elides both SATB and card mark.
        assert!(state.can_elide_satb_and_record_write(obj, Some(24), child));
        assert!(state.can_elide_card_mark_and_record(obj, Some(24), child));
        // Second write to field +16: SATB is re-enabled (previous value non-null), card still elided.
        assert!(!state.can_elide_satb_and_record_write(obj, Some(16), child));
        assert!(state.can_elide_card_mark_and_record(obj, Some(16), child));

        // After a safepoint/call, `fresh_young` is cleared (object may have promoted) while
        // `known_non_null` survives within the same basic block.
        state.on_safepoint_or_call();
        assert!(state.is_known_non_null(obj));
        assert!(!state.can_elide_satb_and_record_write(obj, Some(32), child));
        assert!(!state.can_elide_card_mark_and_record(obj, Some(32), child));
    }

    #[test]
    fn escaping_fresh_object_reenables_satb_but_preserves_card_elision() {
        let mut state = BarrierElisionState::default();
        let fresh = Value::from_u32(1);
        let holder = Value::from_u32(2);
        let other = Value::from_u32(3);
        state.record_fresh_young(fresh);

        // Storing `fresh` into `holder` escapes `fresh` to other threads.
        assert!(!state.can_elide_satb_and_record_write(holder, Some(16), fresh));
        assert!(!state.can_elide_card_mark_and_record(holder, Some(16), fresh));

        // Subsequent write to an unwritten field of `fresh` cannot elide SATB (another thread
        // could have mutated it), but card mark is still elided until a safepoint.
        assert!(!state.can_elide_satb_and_record_write(fresh, Some(24), other));
        assert!(state.can_elide_card_mark_and_record(fresh, Some(24), other));
    }

    #[test]
    fn known_null_and_same_slot_coalescing_respect_card_boundaries() {
        let mut state = BarrierElisionState::default();
        let old = Value::from_u32(1);
        let val = Value::from_u32(2);
        let null_v = Value::from_u32(3);
        state.record_known_null(null_v);

        // Null store skips card mark even after a safepoint/block boundary, but keeps SATB.
        assert!(!state.can_elide_satb_and_record_write(old, Some(16), null_v));
        assert!(state.can_elide_card_mark_and_record(old, Some(16), null_v));

        // Non-null store to +16 dirties card once; second store to +16 coalesces.
        assert!(!state.can_elide_card_mark_and_record(old, Some(16), val));
        assert!(state.can_elide_card_mark_and_record(old, Some(16), val));
        // Store to distinct offset +24 does NOT coalesce (may straddle a 512 B card boundary).
        assert!(!state.can_elide_card_mark_and_record(old, Some(24), val));

        // Block boundary clears coalescing and non-null facts, keeping immutable `known_nulls`.
        state.on_block_boundary();
        assert!(!state.can_elide_card_mark_and_record(old, Some(16), val));
        assert!(state.can_elide_card_mark_and_record(old, Some(16), null_v));
    }

    #[test]
    fn seed_for_inline_propagates_fresh_young_and_written_fields() {
        let mut parent = BarrierElisionState::default();
        let fresh = Value::from_u32(10);
        let arg = Value::from_u32(11);
        let null_v = Value::from_u32(12);
        parent.record_fresh_young(fresh);
        parent.record_known_null(null_v);
        assert!(parent.can_elide_satb_and_record_write(fresh, Some(16), arg));

        let mut child = parent.seed_for_inline(&[
            (StackType::Reference, fresh),
            (StackType::Reference, null_v),
        ]);
        assert!(child.is_known_non_null(fresh));
        // Field +16 was already written in caller -> SATB not elided.
        assert!(!child.can_elide_satb_and_record_write(fresh, Some(16), arg));
        // Field +24 was not yet written -> both SATB and card mark elided in inlined callee!
        assert!(child.can_elide_satb_and_record_write(fresh, Some(24), arg));
        assert!(child.can_elide_card_mark_and_record(fresh, Some(24), arg));
        // Known null passed into callee skips card mark.
        assert!(child.can_elide_card_mark_and_record(arg, Some(16), null_v));
    }

    #[test]
    fn jit_sin_cos_match_openjdk_fdlibm_fft_signs_and_remainder() {
        use super::super::{jit_cos, jit_drem, jit_frem, jit_sin};
        fn fft(a: &mut [(f64, f64)]) {
            let n = a.len();
            if n <= 1 {
                return;
            }
            let mut even: Vec<(f64, f64)> = (0..n / 2).map(|i| a[2 * i]).collect();
            let mut odd: Vec<(f64, f64)> = (0..n / 2).map(|i| a[2 * i + 1]).collect();
            fft(&mut even);
            fft(&mut odd);
            for k in 0..n / 2 {
                #[expect(clippy::cast_precision_loss)]
                let angle = -2.0 * std::f64::consts::PI * (k as f64) / (n as f64);
                let (wr, wi) = (jit_cos(angle), jit_sin(angle));
                let (or, oi) = odd[k];
                #[expect(clippy::suboptimal_flops, reason = "match Java dmul + dadd/dsub")]
                let (tr, ti) = (wr * or - wi * oi, wr * oi + wi * or);
                let (er, ei) = even[k];
                a[k] = (er + tr, ei + ti);
                a[k + n / 2] = (er - tr, ei - ti);
            }
        }

        let mut signal = [
            (1.0, 0.0),
            (2.0, 0.0),
            (3.0, 0.0),
            (4.0, 0.0),
            (0.0, 0.0),
            (0.0, 0.0),
            (0.0, 0.0),
            (0.0, 0.0),
        ];
        fft(&mut signal);
        for c in &mut signal {
            c.1 = -c.1;
        }
        fft(&mut signal);
        let n = 8.0f64;
        for c in &mut signal {
            c.1 = -c.1;
            c.0 /= n;
            c.1 /= n;
        }
        // Matches OpenJDK `FdLibm` output across Linux, macOS, and Windows.
        let formatted: Vec<String> = signal
            .iter()
            .map(|(r, i)| format!("{r:.3} + {i:.3}i"))
            .collect();
        assert_eq!(
            formatted,
            vec![
                "1.000 + -0.000i",
                "2.000 + -0.000i",
                "3.000 + 0.000i",
                "4.000 + 0.000i",
                "0.000 + -0.000i",
                "0.000 + 0.000i",
                "0.000 + -0.000i",
                "0.000 + -0.000i",
            ]
        );
        assert!((jit_frem(7.5, 2.0) - 1.5).abs() < f32::EPSILON);
        assert!((jit_drem(7.5, 2.0) - 1.5).abs() < f64::EPSILON);

        // Cover remaining edge paths in BarrierElisionState & ImmutableFacts::intersect_with.
        let mut st = BarrierElisionState::default();
        let v1 = Value::from_u32(1);
        let v2 = Value::from_u32(2);
        let k1 = ((0usize, 10usize), 16u32);
        let k2 = ((0usize, 20usize), 24u32);
        st.record_uint_upper_bound(v1, 100);
        st.record_uint_upper_bound(v1, 50);
        assert_eq!(st.known_uint_upper_bound(v1), Some(50));
        st.record_type_id_set(v1, &[7]);
        assert_eq!(st.known_type_id(v1), Some(7));
        st.record_type_id_set(v2, &[8, 9]);
        let child = st.seed_for_inline(&[(StackType::Reference, v2)]);
        assert_eq!(child.known_type_id_set(v2), Some(&[8u32, 9][..]));

        let mut f_a = st.snapshot_immutable();
        let mut f_b = st.snapshot_immutable();
        f_a.vobj_ref_facts.insert(
            k1,
            super::VobjRefFact {
                non_null: false,
                const_array_len: Some(4),
                type_id: None,
            },
        );
        f_a.vobj_ref_facts.insert(
            k2,
            super::VobjRefFact {
                non_null: true,
                const_array_len: None,
                type_id: None,
            },
        );
        f_b.vobj_ref_facts.insert(
            k1,
            super::VobjRefFact {
                non_null: false,
                const_array_len: Some(8),
                type_id: None,
            },
        );
        f_a.intersect_with(&f_b);
        assert!(f_a.vobj_ref_facts.is_empty());

        let mut st2 = BarrierElisionState::default();
        st2.merge_inlined_exit_facts(&f_b, &[], None);
        assert!(st2.known_vobj_ref_fact(k1).is_some());
    }
}
