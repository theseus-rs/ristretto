use ahash::{AHashMap, AHashSet};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classfile::attributes::RequiresFlags;
use ristretto_classfile::{JAVA_9, JAVA_17, JAVA_18};
use ristretto_classloader::module::{
    Exports, ModuleDescriptor, ModuleSource, Opens, Provides, Requires, ResolvedConfiguration,
    ResolvedModule,
};
use ristretto_classloader::{
    Class, FieldLayoutToken, GcObject, InstanceLayoutToken, Object, RefArrayLayoutToken, Reference,
    StringLayoutSpec, TlabHashMapSpec, Value,
};
use ristretto_gc::{GarbageCollector, TYPE_ID_BYTE_ARRAY};
use ristretto_macros::intrinsic_method;
use ristretto_types::module_access::ModuleAccess;
use ristretto_types::{DefinedModule, Thread, VM};
use ristretto_types::{Parameters, Result};
use std::borrow::Cow;
use std::sync::Arc;
use tracing::{debug, warn};

/// Boots the module system and returns the boot layer.
///
/// This method initializes the Java Platform Module System (JPMS) and creates the boot layer
/// containing the system modules (java.base, etc.) and any application modules specified
/// on the command line.
#[intrinsic_method(
    "jdk/internal/module/ModuleBootstrap.boot()Ljava/lang/ModuleLayer;",
    Any
)]
pub async fn boot<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let module_system = vm.module_system();
    let resolved_config = module_system.resolved_configuration_arc();

    if resolved_config.is_empty() {
        debug!("No resolved modules; creating empty boot layer");
        return create_empty_layer(&thread).await;
    }

    debug!("Creating boot layer with {} modules", resolved_config.len());

    let layer = create_populated_layer(&thread, &resolved_config).await?;
    Ok(Some(layer))
}

type FieldLoc = FieldLayoutToken;

#[derive(Clone)]
struct InstanceAlloc {
    layout: InstanceLayoutToken,
}

impl InstanceAlloc {
    fn for_class(gc: &Arc<GarbageCollector>, class: &Arc<Class>) -> Result<Self> {
        Ok(Self {
            layout: InstanceLayoutToken::for_class(gc, class)?,
        })
    }

    #[inline]
    async fn alloc(&self, gc: &Arc<GarbageCollector>) -> Result<GcObject> {
        if let Some(obj) = GcObject::try_new_instance_tlab(gc, &self.layout) {
            #[cfg(target_family = "wasm")]
            gc.step();
            return Ok(obj);
        }
        Ok(GcObject::try_new_instance_with_layout_async(gc, &self.layout).await?)
    }
}

#[inline]
fn write_field(obj: &GcObject, loc: &FieldLoc, value: Value) -> Result<()> {
    Ok(obj.set_field_at_offset(loc, value)?)
}

#[inline]
fn write_value_field(target: &Value, loc: &FieldLoc, value: Value) -> Result<()> {
    let Value::Object(Some(obj)) = target else {
        return Err(ristretto_types::Error::InternalError(
            "Expected managed object instance".to_owned(),
        ));
    };
    write_field(obj, loc, value)
}

fn try_find_field_loc(
    gc: &Arc<GarbageCollector>,
    class: &Arc<Class>,
    name: &str,
) -> Option<FieldLoc> {
    FieldLayoutToken::for_class(gc, class, name).ok()
}

fn find_field_loc(gc: &Arc<GarbageCollector>, class: &Arc<Class>, name: &str) -> Result<FieldLoc> {
    try_find_field_loc(gc, class, name).ok_or_else(|| {
        ristretto_types::Error::InternalError(format!(
            "Missing expected field {}.{name}",
            class.name()
        ))
    })
}

fn find_all_field_locs(
    gc: &Arc<GarbageCollector>,
    class: &Arc<Class>,
    name: &str,
) -> Vec<FieldLoc> {
    FieldLayoutToken::all_for_class(gc, class, name)
}

fn try_find_field_slot(class: &Class, name: &str) -> Option<usize> {
    let layout = class.instance_layout().ok()?;
    layout
        .fields
        .iter()
        .enumerate()
        .rev()
        .find(|(_, f)| f.name() == name)
        .map(|(idx, _)| idx)
}

struct HashMapLayout {
    alloc: InstanceAlloc,
    load_factor: FieldLoc,
    table: FieldLoc,
    size: FieldLoc,
    threshold: FieldLoc,
}

struct HashNodeLayout {
    alloc: InstanceAlloc,
    array_layout: RefArrayLayoutToken,
    hash: FieldLoc,
    key: FieldLoc,
    value: FieldLoc,
    next: FieldLoc,
}

struct HashSetLayout {
    alloc: InstanceAlloc,
    map: FieldLoc,
    present: Value,
}

struct ArrayListLayout {
    alloc: InstanceAlloc,
    array_layout: RefArrayLayoutToken,
    element_data: FieldLoc,
    size: FieldLoc,
}

struct CopyOnWriteListLayout {
    alloc: InstanceAlloc,
    object_alloc: InstanceAlloc,
    lock: FieldLoc,
    array: FieldLoc,
}

struct DescriptorLayout {
    alloc: InstanceAlloc,
    name: FieldLoc,
    open: Option<FieldLoc>,
    automatic: Option<FieldLoc>,
    modifiers: Option<FieldLoc>,
    packages: FieldLoc,
    requires: FieldLoc,
    exports: FieldLoc,
    opens: FieldLoc,
    uses: FieldLoc,
    provides: FieldLoc,
    raw_version: Option<FieldLoc>,
    version: Option<FieldLoc>,
    main_class: Option<FieldLoc>,
    hash: Option<FieldLoc>,
}

struct RequiresLayout {
    alloc: InstanceAlloc,
    name: FieldLoc,
    mods: FieldLoc,
    raw_version: Option<FieldLoc>,
    version: Option<FieldLoc>,
}

struct ExportsLayout {
    alloc: InstanceAlloc,
    source: FieldLoc,
    mods: FieldLoc,
    targets: FieldLoc,
}

struct ProvidesLayout {
    alloc: InstanceAlloc,
    service: FieldLoc,
    providers: FieldLoc,
}

struct RequiresModifiers {
    transitive: (i32, Value),
    static_phase: (i32, Value),
    synthetic: (i32, Value),
    mandated: (i32, Value),
}

struct ModuleLayout {
    class: Arc<Class>,
    alloc: InstanceAlloc,
    name: FieldLoc,
    layer: FieldLoc,
    loader: FieldLoc,
    descriptor: FieldLoc,
    reads: FieldLoc,
    exported_packages: FieldLoc,
    open_packages: FieldLoc,
    enable_native_access: Option<FieldLoc>,
}

impl ModuleLayout {
    fn new(gc: &Arc<GarbageCollector>, module_class: Arc<Class>) -> Result<Self> {
        Ok(Self {
            alloc: InstanceAlloc::for_class(gc, &module_class)?,
            name: find_field_loc(gc, &module_class, "name")?,
            layer: find_field_loc(gc, &module_class, "layer")?,
            loader: find_field_loc(gc, &module_class, "loader")?,
            descriptor: find_field_loc(gc, &module_class, "descriptor")?,
            reads: find_field_loc(gc, &module_class, "reads")?,
            exported_packages: find_field_loc(gc, &module_class, "exportedPackages")?,
            open_packages: find_field_loc(gc, &module_class, "openPackages")?,
            enable_native_access: try_find_field_loc(gc, &module_class, "enableNativeAccess"),
            class: module_class,
        })
    }
}

struct SystemMrefFastPath {
    uri_alloc: InstanceAlloc,
    uri_scheme: FieldLoc,
    uri_path: FieldLoc,
    uri_port: FieldLoc,
    uri_hash: Option<FieldLoc>,
    jrt_scheme: Value,
    supplier_alloc: InstanceAlloc,
    supplier_mn: FieldLoc,
    mref_alloc: InstanceAlloc,
    descriptor: FieldLoc,
    location_locs: Vec<FieldLoc>,
    reader_supplier: FieldLoc,
    hash: Option<FieldLoc>,
}

/// Pre-resolved allocation layouts, field byte offsets, string deduplication cache, and scratch
/// storage shared across all phases of `ModuleBootstrap.boot()`.
struct BootstrapCtx {
    gc: Arc<GarbageCollector>,
    java_major: u16,
    empty_set: Value,
    compact_string: Option<StringLayoutSpec>,
    tlab_hash_map: TlabHashMapSpec,
    hash_map: HashMapLayout,
    hash_node: HashNodeLayout,
    hash_set: HashSetLayout,
    array_list: ArrayListLayout,
    cow_list: Option<CopyOnWriteListLayout>,
    descriptor: DescriptorLayout,
    requires: RequiresLayout,
    exports: ExportsLayout,
    opens: ExportsLayout,
    provides: ProvidesLayout,
    requires_mods: Option<RequiresModifiers>,
    strings: AHashMap<Box<str>, Value>,
    version_cache: AHashMap<String, Option<Value>>,
    bucket_scratch: Vec<Value>,
}

