use crate::java::lang::class;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{CONSTRUCTOR_NAME, Constant, FieldType, JAVA_11, JavaStr};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::IllegalArgumentException;
use ristretto_types::Parameters;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{JavaObject, Result};
use std::sync::Arc;

fn parse_cp_index(raw_index: i32) -> Result<u16> {
    u16::try_from(raw_index).map_err(|_| {
        IllegalArgumentException(format!("Constant pool index out of bounds: {raw_index}")).into()
    })
}

fn map_cp_error(error: ristretto_classfile::Error) -> ristretto_types::Error {
    match error {
        ristretto_classfile::Error::InvalidConstantPoolIndex(_)
        | ristretto_classfile::Error::InvalidConstantPoolIndexType(_) => {
            IllegalArgumentException(error.to_string()).into()
        }
        other => other.into(),
    }
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getClassAt0(Ljava/lang/Object;I)Ljava/lang/Class;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_class_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let class_name = constant_pool.try_get_class(index).map_err(map_cp_error)?;
    let class = thread.load_referenced_class(&class, class_name).await?;
    let result = class.to_object(&thread).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getClassAtIfLoaded0(Ljava/lang/Object;I)Ljava/lang/Class;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_class_at_if_loaded_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let class_name = constant_pool.try_get_class(index).map_err(map_cp_error)?;
    let class = thread.load_referenced_class(&class, class_name).await?;
    let result = class.to_object(&thread).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getClassRefIndexAt0(Ljava/lang/Object;I)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_class_ref_index_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let class_index = match constant_pool.try_get(index).map_err(map_cp_error)? {
        Constant::FieldRef { class_index, .. }
        | Constant::InterfaceMethodRef { class_index, .. }
        | Constant::MethodRef { class_index, .. } => class_index,
        value => {
            return Err(IllegalArgumentException(format!(
                "Expected class reference, found: {value:?}",
            ))
            .into());
        }
    };
    let class_index = i32::from(*class_index);
    Ok(Some(Value::Int(class_index)))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getDoubleAt0(Ljava/lang/Object;I)D",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_double_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let double = constant_pool.try_get_double(index).map_err(map_cp_error)?;
    Ok(Some(Value::Double(*double)))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getFieldAt0(Ljava/lang/Object;I)Ljava/lang/reflect/Field;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_field_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let (class_index, name_and_type_index) = constant_pool
        .try_get_field_ref(index)
        .map_err(map_cp_error)?;
    let class_name = constant_pool
        .try_get_class(*class_index)
        .map_err(map_cp_error)?;
    let class = thread.load_referenced_class(&class, class_name).await?;
    let class_object = class.to_object(&thread).await?;
    let (name_index, _descriptor_index) = constant_pool
        .try_get_name_and_type(*name_and_type_index)
        .map_err(map_cp_error)?;
    let field_name = constant_pool
        .try_get_utf8(*name_index)
        .map_err(map_cp_error)?;
    let field_name = field_name.to_object(&thread).await?;

    let field = thread
        .invoke(
            "java.lang.Class",
            "getDeclaredField(Ljava/lang/String;)Ljava/lang/reflect/Field;",
            &[class_object, field_name],
        )
        .await?;
    Ok(field)
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getFieldAtIfLoaded0(Ljava/lang/Object;I)Ljava/lang/reflect/Field;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_field_at_if_loaded_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_field_at_0(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getFloatAt0(Ljava/lang/Object;I)F",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_float_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let float = constant_pool.try_get_float(index).map_err(map_cp_error)?;
    Ok(Some(Value::Float(*float)))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getIntAt0(Ljava/lang/Object;I)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_int_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let integer = constant_pool.try_get_integer(index).map_err(map_cp_error)?;
    Ok(Some(Value::Int(*integer)))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getLongAt0(Ljava/lang/Object;I)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_long_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let long = constant_pool.try_get_long(index).map_err(map_cp_error)?;
    Ok(Some(Value::Long(*long)))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getMemberRefInfoAt0(Ljava/lang/Object;I)[Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_member_ref_info_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let (class_index, name_and_type_index) =
        match constant_pool.try_get(index).map_err(map_cp_error)? {
            Constant::FieldRef {
                class_index,
                name_and_type_index,
            }
            | Constant::InterfaceMethodRef {
                class_index,
                name_and_type_index,
            }
            | Constant::MethodRef {
                class_index,
                name_and_type_index,
            } => (class_index, name_and_type_index),
            value => {
                return Err(IllegalArgumentException(format!(
                    "Expected class, name and type reference, found: {value:?}",
                ))
                .into());
            }
        };
    let class_name = constant_pool
        .try_get_class(*class_index)
        .map_err(map_cp_error)?;
    let class_name = class_name.to_object(&thread).await?;
    let (name_index, type_index) = constant_pool
        .try_get_name_and_type(*name_and_type_index)
        .map_err(map_cp_error)?;
    let name = constant_pool
        .try_get_utf8(*name_index)
        .map_err(map_cp_error)?;
    let name = name.to_object(&thread).await?;
    let descriptor = constant_pool
        .try_get_utf8(*type_index)
        .map_err(map_cp_error)?;
    let descriptor = descriptor.to_object(&thread).await?;
    let string_class = thread.class("[Ljava/lang/String;").await?;
    let string_array = vec![class_name, name, descriptor];
    let reference = Reference::try_from((string_class, string_array))?;
    let results = Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?;
    Ok(Some(results))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getMethodAt0(Ljava/lang/Object;I)Ljava/lang/reflect/Member;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_method_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let (class_index, name_and_type_index) = constant_pool
        .try_get_method_ref(index)
        .map_err(map_cp_error)?;
    let class_name = constant_pool
        .try_get_class(*class_index)
        .map_err(map_cp_error)?;
    let declaring_class = thread.load_referenced_class(&class, class_name).await?;
    let class_object = declaring_class.to_object(&thread).await?;
    let (name_index, descriptor_index) = constant_pool
        .try_get_name_and_type(*name_and_type_index)
        .map_err(map_cp_error)?;
    let method_name = constant_pool
        .try_get_utf8(*name_index)
        .map_err(map_cp_error)?;
    let method_descriptor = constant_pool
        .try_get_utf8(*descriptor_index)
        .map_err(map_cp_error)?;

    let mut parameters_classes = Vec::new();
    let (parameter_types, _return_type) = FieldType::parse_method_descriptor(method_descriptor)?;
    for parameter_type in parameter_types {
        let parameter_type = parameter_type.class_name();
        let parameter_type = thread
            .load_referenced_class(&class, &JavaStr::cow_from_str(&parameter_type))
            .await?;
        let parameter_type = parameter_type.to_object(&thread).await?;
        parameters_classes.push(parameter_type);
    }
    let class = thread.class("[Ljava/lang/Class;").await?;
    let reference = Reference::try_from((class, parameters_classes))?;
    let class_parameters =
        Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?;

    let method = if method_name == CONSTRUCTOR_NAME {
        thread
            .invoke(
                "java.lang.Class",
                "getDeclaredConstructor([Ljava/lang/Class;)Ljava/lang/reflect/Constructor;",
                &[class_object, class_parameters],
            )
            .await?
    } else {
        let method_name = method_name.to_object(&thread).await?;
        thread
            .invoke(
                "java.lang.Class",
                "getDeclaredMethod(Ljava/lang/String;[Ljava/lang/Class;)Ljava/lang/reflect/Method;",
                &[class_object, method_name, class_parameters],
            )
            .await?
    };

    Ok(method)
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getMethodAtIfLoaded0(Ljava/lang/Object;I)Ljava/lang/reflect/Member;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_method_at_if_loaded_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_method_at_0(thread, parameters).await
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getNameAndTypeRefIndexAt0(Ljava/lang/Object;I)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_name_and_type_ref_index_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let name_and_type_index = match constant_pool.try_get(index).map_err(map_cp_error)? {
        Constant::Dynamic {
            name_and_type_index,
            ..
        }
        | Constant::FieldRef {
            name_and_type_index,
            ..
        }
        | Constant::InterfaceMethodRef {
            name_and_type_index,
            ..
        }
        | Constant::InvokeDynamic {
            name_and_type_index,
            ..
        }
        | Constant::MethodRef {
            name_and_type_index,
            ..
        } => name_and_type_index,
        value => {
            return Err(IllegalArgumentException(format!(
                "Expected name and type reference, found: {value:?}"
            ))
            .into());
        }
    };
    let name_and_type_index = i32::from(*name_and_type_index);
    Ok(Some(Value::Int(name_and_type_index)))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getNameAndTypeRefInfoAt0(Ljava/lang/Object;I)[Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_name_and_type_ref_info_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let name_and_type_index = match constant_pool.try_get(index).map_err(map_cp_error)? {
        Constant::Dynamic {
            name_and_type_index,
            ..
        }
        | Constant::FieldRef {
            name_and_type_index,
            ..
        }
        | Constant::InterfaceMethodRef {
            name_and_type_index,
            ..
        }
        | Constant::InvokeDynamic {
            name_and_type_index,
            ..
        }
        | Constant::MethodRef {
            name_and_type_index,
            ..
        } => name_and_type_index,
        value => {
            return Err(IllegalArgumentException(format!(
                "Expected name and type reference, found: {value:?}"
            ))
            .into());
        }
    };
    let (name_index, type_index) = constant_pool
        .try_get_name_and_type(*name_and_type_index)
        .map_err(map_cp_error)?;
    let name = constant_pool
        .try_get_utf8(*name_index)
        .map_err(map_cp_error)?;
    let name = name.to_object(&thread).await?;
    let descriptor = constant_pool
        .try_get_utf8(*type_index)
        .map_err(map_cp_error)?;
    let descriptor = descriptor.to_object(&thread).await?;
    let string_class = thread.class("[Ljava/lang/String;").await?;
    let string_array = vec![name, descriptor];
    let result_ref = Reference::try_from((string_class, string_array))?;
    let results = Value::try_new_object_async(thread.vm()?.garbage_collector(), result_ref).await?;
    Ok(Some(results))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getSize0(Ljava/lang/Object;)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_size_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let size = i32::try_from(constant_pool.len())?;
    Ok(Some(Value::from(size)))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getStringAt0(Ljava/lang/Object;I)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_string_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let utf8 = constant_pool.try_get_string(index).map_err(map_cp_error)?;
    let result = utf8.to_object(&thread).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getTagAt0(Ljava/lang/Object;I)B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_tag_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let constant = constant_pool.try_get(index).map_err(map_cp_error)?;
    thread
        .invoke(
            "jdk.internal.reflect.ConstantPool$Tag",
            "valueOf(B)Ljdk/internal/reflect/ConstantPool$Tag;",
            &[Value::from(constant.tag())],
        )
        .await
}

#[intrinsic_method(
    "jdk/internal/reflect/ConstantPool.getUTF8At0(Ljava/lang/Object;I)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_utf_8_at_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parse_cp_index(parameters.pop_int()?)?;
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&thread, &object).await?;
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    let utf8 = constant_pool.try_get_utf8(index).map_err(map_cp_error)?;
    let result = utf8.to_object(&thread).await?;
    Ok(Some(result))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, FieldAccessFlags, FieldType,
        MethodAccessFlags,
    };
    use ristretto_classloader::{Class, Object};
    use ristretto_types::VM;
    use std::future::Future;

    pub async fn test_object() -> Result<(Arc<ristretto_vm::VM>, Arc<ristretto_vm::Thread>, Value)>
    {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let mut constant_pool = ConstantPool::default();
        let super_class = constant_pool.add_class("java/lang/Object")?;
        let object_init = constant_pool.add_method_ref(super_class, CONSTRUCTOR_NAME, "()V")?;
        let this_class = constant_pool.add_class("TestClass")?;
        let _int = constant_pool.add_integer(1)?;
        let _long = constant_pool.add_long(2)?;
        let _float = constant_pool.add_float(3.0)?;
        let _double = constant_pool.add_double(4.0)?;
        let _string = constant_pool.add_string("foo")?;
        let x_field = constant_pool.add_field_ref(this_class, "x", "I")?;
        let code_index = constant_pool.add_utf8("Code")?;
        let main_method_index =
            constant_pool.add_method_ref(this_class, "main", "([Ljava/lang/String;)V")?;

        let mut fields = Vec::new();
        let (_class_index, name_and_type_index) = constant_pool.try_get_field_ref(x_field)?;
        let (name_index, descriptor_index) =
            constant_pool.try_get_name_and_type(*name_and_type_index)?;
        fields.push(ristretto_classfile::Field {
            access_flags: FieldAccessFlags::PUBLIC,
            name_index: *name_index,
            descriptor_index: *descriptor_index,
            field_type: FieldType::Base(BaseType::Int),
            attributes: Vec::new(),
        });

        let mut methods = Vec::new();
        let (_class_index, name_and_type_index) = constant_pool.try_get_method_ref(object_init)?;
        let (name_index, descriptor_index) =
            constant_pool.try_get_name_and_type(*name_and_type_index)?;
        let mut init_method = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: *name_index,
            descriptor_index: *descriptor_index,
            attributes: Vec::new(),
        };
        init_method.attributes.push(Attribute::Code {
            name_index: code_index,
            max_stack: 1,
            max_locals: 1,
            code: vec![
                Instruction::Aload_0,
                Instruction::Invokespecial(object_init),
                Instruction::Return,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });
        methods.push(init_method);

        let (_class_index, main_name_and_type_index) =
            constant_pool.try_get_method_ref(main_method_index)?;
        let (main_name_index, main_descriptor_index) =
            constant_pool.try_get_name_and_type(*main_name_and_type_index)?;
        let mut main_method = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: *main_name_index,
            descriptor_index: *main_descriptor_index,
            attributes: Vec::new(),
        };
        main_method.attributes.push(Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 1,
            code: vec![Instruction::Return],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });
        methods.push(main_method);

        let class_file = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool,
            this_class,
            super_class,
            fields,
            methods,
            ..Default::default()
        };
        let class = Class::from(None, class_file)?;
        let object_class = thread.class("java/lang/Object").await?;
        class.set_parent(Some(object_class))?;
        class.finalize_field_layout()?;
        let class_loader_lock = vm.class_loader();
        let class_loader = class_loader_lock.write().await;
        class_loader.register(class.clone()).await?;
        let object = Object::new(class)?;
        let value = Value::new_object(vm.garbage_collector(), Reference::Object(object));
        Ok((vm, thread, value))
    }

    pub async fn get_class_at_test<F: Future<Output = Result<Option<Value>>>>(
        get_class_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(8)]);
        let result = get_class_at(thread, parameters).await?.expect("value");
        let object = result.as_object_ref()?;
        let class_name = object.value("name")?.as_string()?;
        assert_eq!("TestClass", class_name);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_class_at_0() -> Result<()> {
        get_class_at_test(get_class_at_0).await
    }

    pub async fn get_class_at_if_loaded_test<F: Future<Output = Result<Option<Value>>>>(
        get_class_at_if_loaded: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(8)]);
        let result = get_class_at_if_loaded(thread, parameters)
            .await?
            .expect("value");
        let object = result.as_object_ref()?;
        let class_name = object.value("name")?.as_string()?;
        assert_eq!("TestClass", class_name);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_class_at_if_loaded_0() -> Result<()> {
        get_class_at_if_loaded_test(get_class_at_if_loaded_0).await
    }

    #[tokio::test]
    async fn test_get_class_ref_index_at_0_field() -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(20)]);
        let result = get_class_ref_index_at_0(thread, parameters)
            .await?
            .expect("value");
        let class_index = result.as_u16()?;
        assert_eq!(8, class_index);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_class_ref_index_at_0_method() -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(6)]);
        let result = get_class_ref_index_at_0(thread, parameters)
            .await?
            .expect("value");
        let class_index = result.as_u16()?;
        assert_eq!(2, class_index);
        Ok(())
    }

    pub async fn get_double_at_test<F: Future<Output = Result<Option<Value>>>>(
        get_double_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(13)]);
        let result = get_double_at(thread, parameters).await?.expect("value");
        let value = result.as_f64()?;
        let value = value - 4.0f64;
        assert!(value.abs() < f64::EPSILON);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_double_at_0() -> Result<()> {
        get_double_at_test(get_double_at_0).await
    }

    pub async fn get_field_at_test<F: Future<Output = Result<Option<Value>>>>(
        get_field_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(20)]);
        let result = get_field_at(thread, parameters).await?.expect("value");
        let object = result.as_object_ref()?;
        let class = object.class();
        assert_eq!("java/lang/reflect/Field", class.name());
        let name = object.value("name")?.as_string()?;
        assert_eq!("x", name);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_field_at_0() -> Result<()> {
        get_field_at_test(get_field_at_0).await
    }

    pub async fn get_field_at_if_loaded_test<F: Future<Output = Result<Option<Value>>>>(
        get_field_at_if_loaded: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(20)]);
        let result = get_field_at_if_loaded(thread, parameters)
            .await?
            .expect("value");
        let object = result.as_object_ref()?;
        let class = object.class();
        assert_eq!("java/lang/reflect/Field", class.name());
        let name = object.value("name")?.as_string()?;
        assert_eq!("x", name);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_field_at_if_loaded_0() -> Result<()> {
        get_field_at_if_loaded_test(get_field_at_if_loaded_0).await
    }

    pub async fn get_float_at_test<F: Future<Output = Result<Option<Value>>>>(
        get_float_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(12)]);
        let result = get_float_at(thread, parameters).await?.expect("value");
        let value = result.as_f32()?;
        let value = value - 3.0f32;
        assert!(value.abs() < f32::EPSILON);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_float_at_0() -> Result<()> {
        get_float_at_test(get_float_at_0).await
    }

    pub async fn get_int_at_test<F: Future<Output = Result<Option<Value>>>>(
        get_int_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(9)]);
        let result = get_int_at(thread, parameters).await?.expect("value");
        let value = result.as_i32()?;
        assert_eq!(1, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_int_at_0() -> Result<()> {
        get_int_at_test(get_int_at_0).await
    }

    pub async fn get_long_at_test<F: Future<Output = Result<Option<Value>>>>(
        get_long_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(10)]);
        let result = get_long_at(thread, parameters).await?.expect("value");
        let value = result.as_i64()?;
        assert_eq!(2, value);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_long_at_0() -> Result<()> {
        get_long_at_test(get_long_at_0).await
    }

    pub async fn get_member_ref_info_at_field_test<F: Future<Output = Result<Option<Value>>>>(
        get_member_ref_info_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(20)]);
        let value = get_member_ref_info_at(thread, parameters)
            .await?
            .expect("value");
        let (class, values) = value.as_class_vec_ref()?;
        assert_eq!("[Ljava/lang/String;", class.name());
        assert_eq!(3, values.len());
        let class_name = values.first().expect("class_name").as_string()?;
        let name = values.get(1).expect("name").as_string()?;
        let descriptor = values.get(2).expect("descriptor").as_string()?;
        assert_eq!("TestClass", class_name);
        assert_eq!("x", name);
        assert_eq!("I", descriptor);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_member_ref_info_at_0_field() -> Result<()> {
        get_member_ref_info_at_field_test(get_member_ref_info_at_0).await
    }

    pub async fn get_member_ref_info_at_method_test<F: Future<Output = Result<Option<Value>>>>(
        get_member_ref_info_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(6)]);
        let value = get_member_ref_info_at(thread, parameters)
            .await?
            .expect("value");
        let (class, values) = value.as_class_vec_ref()?;
        assert_eq!("[Ljava/lang/String;", class.name());
        assert_eq!(3, values.len());
        let class_name = values.first().expect("class_name").as_string()?;
        let name = values.get(1).expect("name").as_string()?;
        let descriptor = values.get(2).expect("descriptor").as_string()?;
        assert_eq!("java/lang/Object", class_name);
        assert_eq!(CONSTRUCTOR_NAME, name);
        assert_eq!("()V", descriptor);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_member_ref_info_at_0_method() -> Result<()> {
        get_member_ref_info_at_method_test(get_member_ref_info_at_0).await
    }

    pub async fn get_method_at_constructor_test<F: Future<Output = Result<Option<Value>>>>(
        get_method_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(6)]);
        let result = get_method_at(thread, parameters).await?.expect("value");
        let object = result.as_object_ref()?;
        let class = object.class();
        assert_eq!("java/lang/reflect/Constructor", class.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_method_at_0_constructor() -> Result<()> {
        get_method_at_constructor_test(get_method_at_0).await
    }

    pub async fn get_method_at_method_test<F: Future<Output = Result<Option<Value>>>>(
        get_method_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(25)]);
        let result = get_method_at(thread, parameters).await?.expect("value");
        let object = result.as_object_ref()?;
        let class = object.class();
        assert_eq!("java/lang/reflect/Method", class.name());
        let method_name = object.value("name")?.as_string()?;
        assert_eq!("main", method_name);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_method_at_0_method() -> Result<()> {
        get_method_at_method_test(get_method_at_0).await
    }

    pub async fn get_method_at_if_loaded_constructor_test<
        F: Future<Output = Result<Option<Value>>>,
    >(
        get_method_at_if_loaded: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(6)]);
        let result = get_method_at_if_loaded(thread, parameters)
            .await?
            .expect("value");
        let object = result.as_object_ref()?;
        let class = object.class();
        assert_eq!("java/lang/reflect/Constructor", class.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_method_at_if_loaded_0_constructor() -> Result<()> {
        get_method_at_if_loaded_constructor_test(get_method_at_if_loaded_0).await
    }

    pub async fn get_method_at_if_loaded_method_test<F: Future<Output = Result<Option<Value>>>>(
        get_method_at_if_loaded: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(25)]);
        let result = get_method_at_if_loaded(thread, parameters)
            .await?
            .expect("value");
        let object = result.as_object_ref()?;
        let class = object.class();
        assert_eq!("java/lang/reflect/Method", class.name());
        let method_name = object.value("name")?.as_string()?;
        assert_eq!("main", method_name);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_method_at_if_loaded_0_method() -> Result<()> {
        get_method_at_if_loaded_method_test(get_method_at_if_loaded_0).await
    }

    #[tokio::test]
    async fn test_get_name_and_type_ref_index_at_0_field() -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(20)]);
        let result = get_name_and_type_ref_index_at_0(thread, parameters)
            .await?
            .expect("value");
        let class_index = result.as_u16()?;
        assert_eq!(19, class_index);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_name_and_type_ref_index_at_0_method() -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(6)]);
        let result = get_name_and_type_ref_index_at_0(thread, parameters)
            .await?
            .expect("value");
        let class_index = result.as_u16()?;
        assert_eq!(5, class_index);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_name_and_type_ref_info_at_0_field() -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(20)]);
        let value = get_name_and_type_ref_info_at_0(thread, parameters)
            .await?
            .expect("value");
        let (class, values) = value.as_class_vec_ref()?;
        assert_eq!("[Ljava/lang/String;", class.name());
        assert_eq!(2, values.len());
        let name = values.first().expect("name").as_string()?;
        let descriptor = values.get(1).expect("descriptor").as_string()?;
        assert_eq!("x", name);
        assert_eq!("I", descriptor);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_name_and_type_ref_info_at_0_method() -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(6)]);
        let value = get_name_and_type_ref_info_at_0(thread, parameters)
            .await?
            .expect("value");
        let (class, values) = value.as_class_vec_ref()?;
        assert_eq!("[Ljava/lang/String;", class.name());
        assert_eq!(2, values.len());
        let name = values.first().expect("name").as_string()?;
        let descriptor = values.get(1).expect("descriptor").as_string()?;
        assert_eq!(CONSTRUCTOR_NAME, name);
        assert_eq!("()V", descriptor);
        Ok(())
    }

    pub async fn get_size_test<F: Future<Output = Result<Option<Value>>>>(
        get_size: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object]);
        let result = get_size(thread, parameters).await?.expect("value");
        let class_index = result.as_u16()?;
        assert_eq!(25, class_index);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_size_0() -> Result<()> {
        get_size_test(get_size_0).await
    }

    pub async fn get_string_at_test<F: Future<Output = Result<Option<Value>>>>(
        get_string_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(16)]);
        let result = get_string_at(thread, parameters).await?.expect("value");
        let value = result.as_string()?;
        assert_eq!("foo", value);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_string_at_0() -> Result<()> {
        get_string_at_test(get_string_at_0).await
    }

    #[tokio::test]
    async fn test_get_tag_at_0() -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(16)]);
        let result = get_tag_at_0(thread, parameters).await?.expect("value");
        let value = result.as_object_ref()?;
        let class = value.class();
        assert_eq!("jdk/internal/reflect/ConstantPool$Tag", class.name());
        let name = value.value("name")?.as_string()?;
        assert_eq!("STRING", name);
        Ok(())
    }

    pub async fn get_utf_8_at_test<F: Future<Output = Result<Option<Value>>>>(
        get_utf_8_at: impl Fn(Arc<ristretto_vm::Thread>, Parameters) -> F,
    ) -> Result<()> {
        let (_vm, thread, object) = test_object().await?;
        let parameters = Parameters::new(vec![object, Value::Int(15)]);
        let result = get_utf_8_at(thread, parameters).await?.expect("value");
        let value = result.as_string()?;
        assert_eq!("foo", value);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_utf_8_at_0() -> Result<()> {
        get_utf_8_at_test(get_utf_8_at_0).await
    }

    #[tokio::test]
    async fn test_constant_pool_invalid_index_and_type_errors() -> Result<()> {
        assert!(parse_cp_index(-1).is_err());
        assert!(parse_cp_index(i32::MAX).is_err());
        assert_eq!(parse_cp_index(15)?, 15);
        assert!(matches!(
            map_cp_error(ristretto_classfile::Error::IoError("io".to_string())),
            ristretto_types::Error::ClassFileError(_)
        ));
        assert!(matches!(
            map_cp_error(ristretto_classfile::Error::InvalidConstantPoolIndex(999)),
            ristretto_types::Error::JavaError(IllegalArgumentException(_))
        ));

        let (_vm, thread, object) = test_object().await?;
        // Index 15 is a Utf8 constant ("foo"), not a field/method/name-and-type ref.
        assert!(
            get_class_ref_index_at_0(
                thread.clone(),
                Parameters::new(vec![object.clone(), Value::Int(15)])
            )
            .await
            .is_err()
        );
        assert!(
            get_member_ref_info_at_0(
                thread.clone(),
                Parameters::new(vec![object.clone(), Value::Int(15)])
            )
            .await
            .is_err()
        );
        assert!(
            get_name_and_type_ref_index_at_0(
                thread.clone(),
                Parameters::new(vec![object.clone(), Value::Int(15)])
            )
            .await
            .is_err()
        );
        assert!(
            get_name_and_type_ref_info_at_0(thread, Parameters::new(vec![object, Value::Int(15)]))
                .await
                .is_err()
        );
        Ok(())
    }
}
