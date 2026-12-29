use crate::Error::{InvalidOperand, ParametersUnderflow};
use crate::Result;
use ristretto_classloader::{Class, GcObject, Value};
use smallvec::SmallVec;
use std::fmt::Display;
use std::sync::Arc;

/// Pre-resolved classes from a signature-polymorphic call-site descriptor (`VarHandle.*`),
/// avoiding eager `java.lang.invoke.MethodType` class loading on exact-match invocations.
#[derive(Clone, Debug)]
pub struct CallSiteSignature {
    /// Resolved return class (including primitive `void`).
    pub return_type: Arc<Class>,
    /// Resolved parameter classes in declaration order.
    pub parameter_types: Box<[Arc<Class>]>,
}

impl PartialEq for CallSiteSignature {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.return_type, &other.return_type)
            && self.parameter_types.len() == other.parameter_types.len()
            && self
                .parameter_types
                .iter()
                .zip(other.parameter_types.iter())
                .all(|(a, b)| Arc::ptr_eq(a, b))
    }
}

impl Eq for CallSiteSignature {}

/// Optional signature-polymorphic call-site metadata carried on `MethodHandle`/`VarHandle` calls.
/// Boxed inside `Parameters` so the 99.99% common case pays a single 8-byte null pointer instead
/// of 32 bytes of stack initialization and drop glue.
#[derive(Clone, Debug, Default)]
struct CallSiteMeta {
    call_site_type: Option<Value>,
    call_site_signature: Option<Arc<CallSiteSignature>>,
}

/// Parameters for Ristretto VM methods
#[derive(Clone, Debug, Default)]
pub struct Parameters {
    parameters: SmallVec<Value, 6>,
    call_site: Option<Box<CallSiteMeta>>,
}

impl Parameters {
    /// Create parameters from a vector of values.
    #[inline]
    #[must_use]
    pub fn new(parameters: Vec<Value>) -> Self {
        Self {
            parameters: SmallVec::from(parameters),
            call_site: None,
        }
    }

    /// Returns whether a polymorphic call-site `MethodType` is attached.
    #[inline]
    #[must_use]
    pub fn has_call_site_type(&self) -> bool {
        self.call_site
            .as_deref()
            .is_some_and(|meta| meta.call_site_type.is_some())
    }

    /// Sets the polymorphic call-site `MethodType`.
    #[inline]
    pub fn set_call_site_type(&mut self, value: Value) {
        self.call_site
            .get_or_insert_with(Default::default)
            .call_site_type = Some(value);
    }

    /// Takes the polymorphic call-site `MethodType`, if present.
    #[inline]
    pub fn take_call_site_type(&mut self) -> Option<Value> {
        let meta = self.call_site.as_deref_mut()?;
        meta.call_site_type.take()
    }

    /// Sets the pre-resolved polymorphic `CallSiteSignature`.
    #[inline]
    pub fn set_call_site_signature(&mut self, signature: Arc<CallSiteSignature>) {
        self.call_site
            .get_or_insert_with(Default::default)
            .call_site_signature = Some(signature);
    }

    /// Takes the pre-resolved polymorphic `CallSiteSignature`, if present.
    #[inline]
    pub fn take_call_site_signature(&mut self) -> Option<Arc<CallSiteSignature>> {
        let meta = self.call_site.as_deref_mut()?;
        meta.call_site_signature.take()
    }

    /// Push a value onto the parameters.
    #[inline]
    pub fn push(&mut self, value: Value) {
        self.parameters.push(value);
    }

    /// Push a bool value onto the parameters.
    #[inline]
    pub fn push_bool(&mut self, value: bool) {
        self.push(Value::from(value));
    }

    /// Push an int value onto the parameters.
    #[inline]
    pub fn push_int(&mut self, value: i32) {
        self.push(Value::Int(value));
    }

    /// Push a long value onto the parameters.
    #[inline]
    pub fn push_long(&mut self, value: i64) {
        self.push(Value::Long(value));
    }