impl BootstrapCtx {
    #[expect(
        clippy::too_many_lines,
        reason = "resolves all bootstrap class allocation metadata and field byte offsets once up front"
    )]
    async fn new<T: Thread + 'static>(thread: &Arc<T>) -> Result<Self> {
        let vm = thread.vm()?;
        let gc = Arc::clone(vm.garbage_collector());
        let java_major = vm.java_major_version();

        let empty_set = thread
            .invoke(
                "java.util.Collections",
                "emptySet()Ljava/util/Set;",
                &[] as &[Value],
            )
            .await?
            .unwrap_or_else(Value::null);

        let compact_string = if java_major >= JAVA_9.java()
            && let Ok(str_class) = thread.class("java/lang/String").await
        {
            StringLayoutSpec::for_class(&gc, &str_class, true, false)
        } else {
            None
        };

        let map_class = thread.class("java/util/HashMap").await?;
        let hash_map = HashMapLayout {
            alloc: InstanceAlloc::for_class(&gc, &map_class)?,
            load_factor: find_field_loc(&gc, &map_class, "loadFactor")?,
            table: find_field_loc(&gc, &map_class, "table")?,
            size: find_field_loc(&gc, &map_class, "size")?,
            threshold: find_field_loc(&gc, &map_class, "threshold")?,
        };

        let node_class = thread.class("java/util/HashMap$Node").await?;
        let node_array_class = thread.class("[Ljava/util/HashMap$Node;").await?;
        let tlab_hash_map =
            TlabHashMapSpec::for_classes(&gc, &map_class, &node_class, &node_array_class)?;
        let hash_node = HashNodeLayout {
            alloc: InstanceAlloc::for_class(&gc, &node_class)?,
            array_layout: RefArrayLayoutToken::for_class(&gc, &node_array_class)?,
            hash: find_field_loc(&gc, &node_class, "hash")?,
            key: find_field_loc(&gc, &node_class, "key")?,
            value: find_field_loc(&gc, &node_class, "value")?,
            next: find_field_loc(&gc, &node_class, "next")?,
        };

        let set_class = thread.class("java/util/HashSet").await?;
        let present = set_class.static_value("PRESENT")?;
        let hash_set = HashSetLayout {
            alloc: InstanceAlloc::for_class(&gc, &set_class)?,
            map: find_field_loc(&gc, &set_class, "map")?,
            present,
        };

        let list_class = thread.class("java/util/ArrayList").await?;
        let obj_array_class = thread.class("[Ljava/lang/Object;").await?;
        let array_list = ArrayListLayout {
            alloc: InstanceAlloc::for_class(&gc, &list_class)?,
            array_layout: RefArrayLayoutToken::for_class(&gc, &obj_array_class)?,
            element_data: find_field_loc(&gc, &list_class, "elementData")?,
            size: find_field_loc(&gc, &list_class, "size")?,
        };

        let descriptor_class = thread.class("java/lang/module/ModuleDescriptor").await?;
        let descriptor = DescriptorLayout {
            alloc: InstanceAlloc::for_class(&gc, &descriptor_class)?,
            name: find_field_loc(&gc, &descriptor_class, "name")?,
            open: try_find_field_loc(&gc, &descriptor_class, "open"),
            automatic: try_find_field_loc(&gc, &descriptor_class, "automatic"),
            modifiers: try_find_field_loc(&gc, &descriptor_class, "modifiers"),
            packages: find_field_loc(&gc, &descriptor_class, "packages")?,
            requires: find_field_loc(&gc, &descriptor_class, "requires")?,
            exports: find_field_loc(&gc, &descriptor_class, "exports")?,
            opens: find_field_loc(&gc, &descriptor_class, "opens")?,
            uses: find_field_loc(&gc, &descriptor_class, "uses")?,
            provides: find_field_loc(&gc, &descriptor_class, "provides")?,
            raw_version: try_find_field_loc(&gc, &descriptor_class, "rawVersionString"),
            version: try_find_field_loc(&gc, &descriptor_class, "version"),
            main_class: try_find_field_loc(&gc, &descriptor_class, "mainClass"),
            hash: try_find_field_loc(&gc, &descriptor_class, "hash"),
        };

        let requires_class = thread
            .class("java/lang/module/ModuleDescriptor$Requires")
            .await?;
        let requires = RequiresLayout {
            alloc: InstanceAlloc::for_class(&gc, &requires_class)?,
            name: find_field_loc(&gc, &requires_class, "name")?,
            mods: find_field_loc(&gc, &requires_class, "mods")?,
            raw_version: try_find_field_loc(&gc, &requires_class, "rawCompiledVersion"),
            version: try_find_field_loc(&gc, &requires_class, "compiledVersion"),
        };

        let exports_class = thread
            .class("java/lang/module/ModuleDescriptor$Exports")
            .await?;
        let exports = ExportsLayout {
            alloc: InstanceAlloc::for_class(&gc, &exports_class)?,
            source: find_field_loc(&gc, &exports_class, "source")?,
            mods: find_field_loc(&gc, &exports_class, "mods")?,
            targets: find_field_loc(&gc, &exports_class, "targets")?,
        };

        let opens_class = thread
            .class("java/lang/module/ModuleDescriptor$Opens")
            .await?;
        let opens = ExportsLayout {
            alloc: InstanceAlloc::for_class(&gc, &opens_class)?,
            source: find_field_loc(&gc, &opens_class, "source")?,
            mods: find_field_loc(&gc, &opens_class, "mods")?,
            targets: find_field_loc(&gc, &opens_class, "targets")?,
        };

        let provides_class = thread
            .class("java/lang/module/ModuleDescriptor$Provides")
            .await?;
        let provides = ProvidesLayout {
            alloc: InstanceAlloc::for_class(&gc, &provides_class)?,
            service: find_field_loc(&gc, &provides_class, "service")?,
            providers: find_field_loc(&gc, &provides_class, "providers")?,
        };

        Ok(Self {
            gc,
            java_major,
            empty_set,
            compact_string,
            tlab_hash_map,
            hash_map,
            hash_node,
            hash_set,
            array_list,
            cow_list: None,
            descriptor,
            requires,
            exports,
            opens,
            provides,
            requires_mods: None,
            strings: AHashMap::with_capacity(2048),
            version_cache: AHashMap::with_capacity(8),
            bucket_scratch: Vec::with_capacity(256),
        })
    }

    /// Interns a high-identity string (such as a module name or URI scheme) into the VM
    /// `StringPool`, caching it locally to avoid repeated pool locks.
    async fn intern_pooled<T: Thread + 'static>(
        &mut self,
        thread: &Arc<T>,
        s: &str,
    ) -> Result<Value> {
        if let Some(cached) = self.strings.get(s) {
            return Ok(cached.clone());
        }
        let val = thread.intern_string(s).await?;
        self.strings.insert(s.into(), val.clone());
        Ok(val)
    }

    /// Allocates and deduplicates a Java `String` locally for boot module metadata (packages,
    /// uses, provides, versions, URI paths) without registering thousands of weak `StringPool`
    /// entries in `gc.weak_slots`.
    async fn cached_string<T: Thread + 'static>(
        &mut self,
        thread: &Arc<T>,
        s: &str,
    ) -> Result<Value> {
        if let Some(cached) = self.strings.get(s) {
            return Ok(cached.clone());
        }
        let val = if let Some(spec) = &self.compact_string
            && s.is_ascii()
            && s.len() <= 64 * 1024
        {
            let bytes: &[i8] = zerocopy::transmute_ref!(s.as_bytes());
            if s.len() <= 4096
                && let Some(str_obj) = GcObject::try_new_string_tlab(&self.gc, spec, None, bytes)
            {
                #[cfg(target_family = "wasm")]
                self.gc.step();
                Value::Object(Some(str_obj))
            } else {
                let array_obj =
                    GcObject::try_from_primitive_slice_async(&self.gc, TYPE_ID_BYTE_ARRAY, bytes)
                        .await?;
                let str_obj =
                    GcObject::try_new_instance_with_layout_async(&self.gc, spec.instance_layout())
                        .await?;
                write_field(&str_obj, spec.value_field(), Value::Object(Some(array_obj)))?;
                Value::Object(Some(str_obj))
            }
        } else {
            thread.intern_string(s).await?
        };
        self.strings.insert(s.into(), val.clone());
        Ok(val)
    }

    async fn cached_dotted<T: Thread + 'static>(
        &mut self,
        thread: &Arc<T>,
        s: &str,
    ) -> Result<(Value, i32)> {
        let dotted = to_dotted(s);
        let hash = string_hash_code(dotted.as_ref());
        let val = self.cached_string(thread, dotted.as_ref()).await?;
        Ok((val, hash))
    }

    async fn parse_version<T: Thread + 'static>(
        &mut self,
        thread: &Arc<T>,
        ver: &str,
    ) -> Result<Option<Value>> {
        if let Some(cached) = self.version_cache.get(ver) {
            return Ok(cached.clone());
        }
        let ver_str = self.cached_string(thread, ver).await?;
        let parsed = match thread
            .invoke(
                "java.lang.module.ModuleDescriptor$Version",
                "parse(Ljava/lang/String;)Ljava/lang/module/ModuleDescriptor$Version;",
                &[ver_str],
            )
            .await
        {
            Ok(Some(v)) if !v.is_null() => Some(v),
            Ok(_) => None,
            Err(err) if is_illegal_argument_exception(&err) => None,
            Err(err) => return Err(err),
        };
        self.version_cache.insert(ver.to_owned(), parsed.clone());
        Ok(parsed)
    }

    async fn ensure_requires_mods<T: Thread + 'static>(
        &mut self,
        thread: &Arc<T>,
    ) -> Result<&RequiresModifiers> {
        if self.requires_mods.is_none() {
            let mod_class = thread
                .class("java/lang/module/ModuleDescriptor$Requires$Modifier")
                .await?;
            let transitive = mod_class.static_value("TRANSITIVE")?;
            let static_phase = mod_class.static_value("STATIC")?;
            let synthetic = mod_class.static_value("SYNTHETIC")?;
            let mandated = mod_class.static_value("MANDATED")?;
            self.requires_mods = Some(RequiresModifiers {
                transitive: (identity_hash_code(&transitive)?, transitive),
                static_phase: (identity_hash_code(&static_phase)?, static_phase),
                synthetic: (identity_hash_code(&synthetic)?, synthetic),
                mandated: (identity_hash_code(&mandated)?, mandated),
            });
        }
        self.requires_mods.as_ref().ok_or_else(|| {
            ristretto_types::Error::InternalError("RequiresModifiers uninitialized".to_owned())
        })
    }

    async fn ensure_cow_list<T: Thread + 'static>(&mut self, thread: &Arc<T>) -> Result<()> {
        if self.cow_list.is_none() {
            let list_class = thread
                .class("java/util/concurrent/CopyOnWriteArrayList")
                .await?;
            let object_class = thread.class("java/lang/Object").await?;
            self.cow_list = Some(CopyOnWriteListLayout {
                alloc: InstanceAlloc::for_class(&self.gc, &list_class)?,
                object_alloc: InstanceAlloc::for_class(&self.gc, &object_class)?,
                lock: find_field_loc(&self.gc, &list_class, "lock")?,
                array: find_field_loc(&self.gc, &list_class, "array")?,
            });
        }
        Ok(())
    }

    async fn create_hashed_map(&mut self, entries: Vec<(i32, Value, Value)>) -> Result<Value> {
        if let Some(map_obj) =
            GcObject::try_new_hash_map_tlab(&self.gc, &self.tlab_hash_map, &entries)
        {
            #[cfg(target_family = "wasm")]
            self.gc.step();
            return Ok(Value::Object(Some(map_obj)));
        }

        let map_obj = self.hash_map.alloc.alloc(&self.gc).await?;
        let size = entries.len();
        if size == 0 {
            write_field(&map_obj, &self.hash_map.load_factor, Value::Float(0.75))?;
            return Ok(Value::Object(Some(map_obj)));
        }

        let minimum_capacity = size.saturating_mul(4).div_ceil(3).max(1);
        let capacity = minimum_capacity
            .checked_next_power_of_two()
            .unwrap_or(1 << 30)
            .min(1 << 30);
        let mask = capacity - 1;

        self.bucket_scratch.clear();
        self.bucket_scratch.resize(capacity, Value::Object(None));

        for (raw_hash, key, value) in entries {
            let hash = spread_hash(raw_hash);
            let bucket_index = usize::try_from(hash.cast_unsigned())? & mask;
            let Some(bucket_slot) = self.bucket_scratch.get_mut(bucket_index) else {
                self.bucket_scratch.clear();
                return Err(ristretto_types::Error::InternalError(
                    "invalid hash bucket".to_owned(),
                ));
            };
            let next = std::mem::replace(bucket_slot, Value::Object(None));
            let node_obj = self.hash_node.alloc.alloc(&self.gc).await?;
            write_field(&node_obj, &self.hash_node.hash, Value::Int(hash))?;
            write_field(&node_obj, &self.hash_node.key, key)?;
            write_field(&node_obj, &self.hash_node.value, value)?;
            if !next.is_null() {
                write_field(&node_obj, &self.hash_node.next, next)?;
            }
            *bucket_slot = Value::Object(Some(node_obj));
        }

        let table_obj = GcObject::try_new_reference_array_with_layout_async(
            &self.gc,
            &self.hash_node.array_layout,
            capacity,
        )
        .await?;
        for (idx, bucket) in self.bucket_scratch.drain(..).enumerate() {
            if !bucket.is_null() {
                table_obj.set_ref_element_at(idx, bucket)?;
            }
        }

        write_field(&map_obj, &self.hash_map.load_factor, Value::Float(0.75))?;
        write_field(
            &map_obj,
            &self.hash_map.table,
            Value::Object(Some(table_obj)),
        )?;
        write_field(
            &map_obj,
            &self.hash_map.size,
            Value::Int(i32::try_from(size)?),
        )?;
        write_field(
            &map_obj,
            &self.hash_map.threshold,
            Value::Int(i32::try_from(capacity.saturating_mul(3) / 4)?),
        )?;
        Ok(Value::Object(Some(map_obj)))
    }

    async fn create_hashed_set(&mut self, values: Vec<(i32, Value)>) -> Result<Value> {
        if let Some(set_obj) = GcObject::try_new_hash_set_tlab(
            &self.gc,
            &self.tlab_hash_map,
            &self.hash_set.alloc.layout,
            &self.hash_set.map,
            &self.hash_set.present,
            &values,
        ) {
            #[cfg(target_family = "wasm")]
            self.gc.step();
            return Ok(Value::Object(Some(set_obj)));
        }

        let present = self.hash_set.present.clone();
        let entries = values
            .into_iter()
            .map(|(hash, key)| (hash, key, present.clone()))
            .collect();
        let map = self.create_hashed_map(entries).await?;

        let set_obj = self.hash_set.alloc.alloc(&self.gc).await?;
        write_field(&set_obj, &self.hash_set.map, map)?;
        Ok(Value::Object(Some(set_obj)))
    }

    async fn create_object_array(&self, values: Vec<Value>) -> Result<Value> {
        if let Some(arr_obj) =
            GcObject::try_new_ref_array_tlab(&self.gc, &self.array_list.array_layout, &values)
        {
            #[cfg(target_family = "wasm")]
            self.gc.step();
            return Ok(Value::Object(Some(arr_obj)));
        }
        let arr_obj = GcObject::try_new_reference_array_with_layout_async(
            &self.gc,
            &self.array_list.array_layout,
            values.len(),
        )
        .await?;
        for (idx, val) in values.into_iter().enumerate() {
            if !val.is_null() {
                arr_obj.set_ref_element_at(idx, val)?;
            }
        }
        Ok(Value::Object(Some(arr_obj)))
    }

    async fn create_array_list(&self, values: Vec<Value>) -> Result<Value> {
        let size = i32::try_from(values.len())?;
        let elements = self.create_object_array(values).await?;
        let list_obj = self.array_list.alloc.alloc(&self.gc).await?;
        write_field(&list_obj, &self.array_list.element_data, elements)?;
        if size != 0 {
            write_field(&list_obj, &self.array_list.size, Value::Int(size))?;
        }
        Ok(Value::Object(Some(list_obj)))
    }

    async fn create_copy_on_write_array_list<T: Thread + 'static>(
        &mut self,
        thread: &Arc<T>,
        values: Vec<Value>,
    ) -> Result<Value> {
        self.ensure_cow_list(thread).await?;
        let elements = self.create_object_array(values).await?;
        let Some(cow) = self.cow_list.as_ref() else {
            return Err(ristretto_types::Error::InternalError(
                "CopyOnWriteArrayList layout unavailable".to_owned(),
            ));
        };
        let lock_obj = cow.object_alloc.alloc(&self.gc).await?;
        let list_obj = cow.alloc.alloc(&self.gc).await?;
        write_field(&list_obj, &cow.lock, Value::Object(Some(lock_obj)))?;
        write_field(&list_obj, &cow.array, elements)?;
        Ok(Value::Object(Some(list_obj)))
    }

    async fn create_string_set_dotted<'a, T: Thread + 'static>(
        &mut self,
        thread: &Arc<T>,
        items: impl IntoIterator<Item = &'a String>,
    ) -> Result<Value> {
        let iter = items.into_iter();
        let cap = iter.size_hint().0;
        let mut seen = AHashSet::with_capacity(cap);
        let mut values = Vec::with_capacity(cap);
        for item in iter {
            let dotted = to_dotted(item);
            if seen.insert(dotted.clone()) {
                let hash = string_hash_code(dotted.as_ref());
                let value = self.cached_string(thread, dotted.as_ref()).await?;
                values.push((hash, value));
            }
        }
        self.create_hashed_set(values).await
    }

    async fn create_string_set_from_vec<T: Thread + 'static>(
        &mut self,
        thread: &Arc<T>,
        items: &[String],
    ) -> Result<Value> {
        let mut seen = AHashSet::with_capacity(items.len());
        let mut values = Vec::with_capacity(items.len());
        for item in items {
            if seen.insert(item.as_str()) {
                let value = self.intern_pooled(thread, item).await?;
                values.push((string_hash_code(item), value));
            }
        }
        self.create_hashed_set(values).await
    }
}

/// Creates a fully populated boot layer with all resolved modules.
async fn create_populated_layer<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
) -> Result<Value> {
    let mut ctx = BootstrapCtx::new(thread).await?;

    // Create Java ModuleDescriptor objects via direct field construction.
    let mut java_descriptors: AHashMap<String, Value> =
        AHashMap::with_capacity(resolved_config.len());
    for rm in resolved_config.modules() {
        let desc = rm.descriptor();
        let java_desc =
            create_module_descriptor_direct(thread, &mut ctx, desc, rm.reference().is_automatic())
                .await?;
        java_descriptors.insert(desc.name.clone(), java_desc);
    }

    debug!("Created {} module descriptors", java_descriptors.len());

    // Create the ModuleLayer shell (fields set later to break circular ref).
    let layer_class = thread.class("java/lang/ModuleLayer").await?;
    let layer_object = InstanceAlloc::for_class(&ctx.gc, &layer_class)?
        .alloc(&ctx.gc)
        .await?;
    let layer_value = Value::Object(Some(layer_object));

    // Create Module objects and register with the VM.
    let module_class = thread.class("java/lang/Module").await?;
    let module_layout = ModuleLayout::new(&ctx.gc, module_class)?;
    let (name_to_module, module_map) = create_module_objects(
        thread,
        &mut ctx,
        resolved_config,
        &module_layout,
        &java_descriptors,
        &layer_value,
    )
    .await?;
    debug!("Created {} module objects", module_map.len());

    // Immediately re-point early-bootstrap Class mirrors (primitives and boot classes loaded
    // before ModuleBootstrap.boot()) to the canonical boot Module instances before running
    // Java code in `populate_module_edges` or `create_configuration_object` (for example,
    // `Paths.get` / `ModuleFinder.of` for `--module-path` modules, which triggers enum
    // reflection checks via `AccessibleObject.checkCanSetAccessible`).
    let class_mirror_class = thread.class("java/lang/Class").await.ok();
    let class_module_slot = class_mirror_class
        .as_deref()
        .and_then(|cls| try_find_field_slot(cls, "module"));
    update_primitive_class_modules(thread, &module_map, class_module_slot).await;
    update_loaded_class_modules(thread, &module_map, class_module_slot).await;

    // Populate reads, exportedPackages, and openPackages on Module objects.
    populate_module_edges(
        thread,
        &mut ctx,
        resolved_config,
        &module_layout,
        &module_map,
    )
    .await?;
    debug!("Populated module edges");

    // Create Configuration and set ModuleLayer fields.
    let config_value =
        create_configuration_object(thread, &mut ctx, resolved_config, &java_descriptors).await?;
    debug!("Created module configuration");
    set_layer_fields(
        thread,
        &mut ctx,
        &layer_class,
        &layer_value,
        &config_value,
        &name_to_module,
        &module_map,
    )
    .await?;

    // Register ServicesCatalog for ServiceLoader support.
    register_services_catalog_on_layer(
        thread,
        &mut ctx,
        resolved_config,
        &module_map,
        &layer_class,
        &layer_value,
    )
    .await;

    apply_enable_native_access(thread, resolved_config, &module_layout, &module_map);
    apply_jdk11_illegal_access(thread, resolved_config, &layer_value).await;

    debug!("Boot layer created with {} modules", resolved_config.len());

    Ok(layer_value)
}

/// Applies JEP 261 `--illegal-access` (default `permit`) on Java 11 through 15 so unnamed-module
/// reflective access to JDK 8 system packages matches `OpenJDK` 11's `ModuleBootstrap.addIllegalAccess`.
async fn apply_jdk11_illegal_access<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
    layer_value: &Value,
) {
    let Ok(vm) = thread.vm() else {
        return;
    };
    // JEP 396/403 switched the default to deny in JDK 16 and removed --illegal-access in JDK 17.
    if vm.java_major_version() >= JAVA_17.java() {
        return;
    }
    let Ok(Some(system_modules)) = thread
        .invoke(
            "jdk.internal.module.SystemModulesMap",
            "allSystemModules()Ljdk/internal/module/SystemModules;",
            &[] as &[Value],
        )
        .await
    else {
        return;
    };
    if system_modules.is_null() {
        return;
    }
    let extra_exports_or_opens =
        !resolved_config.add_exports().is_empty() || !resolved_config.add_opens().is_empty();
    let Ok(bootstrap_class) = thread.class("jdk/internal/module/ModuleBootstrap").await else {
        return;
    };
    let Some(add_illegal_access) = bootstrap_class.method(
        "addIllegalAccess",
        "(Ljava/lang/module/ModuleFinder;Ljdk/internal/module/SystemModules;Ljava/lang/ModuleLayer;Z)V",
    ) else {
        return;
    };
    if let Err(error) = thread
        .execute(
            &bootstrap_class,
            &add_illegal_access,
            &[
                Value::Object(None),
                system_modules,
                layer_value.clone(),
                Value::from(extra_exports_or_opens),
            ],
        )
        .await
    {
        debug!("ModuleBootstrap.addIllegalAccess skipped: {error}");
    }
}

