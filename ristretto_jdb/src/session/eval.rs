//! Java expression evaluation, method invocation, and variable/field/array assignment.

use super::DebugSession;
use super::ops::{
    Numeric, coerce_arguments, coerce_value, eval_float_binary, eval_int_binary, eval_long_binary,
    eval_unary, to_numeric, value_to_bool, value_to_i32,
};
use crate::client::{FieldInfo, MethodInfo};
use crate::error::{Error, Result};
use crate::expr::{BinaryOp, Expr, Literal, parse_assignment, parse_expr};
use crate::protocol::{
    InvokeOptions, Tag, TaggedObjectId, TaggedValue, TypeTag, parse_method_param_tags,
    signature_to_type_name,
};

impl DebugSession {
    /// Evaluates a Java expression string in the context of the current thread and stack frame.
    ///
    /// # Errors
    /// Returns [`Error::Evaluation`], [`Error::NotFound`], or a JDWP error.
    pub fn eval(&mut self, expr_str: &str) -> Result<TaggedValue> {
        let ast = parse_expr(expr_str)?;
        self.eval_ast(&ast)
    }

    /// Evaluates and performs a `set <lvalue> = <expr>` assignment, returning the assigned value.
    ///
    /// # Errors
    /// Returns [`Error::Evaluation`], [`Error::NotFound`], or a JDWP error.
    pub fn set_expression(&mut self, assignment: &str) -> Result<TaggedValue> {
        let (lhs, rhs_ast) = parse_assignment(assignment)?;
        let rhs_val = self.eval_ast(&rhs_ast)?;
        self.assign_lvalue(&lhs, rhs_val)
    }

    fn eval_ast(&mut self, expr: &Expr) -> Result<TaggedValue> {
        match expr {
            Expr::Literal(lit) => self.eval_literal(lit),
            Expr::This => {
                let (tid, frame) = self.current_frame()?;
                let obj = self.client.stack_frame_this_object(tid, frame.frame_id)?;
                if obj.is_null() {
                    return Err(Error::Evaluation(
                        "'this' is not available in a static method".to_string(),
                    ));
                }
                Ok(tagged_object_to_value(obj))
            }
            Expr::Ident(name) => self.eval_ident(name),
            Expr::FieldAccess { target, name } => self.eval_field_access(target, name),
            Expr::Index { array, index } => {
                let arr_val = self.eval_ast(array)?;
                let idx_val = self.eval_ast(index)?;
                let arr_id = match arr_val {
                    TaggedValue::Array(id) if id != 0 => id,
                    TaggedValue::Array(0) | TaggedValue::Object(0) => {
                        return Err(Error::Evaluation(
                            "NullPointerException on array".to_string(),
                        ));
                    }
                    other => {
                        return Err(Error::Evaluation(format!(
                            "cannot index non-array value: {:?}",
                            other.tag()
                        )));
                    }
                };
                let idx = value_to_i32(&idx_val)?;
                let mut vals = self.client.array_get_values(arr_id, idx, 1)?;
                vals.pop()
                    .ok_or_else(|| Error::Evaluation("empty array read result".to_string()))
            }
            Expr::Call { target, name, args } => self.eval_call(target.as_deref(), name, args),
            Expr::New { class_name, args } => self.eval_new(class_name, args),
            Expr::Unary { op, expr } => {
                let val = self.eval_ast(expr)?;
                eval_unary(*op, &val)
            }
            Expr::Binary { op, left, right } => {
                // Short-circuit boolean operators.
                if *op == BinaryOp::And {
                    let l = self.eval_ast(left)?;
                    let lb = value_to_bool(&l)?;
                    if !lb {
                        return Ok(TaggedValue::Boolean(false));
                    }
                    let r = self.eval_ast(right)?;
                    return Ok(TaggedValue::Boolean(value_to_bool(&r)?));
                }
                if *op == BinaryOp::Or {
                    let l = self.eval_ast(left)?;
                    let lb = value_to_bool(&l)?;
                    if lb {
                        return Ok(TaggedValue::Boolean(true));
                    }
                    let r = self.eval_ast(right)?;
                    return Ok(TaggedValue::Boolean(value_to_bool(&r)?));
                }
                let l = self.eval_ast(left)?;
                let r = self.eval_ast(right)?;
                self.eval_binary(*op, &l, &r)
            }
        }
    }