    /// Push a float value onto the parameters.
    #[inline]
    pub fn push_float(&mut self, value: f32) {
        self.push(Value::Float(value));
    }

    /// Push a double value onto the parameters.
    #[inline]
    pub fn push_double(&mut self, value: f64) {
        self.push(Value::Double(value));
    }

    /// Push a reference onto the parameters.
    #[inline]
    pub fn push_reference(&mut self, value: Option<GcObject>) {
        self.push(Value::Object(value));
    }

    /// Pop a value from the parameters.
    ///
    /// # Errors
    /// Returns `ParametersUnderflow` if there are no values.
    #[inline]
    pub fn pop(&mut self) -> Result<Value> {
        let Some(value) = self.parameters.pop() else {
            return Err(ParametersUnderflow);
        };
        Ok(value)
    }

    #[cold]
    #[inline(never)]
    fn invalid_operand(expected: &'static str, value: &Value) -> crate::Error {
        InvalidOperand {
            expected: expected.to_owned(),
            actual: value.to_string(),
        }
    }

    /// Pop a bool from the parameters.
    ///
    /// # Errors
    /// Returns an error if the value is not a bool or if there are no values.
    #[inline]
    pub fn pop_bool(&mut self) -> Result<bool> {
        let bool_value = self.pop()?.as_bool()?;
        Ok(bool_value)
    }

    /// Pop an int from the parameters.
    ///
    /// # Errors
    /// Returns `InvalidOperand` if the value is not an int, or `ParametersUnderflow` if empty.
    #[inline]
    pub fn pop_int(&mut self) -> Result<i32> {
        match self.pop()? {
            Value::Int(value) => Ok(value),
            value => Err(Self::invalid_operand("int", &value)),
        }
    }

    /// Pop a long from the parameters.
    ///
    /// # Errors
    /// Returns `InvalidOperand` if the value is not a long, or `ParametersUnderflow` if empty.
    #[inline]
    pub fn pop_long(&mut self) -> Result<i64> {
        match self.pop()? {
            Value::Long(value) => Ok(value),
            value => Err(Self::invalid_operand("long", &value)),
        }
    }

    /// Pop a float from the parameters.
    ///
    /// # Errors
    /// Returns `InvalidOperand` if the value is not a float, or `ParametersUnderflow` if empty.
    #[inline]
    pub fn pop_float(&mut self) -> Result<f32> {
        match self.pop()? {
            Value::Float(value) => Ok(value),
            value => Err(Self::invalid_operand("float", &value)),
        }
    }

    /// Pop a double from the parameters.
    ///
    /// # Errors
    /// Returns `InvalidOperand` if the value is not a double, or `ParametersUnderflow` if empty.
    #[inline]
    pub fn pop_double(&mut self) -> Result<f64> {
        match self.pop()? {
            Value::Double(value) => Ok(value),
            value => Err(Self::invalid_operand("double", &value)),
        }
    }

    /// Pop a null or reference from the parameters.
    ///
    /// # Errors
    /// Returns `InvalidOperand` if the value is not a reference, or `ParametersUnderflow` if empty.
    pub fn pop_reference(&mut self) -> Result<Option<GcObject>> {
        let value = self.pop()?;
        match value {
            Value::Object(reference) => Ok(reference),
            value => Err(InvalidOperand {
                expected: "reference".to_string(),
                actual: value.to_string(),
            }),
        }
    }

    /// Peek at the top value on the parameters.
    ///
    /// # Errors
    /// Returns `ParametersUnderflow` if there are no values.
    pub fn peek(&self) -> Result<&Value> {
        let Some(value) = self.parameters.last() else {
            return Err(ParametersUnderflow);
        };
        Ok(value)
    }

    /// Get the number of values on the parameters.
    #[must_use]
    pub fn len(&self) -> usize {
        self.parameters.len()
    }