/// `OpenJDK` 24/25 `jdk.internal.module.ModuleLoaderMap.nativeAccessModules()` allowlist.
fn is_default_native_access_system_module(name: &str, java_major: u16) -> bool {
    if java_major < 24 {
        return matches!(name, "java.base" | "jdk.incubator.foreign");
    }
    matches!(
        name,
        "java.base"
            | "java.desktop"
            | "java.instrument"
            | "java.management"
            | "java.prefs"
            | "java.rmi"
            | "java.security.jgss"
            | "java.smartcardio"
            | "jdk.accessibility"
            | "jdk.attach"
            | "jdk.compiler"
            | "jdk.crypto.cryptoki"
            | "jdk.crypto.mscapi"
            | "jdk.hotspot.agent"
            | "jdk.internal.le"
            | "jdk.internal.vm.ci"
            | "jdk.jdi"
            | "jdk.jfr"
            | "jdk.jpackage"
            | "jdk.management"
            | "jdk.management.agent"
            | "jdk.net"
            | "jdk.sctp"
            | "jdk.security.auth"
    )
}

/// Applies `--enable-native-access` / `jdk.module.enable.native.access.*` and boot-module
/// native access grants on `java.lang.Module` (JDK 17+).
fn apply_enable_native_access<T: Thread + 'static>(
    thread: &Arc<T>,
    resolved_config: &ResolvedConfiguration,
    module_layout: &ModuleLayout,
    module_map: &AHashMap<String, (Value, i32)>,
) {
    let Some(native_loc) = &module_layout.enable_native_access else {
        return;
    };
    let Ok(vm) = thread.vm() else {
        return;
    };
    let java_major = vm.java_major_version();
    for rm in resolved_config.modules() {
        if matches!(rm.reference().source(), ModuleSource::System)
            && is_default_native_access_system_module(rm.name(), java_major)
            && let Some((module_value, _)) = module_map.get(rm.name())
        {
            let _ = write_value_field(module_value, native_loc, Value::from(true));
        }
    }

    let mut targets: Vec<String> = Vec::new();
    for (key, value) in vm.system_properties() {
        if key.starts_with("jdk.module.enable.native.access.") {
            for name in value.split(',').filter(|s| !s.is_empty()) {
                targets.push(name.to_string());
            }
        }
    }
    let (_, enable_specs) =
        crate::properties::parse_native_access_runtime_args(vm.runtime_arguments());
    for spec in enable_specs {
        for name in spec.split(',').filter(|s| !s.is_empty()) {
            targets.push(name.to_string());
        }
    }

    if !targets.is_empty() {
        vm.native_memory().set_allow_foreign_host_access(true);
    }

    for target in targets {
        if target == "ALL-UNNAMED" {
            if let Ok(all_unnamed) = module_layout.class.static_value("ALL_UNNAMED_MODULE") {
                let _ = write_value_field(&all_unnamed, native_loc, Value::from(true));
            }
        } else if let Some((module_value, _)) = module_map.get(&target) {
            let _ = write_value_field(module_value, native_loc, Value::from(true));
        }
    }
}

/// Creates `java.lang.Module` objects for each resolved module and registers them with the VM.
async fn create_module_objects<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    resolved_config: &ResolvedConfiguration,
    module_layout: &ModuleLayout,
    java_descriptors: &AHashMap<String, Value>,
    layer_value: &Value,
) -> Result<(Value, AHashMap<String, (Value, i32)>)> {
    let vm = thread.vm()?;

    let mut module_map: AHashMap<String, (Value, i32)> =
        AHashMap::with_capacity(resolved_config.len());
    let mut name_entries = Vec::with_capacity(resolved_config.len());

    for rm in resolved_config.modules() {
        let desc = rm.descriptor();
        let name_str = ctx.intern_pooled(thread, &desc.name).await?;

        // Reuse any early-bootstrap placeholder `java.lang.Module` (whose `layer` is still null)
        // in place so classes loaded during `initPhase1` (including hidden/lambda classes and
        // constant-pool cached mirrors such as `Object.class` in `AccessibleObject`) preserve
        // pointer identity (`callerModule == declaringModule`) with the canonical boot `Module`.
        let existing_placeholder = vm
            .module_system()
            .get_module(&desc.name)
            .and_then(|defined| defined.module_object)
            .filter(|module| {
                module.as_object_ref().is_ok_and(|obj| {
                    obj.class().name() == "java/lang/Module"
                        && obj.value("layer").is_ok_and(|layer| layer.is_null())
                })
            });

        let module_value = if let Some(existing) = existing_placeholder {
            write_value_field(&existing, &module_layout.name, name_str.clone())?;
            write_value_field(&existing, &module_layout.layer, layer_value.clone())?;
            // Boot-loaded modules have a null class loader (bootstrap loader).
            write_value_field(&existing, &module_layout.loader, Value::Object(None))?;
            if let Some(java_desc) = java_descriptors.get(&desc.name) {
                write_value_field(&existing, &module_layout.descriptor, java_desc.clone())?;
            }
            existing
        } else {
            let module_obj = module_layout.alloc.alloc(&ctx.gc).await?;
            write_field(&module_obj, &module_layout.name, name_str.clone())?;
            write_field(&module_obj, &module_layout.layer, layer_value.clone())?;
            if let Some(java_desc) = java_descriptors.get(&desc.name) {
                write_field(&module_obj, &module_layout.descriptor, java_desc.clone())?;
            }
            Value::Object(Some(module_obj))
        };
        let mod_hash = identity_hash_code(&module_value)?;

        name_entries.push((string_hash_code(&desc.name), name_str, module_value.clone()));

        let mut defined = DefinedModule::new(desc.name.clone(), desc.is_open());
        defined.version.clone_from(&desc.version);
        defined.packages = desc
            .packages
            .iter()
            .map(|p| to_dotted(p).into_owned())
            .collect();
        defined.module_object = Some(module_value.clone());
        vm.module_system().define_module(defined);

        module_map.insert(desc.name.clone(), (module_value, mod_hash));
    }

    let name_to_module = ctx.create_hashed_map(name_entries).await?;
    Ok((name_to_module, module_map))
}

/// Populates `reads`, `exportedPackages`, and `openPackages` fields on Module objects.
async fn populate_module_edges<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    resolved_config: &ResolvedConfiguration,
    module_layout: &ModuleLayout,
    module_map: &AHashMap<String, (Value, i32)>,
) -> Result<()> {
    let mut read_all_unnamed_modules = Vec::new();
    for rm in resolved_config.modules() {
        if let Some((module_value, _)) = module_map.get(rm.name()) {
            let mut reads = Vec::with_capacity(rm.reads().len());
            let mut reads_all_unnamed = rm.reference().is_automatic();
            for read_name in rm.reads() {
                if read_name == "ALL-UNNAMED" {
                    reads_all_unnamed = true;
                } else if let Some((target, hash)) = module_map.get(read_name) {
                    reads.push((*hash, target.clone()));
                }
            }
            let reads_set = ctx.create_hashed_set(reads).await?;
            write_value_field(module_value, &module_layout.reads, reads_set)?;
            if reads_all_unnamed {
                read_all_unnamed_modules.push(module_value.clone());
            }
        }
    }
    debug!("Populated module reads");

    let everyone_module = module_layout
        .class
        .static_value("EVERYONE_MODULE")
        .ok()
        .filter(|v| !matches!(v, Value::Object(None)))
        .and_then(|v| identity_hash_code(&v).ok().map(|h| (v, h)));
    if everyone_module.is_none() {
        warn!(
            "Module.EVERYONE_MODULE is null; unqualified exports/opens in Java-side Module API may return incorrect results"
        );
    }

    let all_unnamed_module = module_layout
        .class
        .static_value("ALL_UNNAMED_MODULE")
        .ok()
        .filter(|v| !matches!(v, Value::Object(None)))
        .and_then(|v| identity_hash_code(&v).ok().map(|h| (v, h)));

    for rm in resolved_config.modules() {
        if let Some((module_value, _)) = module_map.get(rm.name()) {
            let desc = rm.descriptor();
            let extra_exports = resolved_config.add_exports().get(rm.name());
            let extra_opens = resolved_config.add_opens().get(rm.name());
            populate_exported_packages(
                thread,
                ctx,
                module_value,
                &module_layout.exported_packages,
                desc,
                extra_exports,
                module_map,
                everyone_module.as_ref(),
                all_unnamed_module.as_ref(),
            )
            .await?;
            populate_open_packages(
                thread,
                ctx,
                module_value,
                &module_layout.open_packages,
                desc,
                extra_opens,
                module_map,
                everyone_module.as_ref(),
                all_unnamed_module.as_ref(),
            )
            .await?;
        }
    }

    for module_value in read_all_unnamed_modules {
        thread
            .invoke(
                "java.lang.Module",
                "implAddReadsAllUnnamed()V",
                std::slice::from_ref(&module_value),
            )
            .await?;
    }

    Ok(())
}

fn push_unique_module(targets: &mut Vec<(i32, Value)>, hash: i32, module: &Value) {
    let already_present = targets.iter().any(|(existing_hash, existing)| {
        *existing_hash == hash
            && match (existing, module) {
                (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
                (Value::Object(None), Value::Object(None)) => true,
                _ => false,
            }
    });
    if !already_present {
        targets.push((hash, module.clone()));
    }
}

#[expect(clippy::too_many_arguments)]
async fn populate_exported_packages<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    module_value: &Value,
    exported_packages_loc: &FieldLoc,
    desc: &ModuleDescriptor,
    extra_exports: Option<&AHashMap<String, AHashSet<String>>>,
    module_map: &AHashMap<String, (Value, i32)>,
    everyone_module: Option<&(Value, i32)>,
    all_unnamed_module: Option<&(Value, i32)>,
) -> Result<()> {
    if desc.exports.is_empty() && extra_exports.is_none() {
        let exports_map = ctx.create_hashed_map(Vec::new()).await?;
        write_value_field(module_value, exported_packages_loc, exports_map)?;
        return Ok(());
    }
    let mut pkg_targets: AHashMap<Cow<'_, str>, Vec<(i32, Value)>> =
        AHashMap::with_capacity(desc.exports.len());
    for export in &desc.exports {
        let package_name = to_dotted(&export.package);
        let targets = pkg_targets.entry(package_name).or_default();
        match export.targets.as_ref() {
            None => {
                if let Some((everyone, hash)) = everyone_module {
                    push_unique_module(targets, *hash, everyone);
                }
            }
            Some(names) => {
                for target in names {
                    if let Some((m, hash)) = module_map.get(target) {
                        push_unique_module(targets, *hash, m);
                    }
                }
            }
        }
    }
    if let Some(extras) = extra_exports {
        for (pkg, target_names) in extras {
            let package_name = to_dotted(pkg);
            let targets = pkg_targets.entry(package_name).or_default();
            for target in target_names {
                if target == "ALL-UNNAMED" {
                    if let Some((unnamed, hash)) = all_unnamed_module {
                        push_unique_module(targets, *hash, unnamed);
                    }
                } else if let Some((m, hash)) = module_map.get(target) {
                    push_unique_module(targets, *hash, m);
                }
            }
        }
    }
    let mut entries = Vec::with_capacity(pkg_targets.len());
    for (package_name, target_values) in pkg_targets {
        let hash = string_hash_code(package_name.as_ref());
        let package = ctx.cached_string(thread, package_name.as_ref()).await?;
        let target_set = ctx.create_hashed_set(target_values).await?;
        entries.push((hash, package, target_set));
    }
    let exports_map = ctx.create_hashed_map(entries).await?;
    write_value_field(module_value, exported_packages_loc, exports_map)?;
    Ok(())
}

#[expect(clippy::too_many_arguments)]
async fn populate_open_packages<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    module_value: &Value,
    open_packages_loc: &FieldLoc,
    desc: &ModuleDescriptor,
    extra_opens: Option<&AHashMap<String, AHashSet<String>>>,
    module_map: &AHashMap<String, (Value, i32)>,
    everyone_module: Option<&(Value, i32)>,
    all_unnamed_module: Option<&(Value, i32)>,
) -> Result<()> {
    if desc.opens.is_empty() && extra_opens.is_none() {
        let opens_map = ctx.create_hashed_map(Vec::new()).await?;
        write_value_field(module_value, open_packages_loc, opens_map)?;
        return Ok(());
    }
    let mut pkg_targets: AHashMap<Cow<'_, str>, Vec<(i32, Value)>> =
        AHashMap::with_capacity(desc.opens.len());
    for open in &desc.opens {
        let package_name = to_dotted(&open.package);
        let targets = pkg_targets.entry(package_name).or_default();
        match open.targets.as_ref() {
            None => {
                if let Some((everyone, hash)) = everyone_module {
                    push_unique_module(targets, *hash, everyone);
                }
            }
            Some(names) => {
                for target in names {
                    if let Some((m, hash)) = module_map.get(target) {
                        push_unique_module(targets, *hash, m);
                    }
                }
            }
        }
    }
    if let Some(extras) = extra_opens {
        for (pkg, target_names) in extras {
            let package_name = to_dotted(pkg);
            let targets = pkg_targets.entry(package_name).or_default();
            for target in target_names {
                if target == "ALL-UNNAMED" {
                    if let Some((unnamed, hash)) = all_unnamed_module {
                        push_unique_module(targets, *hash, unnamed);
                    }
                } else if let Some((m, hash)) = module_map.get(target) {
                    push_unique_module(targets, *hash, m);
                }
            }
        }
    }
    let mut entries = Vec::with_capacity(pkg_targets.len());
    for (package_name, target_values) in pkg_targets {
        let hash = string_hash_code(package_name.as_ref());
        let package = ctx.cached_string(thread, package_name.as_ref()).await?;
        let target_set = ctx.create_hashed_set(target_values).await?;
        entries.push((hash, package, target_set));
    }
    let opens_map = ctx.create_hashed_map(entries).await?;
    write_value_field(module_value, open_packages_loc, opens_map)?;
    Ok(())
}

/// Creates the `java.lang.module.Configuration` Java object with `ResolvedModule` entries.
async fn create_configuration_object<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    resolved_config: &ResolvedConfiguration,
    java_descriptors: &AHashMap<String, Value>,
) -> Result<Value> {
    let config_class = thread.class("java/lang/module/Configuration").await?;
    let config_obj = InstanceAlloc::for_class(&ctx.gc, &config_class)?
        .alloc(&ctx.gc)
        .await?;
    let config_value = Value::Object(Some(config_obj));

    let (config_name_to_module, resolved_module_map) = create_resolved_modules(
        thread,
        ctx,
        resolved_config,
        java_descriptors,
        &config_value,
    )
    .await?;

    let empty_config = thread
        .invoke(
            "java.lang.module.Configuration",
            "empty()Ljava/lang/module/Configuration;",
            &[] as &[Value],
        )
        .await?;
    let config_parents = ctx
        .create_array_list(empty_config.into_iter().collect())
        .await?;

    let module_entries: Vec<(i32, Value)> = resolved_module_map
        .values()
        .map(|(val, hash)| (*hash, val.clone()))
        .collect();
    let config_modules_set = ctx.create_hashed_set(module_entries).await?;
    let config_graph =
        create_configuration_graph(ctx, resolved_config, &resolved_module_map).await?;

    write_value_field(
        &config_value,
        &find_field_loc(&ctx.gc, &config_class, "parents")?,
        config_parents,
    )?;
    write_value_field(
        &config_value,
        &find_field_loc(&ctx.gc, &config_class, "nameToModule")?,
        config_name_to_module,
    )?;
    write_value_field(
        &config_value,
        &find_field_loc(&ctx.gc, &config_class, "modules")?,
        config_modules_set,
    )?;
    write_value_field(
        &config_value,
        &find_field_loc(&ctx.gc, &config_class, "graph")?,
        config_graph,
    )?;

    Ok(config_value)
}