    fn eval_literal(&self, lit: &Literal) -> Result<TaggedValue> {
        Ok(match lit {
            Literal::Null => TaggedValue::Object(0),
            Literal::Bool(v) => TaggedValue::Boolean(*v),
            Literal::Int(v) => TaggedValue::Int(*v),
            Literal::Long(v) => TaggedValue::Long(*v),
            Literal::Float(v) => TaggedValue::Float(*v),
            Literal::Double(v) => TaggedValue::Double(*v),
            Literal::Char(v) => TaggedValue::Char(*v),
            Literal::String(s) => {
                let id = self.client.vm_create_string(s)?;
                TaggedValue::String(id)
            }
        })
    }

    fn eval_ident(&mut self, name: &str) -> Result<TaggedValue> {
        let (tid, frame) = self.current_frame()?;

        // 1. Check live local variables in current frame.
        if let Some(table) = self.variable_table(frame.location.class_id, frame.location.method_id)
            && let Some(slot) = table
                .slots
                .iter()
                .find(|s| s.name == name && s.is_live_at(frame.location.index))
            && let Some(tag) = Tag::from_signature(&slot.signature)
        {
            let mut vals =
                self.client
                    .stack_frame_get_values(tid, frame.frame_id, &[(slot.slot, tag)])?;
            if let Some(val) = vals.pop() {
                return Ok(val);
            }
        }

        // 2. Check instance fields of `this`.
        if let Ok(this_obj) = self.client.stack_frame_this_object(tid, frame.frame_id)
            && !this_obj.is_null()
            && let Ok((_, class_id)) = self.client.object_reference_type(this_obj.object_id)
            && let Ok(fields) = self.all_fields_for_class(class_id)
            && let Some((decl_cid, field)) = fields.into_iter().find(|(_, f)| f.name == name)
        {
            return self.read_field_value(Some(this_obj.object_id), decl_cid, &field);
        }

        // 3. Check static fields of the current frame's class.
        if let Ok(fields) = self.all_fields_for_class(frame.location.class_id)
            && let Some((decl_cid, field)) = fields
                .into_iter()
                .find(|(_, f)| f.is_static() && f.name == name)
        {
            return self.read_field_value(None, decl_cid, &field);
        }

        Err(Error::NotFound(format!("unknown identifier '{name}'")))
    }

    fn eval_field_access(&mut self, target: &Expr, name: &str) -> Result<TaggedValue> {
        // First try evaluating target as a runtime expression (local/field/call).
        if let Ok(receiver) = self.eval_ast(target) {
            if name == "length"
                && let TaggedValue::Array(arr_id) = receiver
            {
                if arr_id == 0 {
                    return Err(Error::Evaluation("NullPointerException".to_string()));
                }
                return Ok(TaggedValue::Int(self.client.array_length(arr_id)?));
            }
            let obj_id = receiver.as_object_id().ok_or_else(|| {
                Error::Evaluation(format!("cannot access field '{name}' on primitive value"))
            })?;
            if obj_id == 0 {
                return Err(Error::Evaluation("NullPointerException".to_string()));
            }
            let (_, class_id) = self.client.object_reference_type(obj_id)?;
            let fields = self.all_fields_for_class(class_id)?;
            let (decl_cid, field) = fields
                .into_iter()
                .find(|(_, f)| f.name == name)
                .ok_or_else(|| Error::NotFound(format!("field '{name}' not found")))?;
            return self.read_field_value(Some(obj_id), decl_cid, &field);
        }

        // Otherwise interpret `target` as a class name (e.g. `java.lang.System` or `MyClass`).
        if let Some(class_name) = expr_as_dotted_name(target)
            && let Some((_, class_id)) = self.resolve_class_by_name(&class_name)?
        {
            let fields = self.all_fields_for_class(class_id)?;
            let (decl_cid, field) = fields
                .into_iter()
                .find(|(_, f)| f.is_static() && f.name == name)
                .ok_or_else(|| {
                    Error::NotFound(format!("static field '{class_name}.{name}' not found"))
                })?;
            return self.read_field_value(None, decl_cid, &field);
        }

        Err(Error::NotFound(format!(
            "cannot resolve field access '.{name}'"
        )))
    }