    /// Check if the parameters is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.parameters.is_empty()
    }

    /// Returns the parameters as a slice. Prefer `as_slice` in new code.
    #[must_use]
    pub fn as_vec(&self) -> &[Value] {
        &self.parameters
    }

    /// Returns a slice reference
    #[must_use]
    pub fn as_slice(&self) -> &[Value] {
        &self.parameters
    }

    /// Returns a cloned Vec
    #[must_use]
    pub fn to_vec(&self) -> Vec<Value> {
        self.parameters.to_vec()
    }

    /// Consumes self and returns the Vec
    #[must_use]
    pub fn into_vec(self) -> Vec<Value> {
        self.parameters.into_vec()
    }
}

impl FromIterator<Value> for Parameters {
    #[inline]
    fn from_iter<I: IntoIterator<Item = Value>>(iter: I) -> Self {
        let mut iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut parameters = if lower <= 6 {
            SmallVec::new()
        } else {
            SmallVec::with_capacity(lower)
        };
        for value in &mut iter {
            parameters.push(value);
        }
        Self {
            parameters,
            call_site: None,
        }
    }
}

impl Display for Parameters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[{}]",
            self.parameters
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_arguments_spill_without_reordering() -> Result<()> {
        let mut parameters: Parameters = (0..6).map(Value::Int).collect();
        assert!(!parameters.parameters.spilled());
        parameters.push_int(6);
        assert!(parameters.parameters.spilled());
        for expected in (0..7).rev() {
            assert_eq!(parameters.pop_int()?, expected);
        }
        assert!(matches!(parameters.pop(), Err(ParametersUnderflow)));
        let owned = Parameters::new(vec![Value::Int(7)]);
        assert_eq!(owned.into_vec(), vec![Value::Int(7)]);
        Ok(())
    }

    #[test]
    fn test_new() {
        let parameters = Parameters::new(vec![Value::Int(1), Value::Int(2)]);
        assert_eq!(parameters.len(), 2);
        assert_eq!(parameters.as_vec(), &vec![Value::Int(1), Value::Int(2)]);
    }

    #[test]
    fn test_can_push_and_pop_values() -> Result<()> {
        let mut parameters = Parameters::default();
        parameters.push(Value::Int(1));
        parameters.push(Value::Int(2));

        assert_eq!(parameters.len(), 2);

        assert_eq!(parameters.pop()?, Value::Int(2));
        assert_eq!(parameters.pop()?, Value::Int(1));
        Ok(())
    }

    #[test]
    fn test_pop_bool() -> Result<()> {
        let mut parameters = Parameters::default();
        parameters.push_bool(true);
        assert!(parameters.pop_bool()?);
        Ok(())
    }

    #[test]
    fn test_pop_int() -> Result<()> {
        let mut parameters = Parameters::default();
        parameters.push_int(42);
        assert_eq!(parameters.pop_int()?, 42);
        Ok(())
    }

    #[test]
    fn test_pop_int_invalid_operand() {
        let mut parameters = Parameters::default();
        parameters.push_reference(None);
        assert!(matches!(
            parameters.pop_int(),
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "int" && actual == "Object(null)"
        ));
    }

    #[test]
    fn test_pop_long() -> Result<()> {
        let mut parameters = Parameters::default();
        parameters.push_long(42);
        assert_eq!(parameters.pop_long()?, 42);
        Ok(())
    }

    #[test]
    fn test_pop_long_invalid_operand() {
        let mut parameters = Parameters::default();
        parameters.push_reference(None);
        assert!(matches!(
            parameters.pop_long(),
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "long" && actual == "Object(null)"
        ));
    }

    #[test]
    fn test_pop_float() -> Result<()> {
        let mut parameters = Parameters::default();
        parameters.push_float(42.1);
        let value = parameters.pop_float()? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_pop_float_invalid_operand() {
        let mut parameters = Parameters::default();
        parameters.push_reference(None);
        assert!(matches!(
            parameters.pop_float(),
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "float" && actual == "Object(null)"
        ));
    }

    #[test]
    fn test_pop_double() -> Result<()> {
        let mut parameters = Parameters::default();
        parameters.push_double(42.1);
        let value = parameters.pop_double()? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_pop_double_invalid_operand() {
        let mut parameters = Parameters::default();
        parameters.push_reference(None);
        assert!(matches!(
            parameters.pop_double(),
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "double" && actual == "Object(null)"
        ));
    }

    #[test]
    fn test_pop_reference() -> Result<()> {
        let mut parameters = Parameters::default();
        parameters.push_reference(None);
        assert!(parameters.pop_reference()?.is_none());
        Ok(())
    }

    #[test]
    fn test_pop_reference_invalid_operand() {
        let mut parameters = Parameters::default();
        parameters.push_int(42);
        assert!(matches!(
            parameters.pop_reference(),
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "reference" && actual == "int(42)"
        ));
    }

    #[test]
    fn test_pop_underflow() {
        let mut parameters = Parameters::default();
        let result = parameters.pop();
        assert!(matches!(result, Err(ParametersUnderflow)));
    }

    #[test]
    fn test_peek_top_value() -> Result<()> {
        let mut parameters = Parameters::default();
        parameters.push_int(1);
        parameters.push_int(2);

        assert_eq!(parameters.peek()?, &Value::Int(2));
        assert_eq!(parameters.len(), 2);
        Ok(())
    }

    #[test]
    fn test_peek_underflow() {
        let parameters = Parameters::default();
        let result = parameters.peek();
        assert!(matches!(result, Err(ParametersUnderflow)));
    }

    #[test]
    fn test_is_empty() {
        let mut parameters = Parameters::default();
        assert!(parameters.is_empty());

        parameters.push_int(42);
        assert!(!parameters.is_empty());
    }

    #[test]
    fn test_display() {
        let mut parameters = Parameters::default();
        parameters.push_int(1);
        parameters.push_int(2);
        assert_eq!("[int(1), int(2)]", parameters.to_string());
    }

    #[test]
    fn test_as_vec() {
        let mut parameters = Parameters::default();
        parameters.push_int(1);
        parameters.push_int(2);
        let vec = parameters.as_vec();
        assert_eq!(vec, &vec![Value::Int(1), Value::Int(2)]);
    }

    #[test]
    fn test_as_slice() {
        let mut parameters = Parameters::default();
        parameters.push_int(1);
        parameters.push_int(2);
        let slice = parameters.as_slice();
        assert_eq!(slice, &[Value::Int(1), Value::Int(2)]);
    }

    #[test]
    fn test_to_vec() {
        let mut parameters = Parameters::default();
        parameters.push_int(1);
        parameters.push_int(2);
        let vec = parameters.to_vec();
        assert_eq!(vec, vec![Value::Int(1), Value::Int(2)]);
    }

    #[test]
    fn test_into_vec() {
        let mut parameters = Parameters::default();
        parameters.push_int(1);
        parameters.push_int(2);
        let vec = parameters.into_vec();
        assert_eq!(vec, vec![Value::Int(1), Value::Int(2)]);
    }

    #[test]
    fn test_call_site_signature_eq() -> Result<()> {
        let void_cls = crate::test_utils::class("void", &[])?;
        let int_cls = crate::test_utils::class("int", &[])?;
        let long_cls = crate::test_utils::class("long", &[])?;

        let sig_a = CallSiteSignature {
            return_type: void_cls.clone(),
            parameter_types: Box::new([int_cls.clone()]),
        };
        let sig_a_clone = sig_a.clone();
        let sig_diff_ret = CallSiteSignature {
            return_type: int_cls.clone(),
            parameter_types: Box::new([int_cls.clone()]),
        };
        let sig_diff_len = CallSiteSignature {
            return_type: void_cls.clone(),
            parameter_types: Box::new([int_cls, long_cls.clone()]),
        };
        let sig_diff_param = CallSiteSignature {
            return_type: void_cls,
            parameter_types: Box::new([long_cls]),
        };

        assert_eq!(sig_a, sig_a_clone);
        assert_ne!(sig_a, sig_diff_ret);
        assert_ne!(sig_a, sig_diff_len);
        assert_ne!(sig_a, sig_diff_param);
        Ok(())
    }
}