async fn try_init_system_mref_fast_path<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    mref_cls: &Arc<Class>,
) -> Option<SystemMrefFastPath> {
    let vm = thread.vm().ok()?;
    let has_patches = vm
        .system_properties()
        .keys()
        .any(|k| k.starts_with("jdk.module.patch."))
        || vm
            .runtime_arguments()
            .iter()
            .any(|a| a.starts_with("--patch-module"));
    if has_patches || mref_cls.name() != "jdk/internal/module/ModuleReferenceImpl" {
        return None;
    }

    let uri_class = thread.class("java/net/URI").await.ok()?;
    let uri_alloc = InstanceAlloc::for_class(&ctx.gc, &uri_class).ok()?;
    let uri_scheme = try_find_field_loc(&ctx.gc, &uri_class, "scheme")?;
    let uri_path = try_find_field_loc(&ctx.gc, &uri_class, "path")?;
    let uri_port = try_find_field_loc(&ctx.gc, &uri_class, "port")?;
    let uri_hash = try_find_field_loc(&ctx.gc, &uri_class, "hash");

    let supplier_class = thread
        .class("jdk/internal/module/SystemModuleFinders$1")
        .await
        .ok()?;
    if !supplier_class
        .interfaces()
        .ok()?
        .iter()
        .any(|iface| iface.name() == "java/util/function/Supplier")
        || supplier_class.instance_layout().ok()?.fields.len() != 1
        || !supplier_class
            .declared_field("val$mn")
            .is_ok_and(|f| f.field_type().descriptor() == "Ljava/lang/String;")
    {
        return None;
    }
    let supplier_alloc = InstanceAlloc::for_class(&ctx.gc, &supplier_class).ok()?;
    let supplier_mn = try_find_field_loc(&ctx.gc, &supplier_class, "val$mn")?;

    let mref_alloc = InstanceAlloc::for_class(&ctx.gc, mref_cls).ok()?;
    let descriptor = try_find_field_loc(&ctx.gc, mref_cls, "descriptor")?;
    let location_locs = find_all_field_locs(&ctx.gc, mref_cls, "location");
    if location_locs.is_empty() {
        return None;
    }
    let reader_supplier = try_find_field_loc(&ctx.gc, mref_cls, "readerSupplier")?;
    let hash = try_find_field_loc(&ctx.gc, mref_cls, "hash");
    let jrt_scheme = ctx.intern_pooled(thread, "jrt").await.ok()?;

    Some(SystemMrefFastPath {
        uri_alloc,
        uri_scheme,
        uri_path,
        uri_port,
        uri_hash,
        jrt_scheme,
        supplier_alloc,
        supplier_mn,
        mref_alloc,
        descriptor,
        location_locs,
        reader_supplier,
        hash,
    })
}

/// Directly constructs a system `ModuleReferenceImpl` (`location = jrt:/<module>`,
/// `readerSupplier = new SystemModuleFinders$1(name)`) without invoking
/// `SystemModuleFinders.toModuleReference` 70 times during bootstrap.
async fn create_system_mref_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    fast: &SystemMrefFastPath,
    desc: &ModuleDescriptor,
    java_desc: &Value,
) -> Result<(Value, Option<i32>)> {
    let mut path_buf = String::with_capacity(1 + desc.name.len());
    path_buf.push('/');
    path_buf.push_str(&desc.name);
    let path_str = ctx.cached_string(thread, &path_buf).await?;
    let name_str = ctx.intern_pooled(thread, &desc.name).await?;

    let can_prehash_uri = !desc.name.contains('%');
    let uri_hash = can_prehash_uri.then(|| jrt_uri_hash_code(&path_buf));

    let uri_obj = fast.uri_alloc.alloc(&ctx.gc).await?;
    write_field(&uri_obj, &fast.uri_scheme, fast.jrt_scheme.clone())?;
    write_field(&uri_obj, &fast.uri_path, path_str)?;
    write_field(&uri_obj, &fast.uri_port, Value::Int(-1))?;
    if let (Some(loc), Some(h)) = (&fast.uri_hash, uri_hash)
        && h != 0
    {
        write_field(&uri_obj, loc, Value::Int(h))?;
    }
    let uri_value = Value::Object(Some(uri_obj));

    let supplier_obj = fast.supplier_alloc.alloc(&ctx.gc).await?;
    write_field(&supplier_obj, &fast.supplier_mn, name_str)?;
    let supplier_value = Value::Object(Some(supplier_obj));

    // JDK-8275731 introduced deterministic `ModuleDescriptor.modsHashCode` (summing
    // `Enum.name().hashCode()`) in JDK 18; JDK 17 and earlier use identity `Enum.hashCode()`.
    let mref_hash = if ctx.java_major >= JAVA_18.java()
        && let Some(uh) = uri_hash
    {
        let h = java_descriptor_hash_code(desc, Some(java_desc))
            .wrapping_mul(43)
            .wrapping_add(uh)
            .wrapping_mul(43);
        Some(if h == 0 { -1 } else { h })
    } else {
        None
    };

    let mref_obj = fast.mref_alloc.alloc(&ctx.gc).await?;
    write_field(&mref_obj, &fast.descriptor, java_desc.clone())?;
    for loc in &fast.location_locs {
        write_field(&mref_obj, loc, uri_value.clone())?;
    }
    write_field(&mref_obj, &fast.reader_supplier, supplier_value)?;
    if let (Some(loc), Some(h)) = (&fast.hash, mref_hash) {
        write_field(&mref_obj, loc, Value::Int(h))?;
    }
    Ok((Value::Object(Some(mref_obj)), mref_hash))
}

/// Creates `ResolvedModule` Java objects and the `nameToModule` map for `Configuration`.
async fn create_resolved_modules<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    resolved_config: &ResolvedConfiguration,
    java_descriptors: &AHashMap<String, Value>,
    config_value: &Value,
) -> Result<(Value, AHashMap<String, (Value, i32)>)> {
    let mref_class = match thread
        .class("jdk/internal/module/ModuleReferenceImpl")
        .await
    {
        Ok(class) => Some(class),
        Err(_) => thread.class("java/lang/module/ModuleReference").await.ok(),
    };
    let resolved_module_class = thread.class("java/lang/module/ResolvedModule").await.ok();

    let mut resolved_module_map: AHashMap<String, (Value, i32)> =
        AHashMap::with_capacity(resolved_config.len());
    let mut name_entries = Vec::with_capacity(resolved_config.len());

    if let (Some(mref_cls), Some(rm_cls)) = (mref_class.as_ref(), resolved_module_class.as_ref()) {
        let rm_alloc = InstanceAlloc::for_class(&ctx.gc, rm_cls)?;
        let cf_loc = find_field_loc(&ctx.gc, rm_cls, "cf")?;
        let mref_loc = find_field_loc(&ctx.gc, rm_cls, "mref")?;
        let config_hash = identity_hash_code(config_value)?;
        let system_fast = try_init_system_mref_fast_path(thread, ctx, mref_cls).await;

        if system_fast.is_none() {
            let _ = thread.class("jdk/internal/module/ModuleBootstrap").await;
        }

        for rm in resolved_config.modules() {
            let desc = rm.descriptor();
            let java_desc = java_descriptors.get(&desc.name);

            let (mref_value, known_mref_hash) = if rm.reference().is_system()
                && let (Some(fast), Some(jdesc)) = (system_fast.as_ref(), java_desc)
            {
                create_system_mref_direct(thread, ctx, fast, desc, jdesc).await?
            } else {
                let mref = create_boot_module_reference(thread, rm, java_desc, mref_cls).await?;
                (mref, None)
            };

            let rm_obj = rm_alloc.alloc(&ctx.gc).await?;
            write_field(&rm_obj, &cf_loc, config_value.clone())?;
            write_field(&rm_obj, &mref_loc, mref_value)?;
            let rm_value = Value::Object(Some(rm_obj));
            let rm_hash = match known_mref_hash {
                Some(mref_hash) => config_hash ^ mref_hash,
                None => value_hash_code(thread, &rm_value).await?,
            };

            resolved_module_map.insert(desc.name.clone(), (rm_value.clone(), rm_hash));

            let name_str = ctx.intern_pooled(thread, &desc.name).await?;
            name_entries.push((string_hash_code(&desc.name), name_str, rm_value));
        }
    }

    let config_name_to_module = ctx.create_hashed_map(name_entries).await?;
    Ok((config_name_to_module, resolved_module_map))
}

/// Creates a `java.lang.module.ModuleReference` for a resolved boot-layer module.
async fn create_boot_module_reference<T: Thread + 'static>(
    thread: &Arc<T>,
    rm: &ResolvedModule,
    java_desc: Option<&Value>,
    mref_cls: &Arc<Class>,
) -> Result<Value> {
    let desc = rm.descriptor();

    if rm.reference().is_system()
        && let Some(java_desc) = java_desc
    {
        match thread
            .invoke(
                "jdk.internal.module.SystemModuleFinders",
                "toModuleReference(Ljava/lang/module/ModuleDescriptor;Ljdk/internal/module/ModuleTarget;Ljdk/internal/module/ModuleHashes;Ljdk/internal/module/ModuleHashes$HashSupplier;Ljdk/internal/module/ModuleResolution;)Ljava/lang/module/ModuleReference;",
                &[
                    java_desc.clone(),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ],
            )
            .await
        {
            Ok(Some(mref)) if !mref.is_null() => return Ok(mref),
            Ok(_) => {}
            Err(error) => {
                debug!(
                    "SystemModuleFinders.toModuleReference failed for {}: {error}",
                    desc.name
                );
            }
        }
    } else if let Some(location_path) = rm.reference().location() {
        let path_str = location_path.to_string_lossy();
        if let Ok(Some(mref)) = find_path_module_reference(thread, &path_str, &desc.name).await {
            return Ok(mref);
        }
        if let Some(java_desc) = java_desc
            && let Ok(uri) = create_file_uri(thread, &path_str).await
            && !uri.is_null()
            && let Ok(mref) = thread
                .object(
                    "jdk.internal.module.ModuleReferenceImpl",
                    "Ljava/lang/module/ModuleDescriptor;Ljava/net/URI;Ljava/util/function/Supplier;Ljdk/internal/module/ModulePatcher;Ljdk/internal/module/ModuleTarget;Ljdk/internal/module/ModuleHashes;Ljdk/internal/module/ModuleHashes$HashSupplier;Ljdk/internal/module/ModuleResolution;",
                    &[
                        java_desc.clone(),
                        uri,
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                    ],
                )
                .await
        {
            return Ok(mref);
        }
    }

    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let mut mref_object = Object::new_in_async(gc, mref_cls.clone()).await?;
    if let Some(java_desc) = java_desc {
        mref_object.set_value_unchecked("descriptor", java_desc.clone())?;
    }
    if vm.java_major_version() >= JAVA_18.java()
        && mref_cls.name() == "jdk/internal/module/ModuleReferenceImpl"
    {
        let hash = java_descriptor_hash_code(desc, java_desc)
            .wrapping_mul(43)
            .wrapping_mul(43);
        let hash = match hash {
            0 => -1,
            hash => hash,
        };
        mref_object.set_value_unchecked("hash", Value::Int(hash))?;
    }
    Ok(Value::try_from_object_async(gc, mref_object).await?)
}

/// Resolves a `ModuleReference` for a module located on disk (JAR or exploded directory) via
/// `ModuleFinder.of(Path...)`.
async fn find_path_module_reference<T: Thread + 'static>(
    thread: &Arc<T>,
    path_str: &str,
    module_name: &str,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let path_arg = thread.intern_string(path_str).await?;
    let empty_strings_class = thread.class("[Ljava/lang/String;").await?;
    let empty_strings = Value::try_new_object_async(
        gc,
        Reference::try_from((empty_strings_class, Vec::<Value>::new()))?,
    )
    .await?;
    let Some(path_obj) = thread
        .invoke(
            "java.nio.file.Paths",
            "get(Ljava/lang/String;[Ljava/lang/String;)Ljava/nio/file/Path;",
            &[path_arg, empty_strings],
        )
        .await?
    else {
        return Ok(None);
    };
    let path_array_class = thread.class("[Ljava/nio/file/Path;").await?;
    let path_array =
        Value::try_new_object_async(gc, Reference::try_from((path_array_class, vec![path_obj]))?)
            .await?;
    let Some(finder) = thread
        .invoke(
            "java.lang.module.ModuleFinder",
            "of([Ljava/nio/file/Path;)Ljava/lang/module/ModuleFinder;",
            &[path_array],
        )
        .await?
    else {
        return Ok(None);
    };
    if finder.is_null() {
        return Ok(None);
    }
    let finder_class = finder.as_object_ref()?.class().name().replace('/', ".");
    let name_arg = thread.intern_string(module_name).await?;
    let Some(opt) = thread
        .invoke(
            &finder_class,
            "find(Ljava/lang/String;)Ljava/util/Optional;",
            &[finder, name_arg],
        )
        .await?
    else {
        return Ok(None);
    };
    if opt.is_null() {
        return Ok(None);
    }
    let Some(mref) = thread
        .invoke(
            "java.util.Optional",
            "orElse(Ljava/lang/Object;)Ljava/lang/Object;",
            &[opt, Value::Object(None)],
        )
        .await?
    else {
        return Ok(None);
    };
    if mref.is_null() {
        return Ok(None);
    }
    Ok(Some(mref))
}

/// Converts a filesystem path string to a `java.net.URI` via `new File(path).toURI()`.
async fn create_file_uri<T: Thread + 'static>(thread: &Arc<T>, path_str: &str) -> Result<Value> {
    let path_arg = thread.intern_string(path_str).await?;
    let file_obj = thread
        .object("java.io.File", "Ljava/lang/String;", &[path_arg])
        .await?;
    let uri = thread
        .invoke("java.io.File", "toURI()Ljava/net/URI;", &[file_obj])
        .await?
        .unwrap_or_else(Value::null);
    Ok(uri)
}

/// Creates a `HashSet` Java object from an iterator of Values whose `hashCode` may be overridden.
async fn create_java_set_from_values<'a, T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    values: impl Iterator<Item = &'a Value>,
) -> Result<Value> {
    let mut hashed_values = Vec::with_capacity(values.size_hint().0);
    for value in values {
        hashed_values.push((value_hash_code(thread, value).await?, value.clone()));
    }
    ctx.create_hashed_set(hashed_values).await
}

/// Creates the graph map for `Configuration` (`Map<ResolvedModule, Set<ResolvedModule>>`).
async fn create_configuration_graph(
    ctx: &mut BootstrapCtx,
    resolved_config: &ResolvedConfiguration,
    resolved_module_map: &AHashMap<String, (Value, i32)>,
) -> Result<Value> {
    let mut entries = Vec::with_capacity(resolved_module_map.len());
    for rm in resolved_config.modules() {
        if let Some((rm_value, rm_hash)) = resolved_module_map.get(rm.name()) {
            let reads: Vec<(i32, Value)> = rm
                .reads()
                .iter()
                .filter_map(|read_name| {
                    resolved_module_map
                        .get(read_name)
                        .map(|(val, hash)| (*hash, val.clone()))
                })
                .collect();
            let reads_set = ctx.create_hashed_set(reads).await?;
            entries.push((*rm_hash, rm_value.clone(), reads_set));
        }
    }
    ctx.create_hashed_map(entries).await
}

/// Sets fields on the `ModuleLayer` Java object.
async fn set_layer_fields<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    layer_class: &Arc<Class>,
    layer_value: &Value,
    config_value: &Value,
    name_to_module: &Value,
    module_map: &AHashMap<String, (Value, i32)>,
) -> Result<()> {
    let layer_entries: Vec<(i32, Value)> = module_map
        .values()
        .map(|(val, hash)| (*hash, val.clone()))
        .collect();
    let layer_modules_set = ctx.create_hashed_set(layer_entries).await?;

    let empty_layer = thread
        .invoke(
            "java.lang.ModuleLayer",
            "empty()Ljava/lang/ModuleLayer;",
            &[] as &[Value],
        )
        .await?;
    let parents_list = ctx
        .create_array_list(empty_layer.into_iter().collect())
        .await?;
    write_value_field(
        layer_value,
        &find_field_loc(&ctx.gc, layer_class, "cf")?,
        config_value.clone(),
    )?;
    write_value_field(
        layer_value,
        &find_field_loc(&ctx.gc, layer_class, "parents")?,
        parents_list,
    )?;
    write_value_field(
        layer_value,
        &find_field_loc(&ctx.gc, layer_class, "nameToModule")?,
        name_to_module.clone(),
    )?;
    write_value_field(
        layer_value,
        &find_field_loc(&ctx.gc, layer_class, "modules")?,
        layer_modules_set,
    )?;

    Ok(())
}