    fn eval_call(
        &mut self,
        target: Option<&Expr>,
        method_name: &str,
        arg_exprs: &[Expr],
    ) -> Result<TaggedValue> {
        let mut evaluated_args = Vec::with_capacity(arg_exprs.len());
        for arg in arg_exprs {
            evaluated_args.push(self.eval_ast(arg)?);
        }
        let tid = self.require_current_thread()?;
        match target {
            None => self.eval_unqualified_call(tid, method_name, &evaluated_args),
            Some(recv_expr) => {
                self.eval_qualified_call(tid, recv_expr, method_name, &evaluated_args)
            }
        }
    }

    fn eval_unqualified_call(
        &mut self,
        tid: u64,
        method_name: &str,
        evaluated_args: &[TaggedValue],
    ) -> Result<TaggedValue> {
        let (_, frame) = self.current_frame()?;
        if let Ok(this_obj) = self.client.stack_frame_this_object(tid, frame.frame_id)
            && !this_obj.is_null()
            && let Ok((_, class_id)) = self.client.object_reference_type(this_obj.object_id)
            && let Some((decl_cid, method, coerced)) =
                self.find_matching_method(class_id, method_name, evaluated_args, false)?
        {
            return self.invoke_instance_method(
                this_obj.object_id,
                tid,
                decl_cid,
                method.method_id,
                &coerced,
            );
        }
        if let Some((decl_cid, method, coerced)) =
            self.find_matching_method(frame.location.class_id, method_name, evaluated_args, true)?
        {
            return self.invoke_static_method(
                TypeTag::Class,
                decl_cid,
                tid,
                method.method_id,
                &coerced,
            );
        }
        Err(Error::NotFound(format!(
            "method '{method_name}' with {} argument(s) not found",
            evaluated_args.len()
        )))
    }

    fn eval_qualified_call(
        &mut self,
        tid: u64,
        recv_expr: &Expr,
        method_name: &str,
        evaluated_args: &[TaggedValue],
    ) -> Result<TaggedValue> {
        if let Ok(receiver) = self.eval_ast(recv_expr) {
            let obj_id = receiver.as_object_id().ok_or_else(|| {
                Error::Evaluation(format!(
                    "cannot invoke method '{method_name}' on primitive value"
                ))
            })?;
            if obj_id == 0 {
                return Err(Error::Evaluation("NullPointerException".to_string()));
            }
            let (_, class_id) = self.client.object_reference_type(obj_id)?;
            let (decl_cid, method, coerced) = self
                .find_matching_method(class_id, method_name, evaluated_args, false)?
                .ok_or_else(|| {
                    Error::NotFound(format!(
                        "method '{method_name}' with {} argument(s) not found",
                        evaluated_args.len()
                    ))
                })?;
            return if method.is_static() {
                self.invoke_static_method(TypeTag::Class, decl_cid, tid, method.method_id, &coerced)
            } else {
                self.invoke_instance_method(obj_id, tid, decl_cid, method.method_id, &coerced)
            };
        }

        if let Some(class_name) = expr_as_dotted_name(recv_expr)
            && let Some((type_tag, class_id)) = self.resolve_class_by_name(&class_name)?
        {
            let (decl_cid, method, coerced) = self
                .find_matching_method(class_id, method_name, evaluated_args, true)?
                .ok_or_else(|| {
                    Error::NotFound(format!(
                        "static method '{class_name}.{method_name}' not found"
                    ))
                })?;
            return self.invoke_static_method(type_tag, decl_cid, tid, method.method_id, &coerced);
        }

        Err(Error::NotFound(format!(
            "cannot resolve target for method call '{method_name}'"
        )))
    }