/// Directly constructs a populated `java.util.concurrent.ConcurrentHashMap` with pre-hashed
/// `String` keys, avoiding ~100 interpreted `ConcurrentHashMap.put()` calls during `initPhase2`.
async fn build_concurrent_hash_map<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    entries: Vec<(i32, Value, Value)>,
) -> Result<Value> {
    let chm_class = thread
        .class("java/util/concurrent/ConcurrentHashMap")
        .await?;
    let chm_node_class = thread
        .class("java/util/concurrent/ConcurrentHashMap$Node")
        .await?;
    let chm_array_class = thread
        .class("[Ljava/util/concurrent/ConcurrentHashMap$Node;")
        .await?;

    let chm_alloc = InstanceAlloc::for_class(&ctx.gc, &chm_class)?;
    let chm_table_loc = find_field_loc(&ctx.gc, &chm_class, "table")?;
    let chm_base_count_loc = find_field_loc(&ctx.gc, &chm_class, "baseCount")?;
    let chm_size_ctl_loc = find_field_loc(&ctx.gc, &chm_class, "sizeCtl")?;

    let node_alloc = InstanceAlloc::for_class(&ctx.gc, &chm_node_class)?;
    let node_hash_loc = find_field_loc(&ctx.gc, &chm_node_class, "hash")?;
    let node_key_loc = find_field_loc(&ctx.gc, &chm_node_class, "key")?;
    let node_val_loc = find_field_loc(&ctx.gc, &chm_node_class, "val")?;
    let node_next_loc = find_field_loc(&ctx.gc, &chm_node_class, "next")?;
    let node_array_layout = RefArrayLayoutToken::for_class(&ctx.gc, &chm_array_class)?;

    let size = entries.len();
    let chm_obj = chm_alloc.alloc(&ctx.gc).await?;
    if size == 0 {
        return Ok(Value::Object(Some(chm_obj)));
    }

    let min_cap = size.saturating_mul(4).div_ceil(3).max(16);
    let capacity = min_cap
        .checked_next_power_of_two()
        .unwrap_or(1 << 30)
        .min(1 << 30);
    let mask = capacity - 1;

    ctx.bucket_scratch.clear();
    ctx.bucket_scratch.resize(capacity, Value::Object(None));

    for (raw_hash, key, val) in entries {
        let hash = chm_spread(raw_hash);
        let bucket_index = usize::try_from(hash.cast_unsigned())? & mask;
        let Some(bucket_slot) = ctx.bucket_scratch.get_mut(bucket_index) else {
            ctx.bucket_scratch.clear();
            return Err(ristretto_types::Error::InternalError(
                "invalid concurrent hash bucket".to_owned(),
            ));
        };
        let next = std::mem::replace(bucket_slot, Value::Object(None));
        let node_obj = node_alloc.alloc(&ctx.gc).await?;
        write_field(&node_obj, &node_hash_loc, Value::Int(hash))?;
        write_field(&node_obj, &node_key_loc, key)?;
        write_field(&node_obj, &node_val_loc, val)?;
        if !next.is_null() {
            write_field(&node_obj, &node_next_loc, next)?;
        }
        *bucket_slot = Value::Object(Some(node_obj));
    }

    let table_obj =
        GcObject::try_new_reference_array_with_layout_async(&ctx.gc, &node_array_layout, capacity)
            .await?;
    for (idx, bucket) in ctx.bucket_scratch.drain(..).enumerate() {
        if !bucket.is_null() {
            table_obj.set_ref_element_at(idx, bucket)?;
        }
    }

    let size_ctl = i32::try_from(capacity - (capacity >> 2))?;
    write_field(&chm_obj, &chm_table_loc, Value::Object(Some(table_obj)))?;
    write_field(
        &chm_obj,
        &chm_base_count_loc,
        Value::Long(i64::try_from(size)?),
    )?;
    write_field(&chm_obj, &chm_size_ctl_loc, Value::Int(size_ctl))?;
    Ok(Value::Object(Some(chm_obj)))
}

/// Registers modules in `ServicesCatalog` for `ServiceLoader` support.
async fn register_services_catalog_on_layer<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    resolved_config: &ResolvedConfiguration,
    module_map: &AHashMap<String, (Value, i32)>,
    layer_class: &Arc<Class>,
    layer_value: &Value,
) {
    let result: Result<()> = async {
        let catalog_class = thread.class("jdk/internal/module/ServicesCatalog").await?;
        let catalog_alloc = InstanceAlloc::for_class(&ctx.gc, &catalog_class)?;
        let catalog_map_loc = find_field_loc(&ctx.gc, &catalog_class, "map")?;

        let sp_class = thread
            .class("jdk/internal/module/ServicesCatalog$ServiceProvider")
            .await?;
        let sp_alloc = InstanceAlloc::for_class(&ctx.gc, &sp_class)?;
        let sp_module_loc = find_field_loc(&ctx.gc, &sp_class, "module")?;
        let sp_provider_loc = find_field_loc(&ctx.gc, &sp_class, "providerName")?;

        let mut providers_by_service: AHashMap<Cow<'_, str>, Vec<Value>> =
            AHashMap::with_capacity(64);
        for (name, (module_value, _)) in module_map {
            if let Some(rm) = resolved_config.get(name) {
                for provides in &rm.descriptor().provides {
                    let service = to_dotted(&provides.service);
                    let service_providers = providers_by_service.entry(service).or_default();
                    for provider_name in &provides.implementations {
                        let sp_obj = sp_alloc.alloc(&ctx.gc).await?;
                        let (pn_str, _) = ctx.cached_dotted(thread, provider_name).await?;
                        write_field(&sp_obj, &sp_module_loc, module_value.clone())?;
                        write_field(&sp_obj, &sp_provider_loc, pn_str)?;
                        service_providers.push(Value::Object(Some(sp_obj)));
                    }
                }
            }
        }

        let mut chm_entries = Vec::with_capacity(providers_by_service.len());
        for (service, providers) in providers_by_service {
            let hash = string_hash_code(service.as_ref());
            let service_key = ctx.cached_string(thread, service.as_ref()).await?;
            let provider_list = ctx
                .create_copy_on_write_array_list(thread, providers)
                .await?;
            chm_entries.push((hash, service_key, provider_list));
        }

        let chm_value = build_concurrent_hash_map(thread, ctx, chm_entries).await?;
        let catalog_obj = catalog_alloc.alloc(&ctx.gc).await?;
        write_field(&catalog_obj, &catalog_map_loc, chm_value)?;

        let catalog_loc = find_field_loc(&ctx.gc, layer_class, "servicesCatalog")?;
        write_value_field(layer_value, &catalog_loc, Value::Object(Some(catalog_obj)))?;
        Ok(())
    }
    .await;

    if let Err(e) = result {
        debug!("ServicesCatalog registration failed (non-fatal): {e}");
    }
}

/// Updates the module field on every loaded boot-loader Class object whose package
/// belongs to a now-defined named module.
async fn update_loaded_class_modules<T: Thread + 'static>(
    thread: &Arc<T>,
    module_map: &AHashMap<String, (Value, i32)>,
    class_module_slot: Option<usize>,
) {
    let Ok(vm) = thread.vm() else { return };
    let mut class_loader = vm.class_loader().read().await.clone();
    while let Some(parent) = class_loader.parent().await {
        class_loader = parent;
    }
    let classes = class_loader.loaded_classes().await;
    let resolved_config = vm.module_system().resolved_configuration();
    for class in classes {
        if class.is_primitive() {
            continue;
        }
        let Ok(Some(class_obj)) = class.object() else {
            continue;
        };
        let raw_name = class.name();
        let element_name = raw_name.trim_start_matches('[');
        let package = if class.is_array() {
            if let Some(inner) = element_name
                .strip_prefix('L')
                .and_then(|s| s.strip_suffix(';'))
            {
                ristretto_classloader::ClassLoader::package_from_class_name(inner)
            } else {
                "java/lang"
            }
        } else {
            ristretto_classloader::ClassLoader::package_from_class_name(raw_name)
        };
        let Some(name) = resolved_config.find_module_for_package(package) else {
            continue;
        };
        let Some((canonical, _)) = module_map.get(name) else {
            continue;
        };
        let Ok(mut obj_mut) = class_obj.as_object_mut() else {
            continue;
        };
        let current_module = match class_module_slot {
            Some(slot) => obj_mut.value_at_slot(slot),
            None => obj_mut.value("module"),
        };
        let Ok(current_module) = current_module else {
            continue;
        };
        let same = !current_module.is_null()
            && match (&current_module, canonical) {
                (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
                _ => false,
            };
        if same {
            continue;
        }
        if let Some(slot) = class_module_slot {
            let _ = obj_mut.set_value_at_slot(slot, canonical.clone());
        } else {
            let _ = obj_mut.set_value_unchecked("module", canonical.clone());
        }
    }
}

/// Updates primitive class modules to point to `java.base`.
async fn update_primitive_class_modules<T: Thread + 'static>(
    thread: &Arc<T>,
    module_map: &AHashMap<String, (Value, i32)>,
    class_module_slot: Option<usize>,
) {
    if let Some((java_base_value, _)) = module_map.get("java.base") {
        let primitives = [
            "boolean", "byte", "char", "double", "float", "int", "long", "short", "void",
        ];
        for prim_name in &primitives {
            if let Ok(prim_class) = thread.class(prim_name).await
                && let Ok(Some(class_obj)) = prim_class.object()
                && let Ok(mut obj_mut) = class_obj.as_object_mut()
            {
                if let Some(slot) = class_module_slot {
                    let _ = obj_mut.set_value_at_slot(slot, java_base_value.clone());
                } else {
                    let _ = obj_mut.set_value_unchecked("module", java_base_value.clone());
                }
            }
        }
    }
}

/// Creates an empty boot layer (fallback when no modules are resolved).
async fn create_empty_layer<T: Thread + 'static>(thread: &Arc<T>) -> Result<Option<Value>> {
    let configuration = thread
        .object("java/lang/module/Configuration", "", &[] as &[Value])
        .await?;
    let empty_list = thread
        .object("java/util/ArrayList", "", &[] as &[Value])
        .await?;
    let module_layer = thread
        .object(
            "java/lang/ModuleLayer",
            "Ljava/lang/module/Configuration;Ljava/util/List;Ljava/util/function/Function;",
            &[configuration, empty_list, Value::Object(None)],
        )
        .await?;
    Ok(Some(module_layer))
}

/// Creates a Java `ModuleDescriptor` object directly via pre-resolved byte offsets.
#[expect(clippy::too_many_lines)]
async fn create_module_descriptor_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    desc: &ModuleDescriptor,
    is_automatic: bool,
) -> Result<Value> {
    let name_val = ctx.intern_pooled(thread, &desc.name).await?;

    let pkg_set = if desc.packages.is_empty() {
        ctx.empty_set.clone()
    } else {
        ctx.create_string_set_dotted(thread, &desc.packages).await?
    };

    let deterministic_mod_hash = ctx.java_major >= JAVA_18.java();

    let req_set = if desc.requires.is_empty() {
        ctx.empty_set.clone()
    } else if deterministic_mod_hash {
        let mut values = Vec::with_capacity(desc.requires.len());
        for req in &desc.requires {
            let req_obj = create_requires_direct(thread, ctx, req).await?;
            values.push((requires_hash_code(req), req_obj));
        }
        ctx.create_hashed_set(values).await?
    } else {
        let mut raw = Vec::with_capacity(desc.requires.len());
        for req in &desc.requires {
            raw.push(create_requires_direct(thread, ctx, req).await?);
        }
        create_java_set_from_values(thread, ctx, raw.iter()).await?
    };

    let exp_set = if desc.exports.is_empty() {
        ctx.empty_set.clone()
    } else if deterministic_mod_hash {
        let mut values = Vec::with_capacity(desc.exports.len());
        for export in &desc.exports {
            let exp_obj = create_exports_direct(thread, ctx, export).await?;
            values.push((exports_hash_code(export), exp_obj));
        }
        ctx.create_hashed_set(values).await?
    } else {
        let mut raw = Vec::with_capacity(desc.exports.len());
        for export in &desc.exports {
            raw.push(create_exports_direct(thread, ctx, export).await?);
        }
        create_java_set_from_values(thread, ctx, raw.iter()).await?
    };

    let opens_set = if desc.opens.is_empty() {
        ctx.empty_set.clone()
    } else if deterministic_mod_hash {
        let mut values = Vec::with_capacity(desc.opens.len());
        for open in &desc.opens {
            let open_obj = create_opens_direct(thread, ctx, open).await?;
            values.push((opens_hash_code(open), open_obj));
        }
        ctx.create_hashed_set(values).await?
    } else {
        let mut raw = Vec::with_capacity(desc.opens.len());
        for open in &desc.opens {
            raw.push(create_opens_direct(thread, ctx, open).await?);
        }
        create_java_set_from_values(thread, ctx, raw.iter()).await?
    };

    let uses_set = if desc.uses.is_empty() {
        ctx.empty_set.clone()
    } else {
        ctx.create_string_set_dotted(thread, &desc.uses).await?
    };

    let provides_set = if desc.provides.is_empty() {
        ctx.empty_set.clone()
    } else if deterministic_mod_hash {
        let mut values = Vec::with_capacity(desc.provides.len());
        for prov in &desc.provides {
            let prov_obj = create_provides_direct(thread, ctx, prov).await?;
            values.push((provides_hash_code(prov), prov_obj));
        }
        ctx.create_hashed_set(values).await?
    } else {
        let mut raw = Vec::with_capacity(desc.provides.len());
        for prov in &desc.provides {
            raw.push(create_provides_direct(thread, ctx, prov).await?);
        }
        create_java_set_from_values(thread, ctx, raw.iter()).await?
    };

    let (raw_ver, parsed_ver) = if let Some(ver) = &desc.version {
        if let Some(parsed_v) = ctx.parse_version(thread, ver).await? {
            (None, Some(parsed_v))
        } else {
            let raw_v = ctx.cached_string(thread, ver).await?;
            (Some(raw_v), None)
        }
    } else {
        (None, None)
    };
    let version_parsed = parsed_ver.is_some() && ctx.descriptor.version.is_some();

    let main_class_val = if let Some(mc) = &desc.main_class {
        let (mc_str, _) = ctx.cached_dotted(thread, mc).await?;
        Some(mc_str)
    } else {
        None
    };

    let md_obj = ctx.descriptor.alloc.alloc(&ctx.gc).await?;
    write_field(&md_obj, &ctx.descriptor.name, name_val)?;
    if desc.is_open()
        && let Some(loc) = &ctx.descriptor.open
    {
        write_field(&md_obj, loc, Value::Int(1))?;
    }
    if is_automatic && let Some(loc) = &ctx.descriptor.automatic {
        write_field(&md_obj, loc, Value::Int(1))?;
    }
    if let Some(loc) = &ctx.descriptor.modifiers {
        write_field(&md_obj, loc, ctx.empty_set.clone())?;
    }
    write_field(&md_obj, &ctx.descriptor.packages, pkg_set)?;
    write_field(&md_obj, &ctx.descriptor.requires, req_set)?;
    write_field(&md_obj, &ctx.descriptor.exports, exp_set)?;
    write_field(&md_obj, &ctx.descriptor.opens, opens_set)?;
    write_field(&md_obj, &ctx.descriptor.uses, uses_set)?;
    write_field(&md_obj, &ctx.descriptor.provides, provides_set)?;
    if let (Some(loc), Some(val)) = (&ctx.descriptor.raw_version, raw_ver) {
        write_field(&md_obj, loc, val)?;
    }
    if let (Some(loc), Some(val)) = (&ctx.descriptor.version, parsed_ver) {
        write_field(&md_obj, loc, val)?;
    }
    if let (Some(loc), Some(val)) = (&ctx.descriptor.main_class, main_class_val) {
        write_field(&md_obj, loc, val)?;
    }
    if deterministic_mod_hash && let Some(loc) = &ctx.descriptor.hash {
        write_field(
            &md_obj,
            loc,
            Value::Int(module_descriptor_hash_code(desc, version_parsed)),
        )?;
    }

    Ok(Value::Object(Some(md_obj)))
}

/// Creates a `ModuleDescriptor$Requires` object directly.
async fn create_requires_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    req: &Requires,
) -> Result<Value> {
    let name_val = ctx.intern_pooled(thread, &req.name).await?;
    let mods_val = if req.flags.is_empty() {
        ctx.empty_set.clone()
    } else {
        create_requires_modifier_set(thread, ctx, req.flags).await?
    };
    let (raw_ver, parsed_ver) = if let Some(ver) = &req.version {
        if let Some(parsed_v) = ctx.parse_version(thread, ver).await? {
            (None, Some(parsed_v))
        } else {
            let raw_v = ctx.cached_string(thread, ver).await?;
            (Some(raw_v), None)
        }
    } else {
        (None, None)
    };

    let obj = ctx.requires.alloc.alloc(&ctx.gc).await?;
    write_field(&obj, &ctx.requires.name, name_val)?;
    write_field(&obj, &ctx.requires.mods, mods_val)?;
    if let (Some(loc), Some(val)) = (&ctx.requires.raw_version, raw_ver) {
        write_field(&obj, loc, val)?;
    }
    if let (Some(loc), Some(val)) = (&ctx.requires.version, parsed_ver) {
        write_field(&obj, loc, val)?;
    }

    Ok(Value::Object(Some(obj)))
}

/// Creates a `ModuleDescriptor$Exports` object directly.
async fn create_exports_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    export: &Exports,
) -> Result<Value> {
    let (source_val, _) = ctx.cached_dotted(thread, &export.package).await?;
    let targets_val = match &export.targets {
        None => ctx.empty_set.clone(),
        Some(targets) => ctx.create_string_set_from_vec(thread, targets).await?,
    };

    let obj = ctx.exports.alloc.alloc(&ctx.gc).await?;
    write_field(&obj, &ctx.exports.source, source_val)?;
    write_field(&obj, &ctx.exports.mods, ctx.empty_set.clone())?;
    write_field(&obj, &ctx.exports.targets, targets_val)?;

    Ok(Value::Object(Some(obj)))
}

/// Creates a `ModuleDescriptor$Opens` object directly.
async fn create_opens_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    open: &Opens,
) -> Result<Value> {
    let (source_val, _) = ctx.cached_dotted(thread, &open.package).await?;
    let targets_val = match &open.targets {
        None => ctx.empty_set.clone(),
        Some(targets) => ctx.create_string_set_from_vec(thread, targets).await?,
    };

    let obj = ctx.opens.alloc.alloc(&ctx.gc).await?;
    write_field(&obj, &ctx.opens.source, source_val)?;
    write_field(&obj, &ctx.opens.mods, ctx.empty_set.clone())?;
    write_field(&obj, &ctx.opens.targets, targets_val)?;

    Ok(Value::Object(Some(obj)))
}

/// Creates a `ModuleDescriptor$Provides` object directly.
async fn create_provides_direct<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    prov: &Provides,
) -> Result<Value> {
    let (svc_val, _) = ctx.cached_dotted(thread, &prov.service).await?;
    let mut providers = Vec::with_capacity(prov.implementations.len());
    for impl_class in &prov.implementations {
        let (impl_str, _) = ctx.cached_dotted(thread, impl_class).await?;
        providers.push(impl_str);
    }
    let providers_list = ctx.create_array_list(providers).await?;

    let obj = ctx.provides.alloc.alloc(&ctx.gc).await?;
    write_field(&obj, &ctx.provides.service, svc_val)?;
    write_field(&obj, &ctx.provides.providers, providers_list)?;

    Ok(Value::Object(Some(obj)))
}

/// Creates a `HashSet` containing Requires.Modifier enum values from flags.
async fn create_requires_modifier_set<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx: &mut BootstrapCtx,
    flags: RequiresFlags,
) -> Result<Value> {
    let mods = ctx.ensure_requires_mods(thread).await?;
    let mut modifiers = Vec::with_capacity(4);
    if flags.contains(RequiresFlags::TRANSITIVE) {
        modifiers.push((mods.transitive.0, mods.transitive.1.clone()));
    }
    if flags.contains(RequiresFlags::STATIC_PHASE) {
        modifiers.push((mods.static_phase.0, mods.static_phase.1.clone()));
    }
    if flags.contains(RequiresFlags::SYNTHETIC) {
        modifiers.push((mods.synthetic.0, mods.synthetic.1.clone()));
    }
    if flags.contains(RequiresFlags::MANDATED) {
        modifiers.push((mods.mandated.0, mods.mandated.1.clone()));
    }
    ctx.create_hashed_set(modifiers).await
}

fn string_hash_code(value: &str) -> i32 {
    value.encode_utf16().fold(0i32, |hash, character| {
        hash.wrapping_mul(31).wrapping_add(i32::from(character))
    })
}

/// Exact `java.net.URI.hashCode()` for hierarchical `jrt:/<module>` URIs with no `%` escapes.
fn jrt_uri_hash_code(path: &str) -> i32 {
    string_hash_code("jrt")
        .wrapping_mul(127)
        .wrapping_add(string_hash_code(path))
}

fn combine_hash_code(hash: i32, value: i32) -> i32 {
    hash.wrapping_mul(43).wrapping_add(value)
}

fn is_illegal_argument_exception(err: &ristretto_types::Error) -> bool {
    match err {
        ristretto_types::Error::JavaError(
            ristretto_types::JavaError::IllegalArgumentException(_),
        ) => true,
        ristretto_types::Error::Throwable(throwable) => {
            let Ok(obj) = throwable.as_object_ref() else {
                return false;
            };
            let mut current = Some(obj.class().clone());
            while let Some(class) = current {
                if class.name() == "java/lang/IllegalArgumentException" {
                    return true;
                }
                current = class.parent().ok().flatten();
            }
            false
        }
        _ => false,
    }
}

fn string_set_hash_code<'a>(values: impl IntoIterator<Item = &'a String>) -> i32 {
    let mut seen = AHashSet::new();
    values.into_iter().fold(0i32, |hash, value| {
        if seen.insert(value.as_str()) {
            hash.wrapping_add(string_hash_code(value))
        } else {
            hash
        }
    })
}

fn dotted_string_set_hash_code<'a>(values: impl IntoIterator<Item = &'a String>) -> i32 {
    let mut seen = AHashSet::new();
    values.into_iter().fold(0i32, |hash, value| {
        let dotted = to_dotted(value);
        if seen.insert(dotted.clone()) {
            hash.wrapping_add(string_hash_code(dotted.as_ref()))
        } else {
            hash
        }
    })
}

fn requires_modifiers_hash_code(flags: RequiresFlags) -> i32 {
    let mut hash = 0i32;
    if flags.contains(RequiresFlags::TRANSITIVE) {
        hash = hash.wrapping_add(string_hash_code("TRANSITIVE"));
    }
    if flags.contains(RequiresFlags::STATIC_PHASE) {
        hash = hash.wrapping_add(string_hash_code("STATIC"));
    }
    if flags.contains(RequiresFlags::SYNTHETIC) {
        hash = hash.wrapping_add(string_hash_code("SYNTHETIC"));
    }
    if flags.contains(RequiresFlags::MANDATED) {
        hash = hash.wrapping_add(string_hash_code("MANDATED"));
    }
    hash
}

fn requires_hash_code(requires: &Requires) -> i32 {
    let mut hash = combine_hash_code(
        string_hash_code(&requires.name),
        requires_modifiers_hash_code(requires.flags),
    );
    if let Some(version) = &requires.version {
        hash = combine_hash_code(hash, string_hash_code(version));
    }
    hash
}

fn exports_hash_code(exports: &Exports) -> i32 {
    let source_hash = string_hash_code(to_dotted(&exports.package).as_ref());
    let targets_hash = exports.targets.as_ref().map_or(0, string_set_hash_code);
    combine_hash_code(source_hash, targets_hash)
}

fn opens_hash_code(opens: &Opens) -> i32 {
    let source_hash = string_hash_code(to_dotted(&opens.package).as_ref());
    let targets_hash = opens.targets.as_ref().map_or(0, string_set_hash_code);
    combine_hash_code(source_hash, targets_hash)
}

fn provides_hash_code(provides: &Provides) -> i32 {
    let providers_hash = provides
        .implementations
        .iter()
        .fold(1i32, |hash, provider| {
            hash.wrapping_mul(31)
                .wrapping_add(string_hash_code(to_dotted(provider).as_ref()))
        });
    combine_hash_code(
        string_hash_code(to_dotted(&provides.service).as_ref()),
        providers_hash,
    )
}

fn java_descriptor_hash_code(desc: &ModuleDescriptor, java_desc: Option<&Value>) -> i32 {
    if let Some(jdesc) = java_desc
        && let Ok(obj) = jdesc.as_object_ref()
    {
        if let Ok(h_val) = obj.value("hash")
            && let Ok(h) = h_val.as_i32()
            && h != 0
        {
            return h;
        }
        let version_parsed = obj.value("version").is_ok_and(|v| !v.is_null());
        return module_descriptor_hash_code(desc, version_parsed);
    }
    module_descriptor_hash_code(desc, true)
}

fn module_descriptor_hash_code(descriptor: &ModuleDescriptor, version_parsed: bool) -> i32 {
    let requires_hash = descriptor.requires.iter().fold(0i32, |hash, requires| {
        hash.wrapping_add(requires_hash_code(requires))
    });
    let exports_hash = descriptor.exports.iter().fold(0i32, |hash, exports| {
        hash.wrapping_add(exports_hash_code(exports))
    });
    let opens_hash = descriptor.opens.iter().fold(0i32, |hash, opens| {
        hash.wrapping_add(opens_hash_code(opens))
    });
    let provides_hash = descriptor.provides.iter().fold(0i32, |hash, provides| {
        hash.wrapping_add(provides_hash_code(provides))
    });
    let (version_field_hash, raw_version_field_hash) = match descriptor.version.as_deref() {
        Some(ver) if version_parsed => (string_hash_code(ver), 0),
        Some(ver) => (0, string_hash_code(ver)),
        None => (0, 0),
    };
    let main_class_hash = descriptor.main_class.as_deref().map_or(0, |main_class| {
        string_hash_code(to_dotted(main_class).as_ref())
    });

    let mut hash = string_hash_code(&descriptor.name);
    hash = combine_hash_code(hash, 0);
    hash = combine_hash_code(hash, requires_hash);
    hash = combine_hash_code(hash, dotted_string_set_hash_code(&descriptor.packages));
    hash = combine_hash_code(hash, exports_hash);
    hash = combine_hash_code(hash, opens_hash);
    hash = combine_hash_code(hash, dotted_string_set_hash_code(&descriptor.uses));
    hash = combine_hash_code(hash, provides_hash);
    hash = combine_hash_code(hash, version_field_hash);
    hash = combine_hash_code(hash, raw_version_field_hash);
    hash = combine_hash_code(hash, main_class_hash);
    if hash == 0 { -1 } else { hash }
}

async fn value_hash_code<T: Thread + 'static>(thread: &Arc<T>, value: &Value) -> Result<i32> {
    let receiver_class = value.as_object_ref()?.class().clone();
    let object_class = thread.class("java/lang/Object").await?;
    let method = object_class.resolve_method("hashCode", "()I")?;
    let target = receiver_class.select_concrete_method(&method)?;
    let class_name = target.declaring_class.name();

    if class_name == "java/lang/Object" {
        return identity_hash_code(value);
    }

    let result = match thread
        .invoke(class_name, "hashCode()I", std::slice::from_ref(value))
        .await
    {
        Ok(result) => result,
        Err(error) => {
            debug!("Failed to compute hashCode for {class_name}: {error:?}");
            return Err(error);
        }
    }
    .ok_or_else(|| {
        ristretto_types::Error::InternalError("hashCode returned no value".to_string())
    })?;
    Ok(result.as_i32()?)
}

fn identity_hash_code(value: &Value) -> Result<i32> {
    let Value::Object(Some(reference)) = value else {
        return Err(ristretto_types::Error::InternalError(
            "identity hash requires an object".into(),
        ));
    };
    let hash_code = u64::from_ne_bytes(reference.as_handle_i64().to_ne_bytes());
    #[expect(clippy::cast_possible_truncation)]
    let hash_code = (hash_code ^ (hash_code >> 32)) as u32;
    Ok(zerocopy::transmute!(hash_code))
}

#[inline]
fn spread_hash(hash: i32) -> i32 {
    let hash = u32::from_ne_bytes(hash.to_ne_bytes());
    let hash = hash ^ (hash >> 16);
    i32::from_ne_bytes(hash.to_ne_bytes())
}

/// Exact `java.util.concurrent.ConcurrentHashMap.spread(int)` (`(h ^ (h >>> 16)) & HASH_BITS`).
#[inline]
fn chm_spread(hash: i32) -> i32 {
    let hash = u32::from_ne_bytes(hash.to_ne_bytes());
    let spread = (hash ^ (hash >> 16)) & 0x7fff_ffff;
    i32::from_ne_bytes(spread.to_ne_bytes())
}