    fn eval_new(&mut self, class_name: &str, arg_exprs: &[Expr]) -> Result<TaggedValue> {
        let mut evaluated_args = Vec::with_capacity(arg_exprs.len());
        for arg in arg_exprs {
            evaluated_args.push(self.eval_ast(arg)?);
        }
        let tid = self.require_current_thread()?;
        let (_, class_id) = self
            .resolve_class_by_name(class_name)?
            .ok_or_else(|| Error::NotFound(format!("class '{class_name}' not loaded")))?;
        let (_, ctor, coerced) = self
            .find_matching_method(class_id, "<init>", &evaluated_args, false)?
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "constructor '{class_name}' with {} argument(s) not found",
                    evaluated_args.len()
                ))
            })?;
        let res = self.client.class_new_instance(
            class_id,
            tid,
            ctor.method_id,
            &coerced,
            InvokeOptions::SINGLE_THREADED,
        )?;
        if !res.exception.is_null() {
            return Err(Error::Evaluation(self.describe_exception(res.exception)));
        }
        Ok(tagged_object_to_value(res.new_object))
    }

    fn invoke_instance_method(
        &mut self,
        object_id: u64,
        thread_id: u64,
        decl_class_id: u64,
        method_id: u64,
        args: &[TaggedValue],
    ) -> Result<TaggedValue> {
        let res = self.client.object_invoke_method(
            object_id,
            thread_id,
            decl_class_id,
            method_id,
            args,
            InvokeOptions::SINGLE_THREADED,
        )?;
        if !res.exception.is_null() {
            return Err(Error::Evaluation(self.describe_exception(res.exception)));
        }
        Ok(res.return_value)
    }

    fn invoke_static_method(
        &mut self,
        type_tag: TypeTag,
        class_id: u64,
        thread_id: u64,
        method_id: u64,
        args: &[TaggedValue],
    ) -> Result<TaggedValue> {
        let res = if type_tag == TypeTag::Interface {
            self.client.interface_invoke_method(
                class_id,
                thread_id,
                method_id,
                args,
                InvokeOptions::SINGLE_THREADED,
            )?
        } else {
            self.client.class_invoke_method(
                class_id,
                thread_id,
                method_id,
                args,
                InvokeOptions::SINGLE_THREADED,
            )?
        };
        if !res.exception.is_null() {
            return Err(Error::Evaluation(self.describe_exception(res.exception)));
        }
        Ok(res.return_value)
    }

    fn describe_exception(&mut self, exc: TaggedObjectId) -> String {
        let cname = self
            .client
            .object_reference_type(exc.object_id)
            .ok()
            .and_then(|(_, cid)| self.class_name(cid).ok())
            .unwrap_or_else(|| "java.lang.Throwable".to_string());
        format!(
            "Exception thrown during invocation: {cname}(id={})",
            exc.object_id
        )
    }

    fn find_matching_method(
        &mut self,
        class_id: u64,
        name: &str,
        args: &[TaggedValue],
        static_only: bool,
    ) -> Result<Option<(u64, MethodInfo, Vec<TaggedValue>)>> {
        let mut queue = vec![class_id];
        let mut visited = Vec::new();
        while let Some(cid) = queue.first().copied() {
            queue.remove(0);
            if cid == 0 || visited.contains(&cid) {
                continue;
            }
            visited.push(cid);
            let methods = self.methods_for_class(cid)?;
            for method in methods {
                if method.name != name {
                    continue;
                }
                if static_only && !method.is_static() {
                    continue;
                }
                if let Some((param_tags, _)) = parse_method_param_tags(&method.signature)
                    && param_tags.len() == args.len()
                    && let Some(coerced) = coerce_arguments(args, &param_tags)
                {
                    return Ok(Some((cid, method, coerced)));
                }
            }
            if let Ok(super_id) = self.client.class_superclass(cid)
                && super_id != 0
            {
                queue.push(super_id);
            }
            if let Ok(ifaces) = self.client.ref_type_interfaces(cid) {
                queue.extend(ifaces);
            }
        }
        Ok(None)
    }

    fn resolve_class_by_name(&self, name: &str) -> Result<Option<(TypeTag, u64)>> {
        if let Some(found) = self.find_loaded_class(name)? {
            return Ok(Some(found));
        }
        if !name.contains('.') {
            let java_lang = format!("java.lang.{name}");
            if let Some(found) = self.find_loaded_class(&java_lang)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn read_field_value(
        &self,
        object_id: Option<u64>,
        decl_class_id: u64,
        field: &FieldInfo,
    ) -> Result<TaggedValue> {
        let mut vals = if field.is_static() {
            self.client
                .ref_type_get_values(decl_class_id, &[field.field_id])?
        } else {
            let oid = object_id.ok_or_else(|| {
                Error::Evaluation(format!(
                    "cannot access instance field '{}' without an object",
                    field.name
                ))
            })?;
            self.client.object_get_values(oid, &[field.field_id])?
        };
        vals.pop()
            .ok_or_else(|| Error::NotFound(format!("empty field value for '{}'", field.name)))
    }

    fn assign_lvalue(&mut self, lhs: &Expr, value: TaggedValue) -> Result<TaggedValue> {
        match lhs {
            Expr::Ident(name) => self.assign_ident(name, value),
            Expr::FieldAccess { target, name } => self.assign_field_access(target, name, value),
            Expr::Index { array, index } => self.assign_array_index(array, index, value),
            _ => Err(Error::Evaluation("invalid assignment target".to_string())),
        }
    }

    fn assign_ident(&mut self, name: &str, value: TaggedValue) -> Result<TaggedValue> {
        let (tid, frame) = self.current_frame()?;
        if let Some(table) = self.variable_table(frame.location.class_id, frame.location.method_id)
            && let Some(slot) = table
                .slots
                .iter()
                .find(|s| s.name == name && s.is_live_at(frame.location.index))
            && let Some(target_tag) = Tag::from_signature(&slot.signature)
        {
            let coerced = coerce_value(&value, target_tag).ok_or_else(|| {
                Error::Evaluation(format!(
                    "cannot assign {:?} to variable '{}' of type {}",
                    value.tag(),
                    name,
                    signature_to_type_name(&slot.signature)
                ))
            })?;
            self.client
                .stack_frame_set_values(tid, frame.frame_id, &[(slot.slot, coerced)])?;
            return Ok(coerced);
        }

        if let Ok(this_obj) = self.client.stack_frame_this_object(tid, frame.frame_id)
            && !this_obj.is_null()
            && let Ok((_, class_id)) = self.client.object_reference_type(this_obj.object_id)
            && let Ok(fields) = self.all_fields_for_class(class_id)
            && let Some((decl_cid, field)) = fields.into_iter().find(|(_, f)| f.name == name)
        {
            return self.write_field_value(Some(this_obj.object_id), decl_cid, &field, &value);
        }

        if let Ok(fields) = self.all_fields_for_class(frame.location.class_id)
            && let Some((decl_cid, field)) = fields
                .into_iter()
                .find(|(_, f)| f.is_static() && f.name == name)
        {
            return self.write_field_value(None, decl_cid, &field, &value);
        }

        Err(Error::NotFound(format!("unknown lvalue '{name}'")))
    }

    fn assign_field_access(
        &mut self,
        target: &Expr,
        name: &str,
        value: TaggedValue,
    ) -> Result<TaggedValue> {
        if let Ok(receiver) = self.eval_ast(target) {
            let oid = receiver.as_object_id().ok_or_else(|| {
                Error::Evaluation("cannot assign field on primitive value".to_string())
            })?;
            if oid == 0 {
                return Err(Error::Evaluation("NullPointerException".to_string()));
            }
            let (_, class_id) = self.client.object_reference_type(oid)?;
            let fields = self.all_fields_for_class(class_id)?;
            let (decl_cid, field) = fields
                .into_iter()
                .find(|(_, f)| f.name == name)
                .ok_or_else(|| Error::NotFound(format!("field '{name}' not found")))?;
            return self.write_field_value(Some(oid), decl_cid, &field, &value);
        }
        if let Some(class_name) = expr_as_dotted_name(target)
            && let Some((_, class_id)) = self.resolve_class_by_name(&class_name)?
        {
            let fields = self.all_fields_for_class(class_id)?;
            let (decl_cid, field) = fields
                .into_iter()
                .find(|(_, f)| f.is_static() && f.name == name)
                .ok_or_else(|| {
                    Error::NotFound(format!("static field '{class_name}.{name}' not found"))
                })?;
            return self.write_field_value(None, decl_cid, &field, &value);
        }
        Err(Error::NotFound(format!(
            "cannot resolve assignment target '.{name}'"
        )))
    }

    fn assign_array_index(
        &mut self,
        array: &Expr,
        index: &Expr,
        value: TaggedValue,
    ) -> Result<TaggedValue> {
        let arr_val = self.eval_ast(array)?;
        let idx_val = self.eval_ast(index)?;
        let arr_id = match arr_val {
            TaggedValue::Array(id) if id != 0 => id,
            _ => {
                return Err(Error::Evaluation(
                    "assignment target is not a non-null array".to_string(),
                ));
            }
        };
        let idx = value_to_i32(&idx_val)?;
        let (_, arr_type_id) = self.client.object_reference_type(arr_id)?;
        let arr_sig = self.class_signature(arr_type_id)?;
        let elem_sig = arr_sig
            .strip_prefix('[')
            .ok_or_else(|| Error::Evaluation("invalid array signature".to_string()))?;
        let elem_tag = Tag::from_signature(elem_sig)
            .ok_or_else(|| Error::Evaluation("unknown array element tag".to_string()))?;
        let coerced = coerce_value(&value, elem_tag).ok_or_else(|| {
            Error::Evaluation(format!(
                "cannot store {:?} into array of type {}",
                value.tag(),
                signature_to_type_name(elem_sig)
            ))
        })?;
        self.client
            .array_set_values(arr_id, idx, &[coerced.to_untagged()])?;
        Ok(coerced)
    }

    fn write_field_value(
        &self,
        object_id: Option<u64>,
        decl_class_id: u64,
        field: &FieldInfo,
        value: &TaggedValue,
    ) -> Result<TaggedValue> {
        let target_tag = Tag::from_signature(&field.signature)
            .ok_or_else(|| Error::Evaluation(format!("unknown field tag for '{}'", field.name)))?;
        let coerced = coerce_value(value, target_tag).ok_or_else(|| {
            Error::Evaluation(format!(
                "cannot assign {:?} to field '{}' of type {}",
                value.tag(),
                field.name,
                signature_to_type_name(&field.signature)
            ))
        })?;
        let untagged = coerced.to_untagged();
        if field.is_static() {
            self.client
                .class_set_values(decl_class_id, &[(field.field_id, untagged)])?;
        } else {
            let oid = object_id.ok_or_else(|| {
                Error::Evaluation(format!(
                    "cannot set instance field '{}' without an object",
                    field.name
                ))
            })?;
            self.client
                .object_set_values(oid, &[(field.field_id, untagged)])?;
        }
        Ok(coerced)
    }

    fn eval_binary(
        &mut self,
        op: BinaryOp,
        left: &TaggedValue,
        right: &TaggedValue,
    ) -> Result<TaggedValue> {
        // String concatenation with `+`.
        if op == BinaryOp::Add
            && (matches!(left, TaggedValue::String(_)) || matches!(right, TaggedValue::String(_)))
        {
            let ls = self.value_to_concat_string(left);
            let rs = self.value_to_concat_string(right);
            let combined = format!("{ls}{rs}");
            let sid = self.client.vm_create_string(&combined)?;
            return Ok(TaggedValue::String(sid));
        }

        if let (TaggedValue::Boolean(l), TaggedValue::Boolean(r)) = (left, right) {
            let result = match op {
                BinaryOp::BitAnd => *l && *r,
                BinaryOp::BitOr => *l || *r,
                BinaryOp::BitXor | BinaryOp::Ne => l != r,
                BinaryOp::Eq => l == r,
                _ => {
                    return Err(Error::Evaluation(format!(
                        "invalid boolean operator {op:?}"
                    )));
                }
            };
            return Ok(TaggedValue::Boolean(result));
        }

        // Reference equality.
        if matches!(op, BinaryOp::Eq | BinaryOp::Ne)
            && let (Some(l_id), Some(r_id)) = (left.as_object_id(), right.as_object_id())
        {
            let eq = l_id == r_id;
            return Ok(TaggedValue::Boolean(if op == BinaryOp::Eq {
                eq
            } else {
                !eq
            }));
        }

        // Numeric operations (Java binary numeric promotion).
        let (ln, rn) = (to_numeric(left)?, to_numeric(right)?);
        match (ln, rn) {
            // JLS 15.19 promotes shift operands independently. A long shift distance
            // does not widen an int left operand, and only its low five bits matter.
            (Numeric::Int(a), Numeric::Long(b))
                if matches!(op, BinaryOp::Shl | BinaryOp::Shr | BinaryOp::UShr) =>
            {
                eval_int_binary(op, a, i32::from(b.to_le_bytes()[0]))
            }
            (Numeric::Double(a), b) => eval_float_binary(op, a, b.as_f64(), TaggedValue::Double),
            (a, Numeric::Double(b)) => eval_float_binary(op, a.as_f64(), b, TaggedValue::Double),
            (Numeric::Float(a), b) => eval_float_binary(op, a, b.as_f32(), TaggedValue::Float),
            (a, Numeric::Float(b)) => eval_float_binary(op, a.as_f32(), b, TaggedValue::Float),
            (Numeric::Long(a), b) => eval_long_binary(op, a, b.as_i64()),
            (a, Numeric::Long(b)) => eval_long_binary(op, a.as_i64(), b),
            (Numeric::Int(a), Numeric::Int(b)) => eval_int_binary(op, a, b),
        }
    }

    fn value_to_concat_string(&mut self, value: &TaggedValue) -> String {
        match *value {
            TaggedValue::String(id) if id != 0 => self
                .client
                .string_value(id)
                .unwrap_or_else(|_| "null".to_string()),
            TaggedValue::Char(c) => char::from_u32(u32::from(c))
                .map_or_else(|| format!("\\u{c:04x}"), |ch| ch.to_string()),
            _ => self.format_value(value),
        }
    }
}

fn tagged_object_to_value(obj: TaggedObjectId) -> TaggedValue {
    match obj.tag {
        Tag::Array => TaggedValue::Array(obj.object_id),
        Tag::String => TaggedValue::String(obj.object_id),
        Tag::Thread => TaggedValue::Thread(obj.object_id),
        Tag::ThreadGroup => TaggedValue::ThreadGroup(obj.object_id),
        Tag::ClassLoader => TaggedValue::ClassLoader(obj.object_id),
        Tag::ClassObject => TaggedValue::ClassObject(obj.object_id),
        _ => TaggedValue::Object(obj.object_id),
    }
}

fn expr_as_dotted_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Ident(name) => Some(name.clone()),
        Expr::FieldAccess { target, name } => {
            let mut prefix = expr_as_dotted_name(target)?;
            prefix.push('.');
            prefix.push_str(name);
            Some(prefix)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IdSizes, InMemoryTransport, JdwpClient};

    #[test]
    fn test_eval_internal_helpers() {
        for (tag, expected) in [
            (Tag::Array, TaggedValue::Array(7)),
            (Tag::String, TaggedValue::String(7)),
            (Tag::Thread, TaggedValue::Thread(7)),
            (Tag::ThreadGroup, TaggedValue::ThreadGroup(7)),
            (Tag::ClassLoader, TaggedValue::ClassLoader(7)),
            (Tag::ClassObject, TaggedValue::ClassObject(7)),
            (Tag::Object, TaggedValue::Object(7)),
        ] {
            let actual = tagged_object_to_value(TaggedObjectId { tag, object_id: 7 });
            assert_eq!(actual, expected);
        }

        let dotted = Expr::FieldAccess {
            target: Box::new(Expr::FieldAccess {
                target: Box::new(Expr::Ident("java".to_string())),
                name: "lang".to_string(),
            }),
            name: "System".to_string(),
        };
        assert_eq!(
            expr_as_dotted_name(&dotted),
            Some("java.lang.System".to_string())
        );
        assert_eq!(expr_as_dotted_name(&Expr::This), None);

        let (transport, _peer) = InMemoryTransport::pair();
        let client =
            JdwpClient::from_transport(Box::new(transport), IdSizes::default()).expect("client");
        let mut session = DebugSession::new(client);

        assert!(
            session
                .assign_lvalue(&Expr::This, TaggedValue::Int(1))
                .is_err()
        );

        let inst_field = FieldInfo {
            field_id: 1,
            name: "x".to_string(),
            signature: "I".to_string(),
            generic_signature: String::new(),
            mod_bits: 0,
        };
        assert!(session.read_field_value(None, 10, &inst_field).is_err());
        assert!(
            session
                .write_field_value(None, 10, &inst_field, &TaggedValue::Int(1))
                .is_err()
        );

        let bad_sig_field = FieldInfo {
            field_id: 2,
            name: "bad".to_string(),
            signature: "?".to_string(),
            generic_signature: String::new(),
            mod_bits: 0,
        };
        assert!(
            session
                .write_field_value(Some(99), 10, &bad_sig_field, &TaggedValue::Int(1))
                .is_err()
        );
    }
}