/// Converts JVM internal name format ('/' separated) to Java dotted format ('.' separated),
/// borrowing directly without allocating when already dotted.
#[inline]
fn to_dotted(name: &str) -> Cow<'_, str> {
    if name.contains('/') {
        Cow::Owned(name.replace('/', "."))
    } else {
        Cow::Borrowed(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_boot() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = boot(Arc::clone(&thread), Parameters::default())
            .await?
            .expect("module layer");
        let object = result.as_object_ref()?;
        let class = object.class();
        assert_eq!("java/lang/ModuleLayer", class.name());
        drop(object);

        let direct_hash = value_hash_code(&thread, &result).await?;
        let invoked_hash = thread
            .invoke(
                "java.lang.Object",
                "hashCode()I",
                std::slice::from_ref(&result),
            )
            .await?
            .expect("hash code")
            .as_i32()?;
        assert_eq!(invoked_hash, direct_hash);

        // Verify directly-constructed ConcurrentHashMap inside ServicesCatalog works via Java get().
        let catalog = result.as_object_ref()?.value("servicesCatalog")?;
        let svc_name = thread
            .intern_string("java.nio.charset.spi.CharsetProvider")
            .await?;
        let found = thread
            .invoke(
                "jdk.internal.module.ServicesCatalog",
                "findServices(Ljava/lang/String;)Ljava/util/List;",
                &[catalog, svc_name],
            )
            .await?
            .expect("services list");
        let size = thread
            .invoke("java.util.List", "size()I", std::slice::from_ref(&found))
            .await?
            .expect("size")
            .as_i32()?;
        assert!(size >= 1, "expected at least one CharsetProvider service");

        let vm = thread.vm()?;
        let resolved_configuration = vm.module_system().resolved_configuration_arc();
        for resolved_module in resolved_configuration.modules() {
            let descriptor = vm
                .module_system()
                .get_module(resolved_module.name())
                .and_then(|module| module.module_object)
                .expect("module")
                .as_object_ref()?
                .value("descriptor")?
                .clone();
            descriptor
                .as_object_mut()?
                .set_value_unchecked("hash", Value::Int(0))?;
            let java_hash = thread
                .invoke(
                    "java.lang.module.ModuleDescriptor",
                    "hashCode()I",
                    std::slice::from_ref(&descriptor),
                )
                .await?
                .expect("descriptor hash")
                .as_i32()?;
            let version_parsed = !descriptor.as_object_ref()?.value("version")?.is_null();
            assert_eq!(
                module_descriptor_hash_code(resolved_module.descriptor(), version_parsed),
                java_hash,
                "{} descriptor hash",
                resolved_module.name()
            );
        }
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "Verifies boot module reference locations and readers"
    )]
    async fn test_boot_module_reference_location_and_reader() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let layer = boot(Arc::clone(&thread), Parameters::default())
            .await?
            .expect("module layer");

        let config = vm
            .invoke(
                "java.lang.ModuleLayer",
                "configuration()Ljava/lang/module/Configuration;",
                std::slice::from_ref(&layer),
            )
            .await?
            .expect("configuration");
        let base_name = thread.intern_string("java.base").await?;
        let resolved_opt = vm
            .invoke(
                "java.lang.module.Configuration",
                "findModule(Ljava/lang/String;)Ljava/util/Optional;",
                &[config, base_name],
            )
            .await?
            .expect("optional resolved module");
        let resolved = vm
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[resolved_opt],
            )
            .await?
            .expect("resolved module");
        let mref = vm
            .invoke(
                "java.lang.module.ResolvedModule",
                "reference()Ljava/lang/module/ModuleReference;",
                &[resolved],
            )
            .await?
            .expect("module reference");
        let loc_opt = vm
            .invoke(
                "java.lang.module.ModuleReference",
                "location()Ljava/util/Optional;",
                std::slice::from_ref(&mref),
            )
            .await?
            .expect("location optional");
        let loc_uri = vm
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[loc_opt],
            )
            .await?
            .expect("location uri");
        let prehashed_uri_hash = loc_uri.as_object_ref()?.value("hash")?.as_i32()?;
        loc_uri
            .as_object_mut()?
            .set_value_unchecked("hash", Value::Int(0))?;
        let computed_uri_hash = vm
            .invoke(
                "java.net.URI",
                "hashCode()I",
                std::slice::from_ref(&loc_uri),
            )
            .await?
            .expect("uri hash")
            .as_i32()?;
        assert_eq!(prehashed_uri_hash, computed_uri_hash);
        assert_eq!(jrt_uri_hash_code("/java.base"), computed_uri_hash);

        let loc_str = vm
            .invoke("java.net.URI", "toString()Ljava/lang/String;", &[loc_uri])
            .await?
            .expect("uri string")
            .as_string()?;
        assert_eq!(loc_str, "jrt:/java.base");

        let reader = vm
            .invoke(
                "java.lang.module.ModuleReference",
                "open()Ljava/lang/module/ModuleReader;",
                &[mref],
            )
            .await?
            .expect("module reader");
        assert!(!reader.is_null());
        let obj_class_name = thread.intern_string("java/lang/Object.class").await?;
        let reader_class = reader.as_object_ref()?.class().name().replace('/', ".");
        let found_opt = vm
            .invoke(
                &reader_class,
                "find(Ljava/lang/String;)Ljava/util/Optional;",
                &[reader.clone(), obj_class_name],
            )
            .await?
            .expect("find optional");
        let found_uri = vm
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[found_opt],
            )
            .await?
            .expect("found uri");
        let found_str = vm
            .invoke("java.net.URI", "toString()Ljava/lang/String;", &[found_uri])
            .await?
            .expect("found uri string")
            .as_string()?;
        assert_eq!(found_str, "jrt:/java.base/java/lang/Object.class");
        let _ = vm.invoke(&reader_class, "close()V", &[reader]).await?;
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_create_boot_module_reference_non_system_and_fallback() -> Result<()> {
        use ristretto_classloader::module::{ModuleReference, ModuleSource};
        let (_vm, thread) = crate::test::thread().await?;
        let _ = thread.class("jdk/internal/module/ModuleBootstrap").await?;
        let mref_cls = thread
            .class("jdk/internal/module/ModuleReferenceImpl")
            .await?;

        let layer = boot(Arc::clone(&thread), Parameters::default())
            .await?
            .expect("module layer");
        let base_name = thread.intern_string("java.base").await?;
        let base_mod_opt = thread
            .invoke(
                "java.lang.ModuleLayer",
                "findModule(Ljava/lang/String;)Ljava/util/Optional;",
                &[layer, base_name],
            )
            .await?
            .expect("findModule");
        let base_mod = thread
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[base_mod_opt],
            )
            .await?
            .expect("base module");
        let java_desc = thread
            .invoke(
                "java.lang.Module",
                "getDescriptor()Ljava/lang/module/ModuleDescriptor;",
                &[base_mod],
            )
            .await?
            .expect("descriptor");

        // 1. Automatic JAR on disk resolved via ModuleFinder.of(Path...)
        let tmp_dir =
            std::env::temp_dir().join(format!("ristretto-modref-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let jar_path = tmp_dir.join("demoauto.jar");
        let empty_zip: [u8; 22] = [
            0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        std::fs::write(&jar_path, empty_zip)?;
        let rm_jar = ResolvedModule::new(ModuleReference::automatic(
            ModuleDescriptor::new("demoauto".to_string()),
            jar_path.clone(),
        ));
        let jar_mref =
            create_boot_module_reference(&thread, &rm_jar, Some(&java_desc), &mref_cls).await?;
        assert!(!jar_mref.is_null());

        // 2. Non-existent disk path falls back to ModuleReferenceImpl with file: URI
        let missing_path = tmp_dir.join("missing.jar");
        let rm_missing = ResolvedModule::new(ModuleReference::new(
            ModuleDescriptor::new("missing.mod".to_string()),
            ModuleSource::ModulePath,
            Some(missing_path),
        ));
        let file_mref =
            create_boot_module_reference(&thread, &rm_missing, Some(&java_desc), &mref_cls).await?;
        assert!(!file_mref.is_null());

        // 3. Non-system module with no location falls back to direct ModuleReferenceImpl allocation
        let rm_noloc = ResolvedModule::new(ModuleReference::new(
            ModuleDescriptor::new("synthetic.mod".to_string()),
            ModuleSource::Synthetic,
            None,
        ));
        let fallback_mref =
            create_boot_module_reference(&thread, &rm_noloc, Some(&java_desc), &mref_cls).await?;
        assert!(!fallback_mref.is_null());

        let _ = std::fs::remove_dir_all(&tmp_dir);
        Ok(())
    }

    #[test]
    fn test_default_native_access_system_module_allowlist() {
        assert!(is_default_native_access_system_module("java.base", 25));
        assert!(is_default_native_access_system_module("java.desktop", 25));
        assert!(is_default_native_access_system_module("jdk.net", 25));
        assert!(!is_default_native_access_system_module("java.logging", 25));
        assert!(!is_default_native_access_system_module("java.sql", 25));
        assert!(!is_default_native_access_system_module("java.xml", 25));
        assert!(!is_default_native_access_system_module("java.net.http", 25));
        assert!(!is_default_native_access_system_module(
            "jdk.httpserver",
            25
        ));

        assert!(is_default_native_access_system_module("java.base", 21));
        assert!(is_default_native_access_system_module(
            "jdk.incubator.foreign",
            17
        ));
        assert!(!is_default_native_access_system_module(
            "jdk.incubator.foreign",
            25
        ));
        assert!(!is_default_native_access_system_module("java.desktop", 21));
        assert!(!is_default_native_access_system_module("jdk.net", 21));
    }

    #[tokio::test]
    async fn test_create_module_objects_reuses_placeholder_and_preserves_identity() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let module_class = thread.class("java/lang/Module").await?;
        let layer_class = thread.class("java/lang/ModuleLayer").await?;
        let layer_value =
            Value::try_from_object_async(gc, Object::new_in_async(gc, layer_class).await?).await?;

        // Simulate an early-bootstrap placeholder Module (`layer == null`) for a synthetic module.
        let mut placeholder_obj = Object::new_in_async(gc, module_class.clone()).await?;
        let mod_name = "test.bootstrap.placeholder";
        let name_str = thread.intern_string(mod_name).await?;
        placeholder_obj.set_value_unchecked("name", name_str)?;
        placeholder_obj.set_value_unchecked("loader", Value::Object(None))?;
        let placeholder_val = Value::try_from_object_async(gc, placeholder_obj).await?;

        let mut defined = DefinedModule::new(mod_name.to_string(), false);
        defined.module_object = Some(placeholder_val.clone());
        vm.module_system().define_module(defined);

        let mut modules = std::collections::BTreeMap::new();
        modules.insert(
            mod_name.to_string(),
            ResolvedModule::new(ristretto_classloader::module::ModuleReference::new(
                ModuleDescriptor::new(mod_name.to_string()),
                ModuleSource::System,
                None,
            )),
        );
        let config =
            ResolvedConfiguration::new(modules, AHashMap::new(), AHashMap::new(), AHashMap::new());

        let mut ctx = BootstrapCtx::new(&thread).await?;
        let module_layout = ModuleLayout::new(&ctx.gc, module_class)?;
        let java_descriptors = AHashMap::new();
        let (_, module_map) = create_module_objects(
            &thread,
            &mut ctx,
            &config,
            &module_layout,
            &java_descriptors,
            &layer_value,
        )
        .await?;

        let (canonical, _) = module_map.get(mod_name).expect("canonical module");
        let same_ptr = match (&placeholder_val, canonical) {
            (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
            _ => false,
        };
        assert!(
            same_ptr,
            "create_module_objects should reuse early-bootstrap placeholder Module in place"
        );
        let assigned_layer = canonical.as_object_ref()?.value("layer")?;
        assert!(
            !assigned_layer.is_null(),
            "reused placeholder Module should now carry the boot layer"
        );

        // Once the Module already has a non-null layer, a subsequent call allocates a fresh Module.
        let (_, second_map) = create_module_objects(
            &thread,
            &mut ctx,
            &config,
            &module_layout,
            &java_descriptors,
            &layer_value,
        )
        .await?;
        let (second, _) = second_map.get(mod_name).expect("second module");
        let reused_populated = match (canonical, second) {
            (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
            _ => false,
        };
        assert!(
            !reused_populated,
            "create_module_objects should not mutate a Module that already has a layer"
        );
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "compares boot ModuleLayer descriptor against ModuleFinder.ofSystem() via Java calls"
    )]
    async fn test_boot_descriptor_matches_system_finder() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let boot_layer = thread
            .invoke(
                "java.lang.ModuleLayer",
                "boot()Ljava/lang/ModuleLayer;",
                &[],
            )
            .await?
            .expect("boot layer");
        let base_name = thread.intern_string("java.base").await?;
        let base_mod_opt = thread
            .invoke(
                "java.lang.ModuleLayer",
                "findModule(Ljava/lang/String;)Ljava/util/Optional;",
                &[boot_layer, base_name.clone()],
            )
            .await?
            .expect("findModule");
        let base_mod = thread
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[base_mod_opt],
            )
            .await?
            .expect("java.base module");
        let boot_desc = thread
            .invoke(
                "java.lang.Module",
                "getDescriptor()Ljava/lang/module/ModuleDescriptor;",
                &[base_mod],
            )
            .await?
            .expect("boot descriptor");

        // Enforce OpenJDK's mutual-exclusion invariant on version vs rawVersionString.
        let boot_ver = boot_desc.as_object_ref()?.value("version")?;
        let boot_raw_ver = boot_desc.as_object_ref()?.value("rawVersionString")?;
        assert!(boot_ver.is_null() || boot_raw_ver.is_null());
        assert!(!boot_ver.is_null());

        let sys_finder = thread
            .invoke(
                "java.lang.module.ModuleFinder",
                "ofSystem()Ljava/lang/module/ModuleFinder;",
                &[],
            )
            .await?
            .expect("system ModuleFinder");
        let sys_finder_cls = sys_finder.as_object_ref()?.class().name().replace('/', ".");
        let sys_ref_opt = thread
            .invoke(
                &sys_finder_cls,
                "find(Ljava/lang/String;)Ljava/util/Optional;",
                &[sys_finder, base_name],
            )
            .await?
            .expect("system find java.base");
        let sys_ref = thread
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[sys_ref_opt],
            )
            .await?
            .expect("system ModuleReference");
        let sys_desc = thread
            .invoke(
                "java.lang.module.ModuleReference",
                "descriptor()Ljava/lang/module/ModuleDescriptor;",
                &[sys_ref],
            )
            .await?
            .expect("system descriptor");

        let is_equal = thread
            .invoke(
                "java.lang.module.ModuleDescriptor",
                "equals(Ljava/lang/Object;)Z",
                &[boot_desc.clone(), sys_desc.clone()],
            )
            .await?
            .expect("equals")
            .as_bool()?;
        assert!(is_equal);

        let boot_hash = thread
            .invoke(
                "java.lang.module.ModuleDescriptor",
                "hashCode()I",
                &[boot_desc],
            )
            .await?
            .expect("boot hashCode")
            .as_i32()?;
        let sys_hash = thread
            .invoke(
                "java.lang.module.ModuleDescriptor",
                "hashCode()I",
                &[sys_desc],
            )
            .await?
            .expect("system hashCode")
            .as_i32()?;
        assert_eq!(boot_hash, sys_hash);
        Ok(())
    }

    #[tokio::test]
    async fn test_unparseable_versions_and_duplicate_uses() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut ctx = BootstrapCtx::new(&thread).await?;
        let mut custom = ModuleDescriptor::new("com.example.rawver".to_string());
        custom.version = Some("SNAPSHOT".to_string());
        custom.packages.insert("com/example/rawver".to_string());
        custom.uses.push("com/example/Svc".to_string());
        custom.uses.push("com/example/Svc".to_string());
        custom.requires.push(Requires {
            name: "java.base".to_string(),
            flags: RequiresFlags::MANDATED,
            version: Some("25.0.1".to_string()),
        });
        custom.requires.push(Requires {
            name: "com.example.dep".to_string(),
            flags: RequiresFlags::TRANSITIVE,
            version: Some("DEV-BUILD".to_string()),
        });

        let md = create_module_descriptor_direct(&thread, &mut ctx, &custom, false).await?;
        assert!(md.as_object_ref()?.value("version")?.is_null());
        assert_eq!(
            md.as_object_ref()?.value("rawVersionString")?.as_string()?,
            "SNAPSHOT"
        );

        let uses_set = md.as_object_ref()?.value("uses")?;
        let uses_size = thread
            .invoke("java.util.HashSet", "size()I", &[uses_set])
            .await?
            .expect("uses size")
            .as_i32()?;
        assert_eq!(uses_size, 1, "duplicate uses entries must be deduplicated");

        let prehashed = md.as_object_ref()?.value("hash")?.as_i32()?;
        md.as_object_mut()?
            .set_value_unchecked("hash", Value::Int(0))?;
        let recomputed = thread
            .invoke("java.lang.module.ModuleDescriptor", "hashCode()I", &[md])
            .await?
            .expect("recomputed hashCode")
            .as_i32()?;
        assert_eq!(prehashed, recomputed);

        for req in &custom.requires {
            let req_obj = create_requires_direct(&thread, &mut ctx, req).await?;
            let compiled = req_obj.as_object_ref()?.value("compiledVersion")?;
            let raw = req_obj.as_object_ref()?.value("rawCompiledVersion")?;
            assert_ne!(compiled.is_null(), raw.is_null());
            let java_req_hash = thread
                .invoke(
                    "java.lang.module.ModuleDescriptor$Requires",
                    "hashCode()I",
                    &[req_obj],
                )
                .await?
                .expect("Requires.hashCode")
                .as_i32()?;
            assert_eq!(java_req_hash, requires_hash_code(req));
        }

        assert!(ctx.parse_version(&thread, "SNAPSHOT").await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_overlapping_add_exports_and_add_opens_deduplicate_targets() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let mut ctx = BootstrapCtx::new(&thread).await?;
        let module_class = thread.class("java/lang/Module").await?;
        let module_layout = ModuleLayout::new(&ctx.gc, module_class.clone())?;

        let m1 =
            Value::try_from_object_async(gc, Object::new_in_async(gc, module_class.clone()).await?)
                .await?;
        let m2 =
            Value::try_from_object_async(gc, Object::new_in_async(gc, module_class).await?).await?;
        let mut module_map = AHashMap::new();
        module_map.insert("m2".to_string(), (m2.clone(), identity_hash_code(&m2)?));

        let mut desc = ModuleDescriptor::new("m1".to_string());
        desc.exports.push(Exports {
            package: "pkg/a".to_string(),
            targets: Some(vec!["m2".to_string()]),
        });
        desc.opens.push(Opens {
            package: "pkg/b".to_string(),
            targets: Some(vec!["m2".to_string()]),
        });

        let mut extra_exports: AHashMap<String, AHashSet<String>> = AHashMap::new();
        extra_exports
            .entry("pkg/a".to_string())
            .or_default()
            .insert("m2".to_string());
        let mut extra_opens: AHashMap<String, AHashSet<String>> = AHashMap::new();
        extra_opens
            .entry("pkg/b".to_string())
            .or_default()
            .insert("m2".to_string());

        populate_exported_packages(
            &thread,
            &mut ctx,
            &m1,
            &module_layout.exported_packages,
            &desc,
            Some(&extra_exports),
            &module_map,
            None,
            None,
        )
        .await?;
        populate_open_packages(
            &thread,
            &mut ctx,
            &m1,
            &module_layout.open_packages,
            &desc,
            Some(&extra_opens),
            &module_map,
            None,
            None,
        )
        .await?;

        for (field, pkg) in [("exportedPackages", "pkg.a"), ("openPackages", "pkg.b")] {
            let pkg_map = m1.as_object_ref()?.value(field)?;
            let pkg_str = thread.intern_string(pkg).await?;
            let target_set = thread
                .invoke(
                    "java.util.HashMap",
                    "get(Ljava/lang/Object;)Ljava/lang/Object;",
                    &[pkg_map, pkg_str],
                )
                .await?
                .expect("target set");
            let size_before = thread
                .invoke(
                    "java.util.HashSet",
                    "size()I",
                    std::slice::from_ref(&target_set),
                )
                .await?
                .expect("size")
                .as_i32()?;
            assert_eq!(size_before, 1, "{field} for {pkg} must deduplicate targets");
            let removed = thread
                .invoke(
                    "java.util.HashSet",
                    "remove(Ljava/lang/Object;)Z",
                    &[target_set.clone(), m2.clone()],
                )
                .await?
                .expect("remove")
                .as_bool()?;
            assert!(removed);
            let still_contains = thread
                .invoke(
                    "java.util.HashSet",
                    "contains(Ljava/lang/Object;)Z",
                    &[target_set, m2.clone()],
                )
                .await?
                .expect("contains")
                .as_bool()?;
            assert!(!still_contains, "remove({field}) left a duplicate behind");
        }
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "Verifies JDK 17 ModuleDescriptor equals, hashCode, and Requires HashSet membership"
    )]
    async fn test_boot_java17_descriptor_hash_and_requires_membership() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let layer = boot(Arc::clone(&thread), Parameters::default())
            .await?
            .expect("module layer");

        let mod_name = thread.intern_string("java.logging").await?;
        let boot_mod_opt = vm
            .invoke(
                "java.lang.ModuleLayer",
                "findModule(Ljava/lang/String;)Ljava/util/Optional;",
                &[layer, mod_name.clone()],
            )
            .await?
            .expect("optional boot module");
        let boot_mod = vm
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[boot_mod_opt],
            )
            .await?
            .expect("java.logging boot module");
        let boot_desc = vm
            .invoke(
                "java.lang.Module",
                "getDescriptor()Ljava/lang/module/ModuleDescriptor;",
                &[boot_mod],
            )
            .await?
            .expect("boot descriptor");

        let sys_finder = vm
            .invoke(
                "java.lang.module.ModuleFinder",
                "ofSystem()Ljava/lang/module/ModuleFinder;",
                &[] as &[Value],
            )
            .await?
            .expect("system module finder");
        let sys_mref_opt = vm
            .invoke(
                "java.lang.module.ModuleFinder",
                "find(Ljava/lang/String;)Ljava/util/Optional;",
                &[sys_finder, mod_name],
            )
            .await?
            .expect("optional system module ref");
        let sys_mref = vm
            .invoke(
                "java.util.Optional",
                "orElseThrow()Ljava/lang/Object;",
                &[sys_mref_opt],
            )
            .await?
            .expect("system module ref");
        let sys_desc = vm
            .invoke(
                "java.lang.module.ModuleReference",
                "descriptor()Ljava/lang/module/ModuleDescriptor;",
                &[sys_mref],
            )
            .await?
            .expect("system descriptor");

        // On JDK 17 (prior to JDK-8275731), `ModuleDescriptor` and `Requires` use identity
        // `Enum.hashCode()`, so boot and system descriptors must agree on equals() and hashCode().
        let equal = vm
            .invoke(
                "java.lang.module.ModuleDescriptor",
                "equals(Ljava/lang/Object;)Z",
                &[boot_desc.clone(), sys_desc.clone()],
            )
            .await?
            .expect("equals result")
            .as_bool()?;
        assert!(
            equal,
            "JDK 17 boot descriptor for java.logging must equal system finder descriptor"
        );

        let boot_hash = vm
            .invoke(
                "java.lang.module.ModuleDescriptor",
                "hashCode()I",
                std::slice::from_ref(&boot_desc),
            )
            .await?
            .expect("boot hashCode")
            .as_i32()?;
        let sys_hash = vm
            .invoke(
                "java.lang.module.ModuleDescriptor",
                "hashCode()I",
                std::slice::from_ref(&sys_desc),
            )
            .await?
            .expect("sys hashCode")
            .as_i32()?;
        assert_eq!(
            boot_hash, sys_hash,
            "JDK 17 boot descriptor hashCode must match system finder descriptor hashCode"
        );

        // Every element in `bootDesc.requires()` (notably `requires mandated java.base`) must be
        // stored in the exact HashSet bucket matching its JDK 17 `Requires.hashCode()`.
        let requires_set = vm
            .invoke(
                "java.lang.module.ModuleDescriptor",
                "requires()Ljava/util/Set;",
                std::slice::from_ref(&boot_desc),
            )
            .await?
            .expect("requires set");
        let iter = vm
            .invoke(
                "java.util.Set",
                "iterator()Ljava/util/Iterator;",
                std::slice::from_ref(&requires_set),
            )
            .await?
            .expect("requires iterator");
        let mut count = 0usize;
        while vm
            .invoke(
                "java.util.Iterator",
                "hasNext()Z",
                std::slice::from_ref(&iter),
            )
            .await?
            .expect("hasNext")
            .as_bool()?
        {
            let req = vm
                .invoke(
                    "java.util.Iterator",
                    "next()Ljava/lang/Object;",
                    std::slice::from_ref(&iter),
                )
                .await?
                .expect("requires element");
            let contains = vm
                .invoke(
                    "java.util.Set",
                    "contains(Ljava/lang/Object;)Z",
                    &[requires_set.clone(), req],
                )
                .await?
                .expect("contains")
                .as_bool()?;
            assert!(
                contains,
                "JDK 17 bootDesc.requires().contains(req) must be true for every element"
            );
            count += 1;
        }
        assert!(count >= 1, "java.logging must require at least java.base");
        Ok(())
    }

    #[test]
    fn test_hash_and_helper_edge_cases() {
        // push_unique_module with null targets
        let mut targets = vec![(0, Value::Object(None))];
        push_unique_module(&mut targets, 0, &Value::Object(None));
        assert_eq!(targets.len(), 1);
        push_unique_module(&mut targets, 0, &Value::Int(1));
        assert_eq!(targets.len(), 2);

        // is_illegal_argument_exception non-throwable & null-throwable cases
        assert!(is_illegal_argument_exception(
            &ristretto_types::Error::JavaError(
                ristretto_types::JavaError::IllegalArgumentException("bad".to_string())
            )
        ));
        assert!(!is_illegal_argument_exception(
            &ristretto_types::Error::InternalError("other".to_string())
        ));
        assert!(!is_illegal_argument_exception(
            &ristretto_types::Error::Throwable(Value::Object(None))
        ));

        // string_set_hash_code duplicate handling
        let dup_strings = vec!["a".to_string(), "a".to_string(), "b".to_string()];
        assert_eq!(
            string_set_hash_code(&dup_strings),
            string_hash_code("a").wrapping_add(string_hash_code("b"))
        );

        // requires_modifiers_hash_code with STATIC_PHASE and SYNTHETIC
        let all_flags = RequiresFlags::TRANSITIVE
            | RequiresFlags::STATIC_PHASE
            | RequiresFlags::SYNTHETIC
            | RequiresFlags::MANDATED;
        let expected_mod_hash = string_hash_code("TRANSITIVE")
            .wrapping_add(string_hash_code("STATIC"))
            .wrapping_add(string_hash_code("SYNTHETIC"))
            .wrapping_add(string_hash_code("MANDATED"));
        assert_eq!(requires_modifiers_hash_code(all_flags), expected_mod_hash);

        // java_descriptor_hash_code with None + identity_hash_code on null
        let desc = ModuleDescriptor::new("demo.mod".to_string());
        assert_eq!(
            java_descriptor_hash_code(&desc, None),
            module_descriptor_hash_code(&desc, true)
        );
        assert!(identity_hash_code(&Value::Object(None)).is_err());
        assert!(is_default_native_access_system_module("java.base", 21));
        assert!(is_default_native_access_system_module("jdk.jfr", 25));
    }

    #[tokio::test]
    async fn test_empty_layer_field_errors_and_ctx_edges() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = Arc::clone(vm.garbage_collector());

        // find_field_loc error & write_value_field error on null
        let obj_cls = thread.class("java/lang/Object").await?;
        assert!(find_field_loc(&gc, &obj_cls, "__no_such_field__").is_err());
        let str_cls = thread.class("java/lang/String").await?;
        let val_loc = find_field_loc(&gc, &str_cls, "value")?;
        assert!(write_value_field(&Value::Object(None), &val_loc, Value::Object(None)).is_err());

        // create_empty_layer
        let empty_layer = create_empty_layer(&thread).await?;
        assert!(empty_layer.is_some());

        // is_illegal_argument_exception on Java Throwable (RuntimeException vs IAE)
        let rt_ex = thread.object("java/lang/RuntimeException", "", &[]).await?;
        assert!(!is_illegal_argument_exception(
            &ristretto_types::Error::Throwable(rt_ex)
        ));
        let iae = thread
            .object("java/lang/IllegalArgumentException", "", &[])
            .await?;
        assert!(is_illegal_argument_exception(
            &ristretto_types::Error::Throwable(iae)
        ));

        // value_hash_code on Object (identity) and String (overridden)
        let plain = thread.object("java/lang/Object", "", &[]).await?;
        let _ = value_hash_code(&thread, &plain).await?;
        let hello = thread.intern_string("hello").await?;
        assert_eq!(
            value_hash_code(&thread, &hello).await?,
            string_hash_code("hello")
        );

        // find_path_module_reference on missing path returns Ok(None)
        assert_eq!(
            find_path_module_reference(&thread, "/nonexistent/path/to/mod", "no.mod").await?,
            None
        );

        // BootstrapCtx: non-ASCII cached_string, empty CHM, fast-path guard, open/automatic/static/synthetic descriptor
        let mut ctx = BootstrapCtx::new(&thread).await?;
        assert!(
            try_init_system_mref_fast_path(&thread, &mut ctx, &obj_cls)
                .await
                .is_none()
        );
        let non_ascii = ctx.cached_string(&thread, "héllo").await?;
        assert_eq!(non_ascii.as_string()?, "héllo");
        let empty_chm = build_concurrent_hash_map(&thread, &mut ctx, Vec::new()).await?;
        assert!(!empty_chm.is_null());

        let mut desc = ModuleDescriptor::new("demo.open".to_string());
        desc.flags |= ristretto_classloader::module::ModuleFlags::OPEN;
        desc.version = Some("!!!bad-ver!!!".to_string());
        desc.main_class = Some("demo/Main".to_string());
        desc.requires.push(Requires {
            name: "java.base".to_string(),
            flags: RequiresFlags::STATIC_PHASE
                | RequiresFlags::SYNTHETIC
                | RequiresFlags::TRANSITIVE,
            version: Some("!!!bad-ver!!!".to_string()),
        });
        let md_val = create_module_descriptor_direct(&thread, &mut ctx, &desc, true).await?;
        // Reset hash to 0 to exercise java_descriptor_hash_code fallback with Some(md_val).
        let _ = md_val.as_object_mut()?.set_value("hash", Value::Int(0));
        let _ = java_descriptor_hash_code(&desc, Some(&md_val));
        Ok(())
    }

    #[tokio::test]
    async fn test_update_class_modules_without_slot_and_native_access_named() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let jb_mod = thread
            .invoke(
                "java.lang.Class",
                "getModule()Ljava/lang/Module;",
                &[ristretto_types::JavaObject::to_object(
                    &thread.class("java/lang/String").await?,
                    &thread,
                )
                .await?],
            )
            .await?
            .expect("java.base module");
        let mut partial_map = AHashMap::new();
        partial_map.insert("java.base".to_string(), (jb_mod, 1));

        // Passing class_module_slot = None exercises fallback value("module") & set_value_unchecked.
        update_loaded_class_modules(&thread, &partial_map, None).await;
        update_primitive_class_modules(&thread, &partial_map, None).await;

        // Boot a VM with named-module native access property to cover enable-native-access branch.
        let cargo_manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let classes_path = cargo_manifest.join("..").join("classes");
        let gc = GarbageCollector::with_config(
            ristretto_gc::ConfigurationBuilder::new().threads(1).build(),
        );
        let config = ristretto_vm::ConfigurationBuilder::new()
            .class_path(ristretto_classloader::ClassPath::from(&[classes_path]))
            .java_version(ristretto_classloader::JAVA_25_VERSION)
            .add_system_property("jdk.module.enable.native.access.0", "java.base,ALL-UNNAMED")
            .verify_mode(ristretto_classfile::VerifyMode::None)
            .garbage_collector(gc)
            .batch_compilation(false)
            .build()?;
        let vm2 = ristretto_vm::VM::new(config).await?;
        assert!(vm2.java_major_version() >= 25);
        Ok(())
    }

    #[tokio::test]
    async fn test_populate_exports_opens_with_extras_and_java11_boot() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await?;
        let gc = Arc::clone(vm.garbage_collector());
        let mut ctx = BootstrapCtx::new(&thread).await?;
        let mod_cls = thread.class("java/lang/Module").await?;
        let exp_loc = find_field_loc(&gc, &mod_cls, "exportedPackages")?;
        let open_loc = find_field_loc(&gc, &mod_cls, "openPackages")?;
        let mod_obj = Value::Object(Some(
            InstanceAlloc::for_class(&gc, &mod_cls)?.alloc(&gc).await?,
        ));
        let everyone = (mod_obj.clone(), 1);
        let all_unnamed = (mod_obj.clone(), 2);
        let mut module_map = AHashMap::new();
        module_map.insert("java.base".to_string(), (mod_obj.clone(), 3));

        let mut desc = ModuleDescriptor::new("demo.mod".to_string());
        desc.exports.push(Exports {
            package: "p/a".to_string(),
            targets: None,
        });
        desc.exports.push(Exports {
            package: "p/b".to_string(),
            targets: Some(vec!["java.base".to_string(), "missing.mod".to_string()]),
        });
        desc.opens.push(Opens {
            package: "p/c".to_string(),
            targets: None,
        });
        desc.opens.push(Opens {
            package: "p/d".to_string(),
            targets: Some(vec!["java.base".to_string(), "missing.mod".to_string()]),
        });
        let mut extras = AHashMap::new();
        let mut tset = AHashSet::new();
        tset.insert("ALL-UNNAMED".to_string());
        tset.insert("java.base".to_string());
        tset.insert("missing.mod".to_string());
        extras.insert("p/extra".to_string(), tset);

        populate_exported_packages(
            &thread,
            &mut ctx,
            &mod_obj,
            &exp_loc,
            &desc,
            Some(&extras),
            &module_map,
            Some(&everyone),
            Some(&all_unnamed),
        )
        .await?;
        populate_open_packages(
            &thread,
            &mut ctx,
            &mod_obj,
            &open_loc,
            &desc,
            Some(&extras),
            &module_map,
            Some(&everyone),
            Some(&all_unnamed),
        )
        .await?;

        // Boot JDK 11 VM to exercise apply_jdk11_illegal_access path.
        let (_vm11, thread11) = crate::test::java11_thread().await?;
        let layer11 = boot(thread11, Parameters::default()).await?;
        assert!(layer11.is_some());
        Ok(())
    }
}
