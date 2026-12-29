//! Shared implementation for `sun.management.DiagnosticCommandImpl` (JDK 8) and
//! `com.sun.management.internal.DiagnosticCommandImpl` (JDK 11–25).

use crate::java::lang::thread::is_java_thread_alive;
use crate::management::state::{ManagementState, VmFlagValue};
use ristretto_classfile::JAVA_25;
use ristretto_classloader::{Reference, Value};
use ristretto_types::JavaError::{IllegalArgumentException, NullPointerException};
use ristretto_types::{Frame, JavaObject, Parameters, Result, Thread, VM};
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::Ordering;

struct ArgSpec {
    name: &'static str,
    description: &'static str,
    arg_type: &'static str,
    default_value: Option<&'static str>,
    mandatory: bool,
    option: bool,
    multiple: bool,
    position: i32,
}

struct CmdSpec {
    name: &'static str,
    description: &'static str,
    impact: &'static str,
    permission_class: Option<&'static str>,
    permission_name: Option<&'static str>,
    arguments: &'static [ArgSpec],
}

const HELP_ARGS: &[ArgSpec] = &[
    ArgSpec {
        name: "-all",
        description: "Show help for all commands",
        arg_type: "BOOLEAN",
        default_value: Some("false"),
        mandatory: false,
        option: true,
        multiple: false,
        position: -1,
    },
    ArgSpec {
        name: "command",
        description: "The name of the command for which we want help",
        arg_type: "STRING",
        default_value: None,
        mandatory: false,
        option: false,
        multiple: false,
        position: 0,
    },
];

const UPTIME_ARGS: &[ArgSpec] = &[ArgSpec {
    name: "-date",
    description: "Add a prefix with current date",
    arg_type: "BOOLEAN",
    default_value: Some("false"),
    mandatory: false,
    option: true,
    multiple: false,
    position: -1,
}];

const FLAGS_ARGS: &[ArgSpec] = &[ArgSpec {
    name: "-all",
    description: "Print all flags supported by the VM",
    arg_type: "BOOLEAN",
    default_value: Some("false"),
    mandatory: false,
    option: true,
    multiple: false,
    position: -1,
}];

const COMMANDS: &[CmdSpec] = &[
    CmdSpec {
        name: "help",
        description: "For more information about a specific command use 'help <command>'.",
        impact: "No impact",
        permission_class: None,
        permission_name: None,
        arguments: HELP_ARGS,
    },
    CmdSpec {
        name: "VM.version",
        description: "Print JVM version information.",
        impact: "No impact",
        permission_class: Some("java.util.PropertyPermission"),
        permission_name: Some("java.vm.version"),
        arguments: &[],
    },
    CmdSpec {
        name: "VM.uptime",
        description: "Print VM uptime.",
        impact: "No impact",
        permission_class: None,
        permission_name: None,
        arguments: UPTIME_ARGS,
    },
    CmdSpec {
        name: "VM.flags",
        description: "Print VM flag options and their current values.",
        impact: "No impact",
        permission_class: Some("java.lang.management.ManagementPermission"),
        permission_name: Some("monitor"),
        arguments: FLAGS_ARGS,
    },
    CmdSpec {
        name: "VM.system_properties",
        description: "Print system properties.",
        impact: "No impact",
        permission_class: Some("java.util.PropertyPermission"),
        permission_name: Some("*"),
        arguments: &[],
    },
    CmdSpec {
        name: "VM.command_line",
        description: "Print the command line used to start this VM instance.",
        impact: "No impact",
        permission_class: Some("java.lang.management.ManagementPermission"),
        permission_name: Some("monitor"),
        arguments: &[],
    },
    CmdSpec {
        name: "GC.run",
        description: "Call java.lang.System.gc().",
        impact: "Medium: Depends on Java heap size and content.",
        permission_class: None,
        permission_name: None,
        arguments: &[],
    },
    CmdSpec {
        name: "GC.heap_info",
        description: "Provide generic Java heap information.",
        impact: "Medium",
        permission_class: Some("java.lang.management.ManagementPermission"),
        permission_name: Some("monitor"),
        arguments: &[],
    },
    CmdSpec {
        name: "Thread.print",
        description: "Print all threads with stacktraces.",
        impact: "Medium: Depends on the number of threads.",
        permission_class: Some("java.lang.management.ManagementPermission"),
        permission_name: Some("monitor"),
        arguments: &[],
    },
];

fn find_command(name: &str) -> Option<&'static CmdSpec> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// Returns `String[]` of supported diagnostic command names.
pub(crate) async fn get_diagnostic_commands<T: Thread + 'static>(
    thread: &Arc<T>,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let mut elements = Vec::with_capacity(COMMANDS.len());
    for cmd in COMMANDS {
        elements.push(cmd.name.to_object(thread.as_ref()).await?);
    }
    let array_class = thread.class("[Ljava/lang/String;").await?;
    let reference = Reference::try_from((array_class, elements))?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

/// Returns `DiagnosticCommandInfo[]` for the requested command names.
#[expect(
    clippy::too_many_lines,
    reason = "handles both JDK 8-21 8-arg and JDK 25 5-arg DiagnosticCommandInfo constructors"
)]
pub(crate) async fn get_diagnostic_command_info<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
    package_prefix: &str,
) -> Result<Option<Value>> {
    let commands_ref = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // instance receiver `this`
    let Some(commands_obj) = commands_ref else {
        return Err(NullPointerException(Some("commands array is null".to_string())).into());
    };
    let names: Vec<Value> = {
        let (_cls, elems) = commands_obj.as_class_vec_ref()?;
        elems.clone()
    };

    let vm = thread.vm()?;
    let is_jdk25 = vm.java_class_file_version() >= &JAVA_25;
    let info_class = format!("{package_prefix}/DiagnosticCommandInfo");
    let arg_class = format!("{package_prefix}/DiagnosticCommandArgumentInfo");
    let array_sig = format!("[L{info_class};");

    let mut infos = Vec::with_capacity(names.len());
    for name_val in names {
        if name_val.is_null() {
            return Err(
                IllegalArgumentException("Diagnostic command name is null".to_string()).into(),
            );
        }
        let cmd_name = name_val.as_string()?;
        let Some(spec) = find_command(&cmd_name) else {
            return Err(IllegalArgumentException(format!(
                "Unknown diagnostic command: {cmd_name}"
            ))
            .into());
        };

        let args_list = thread
            .object("java/util/ArrayList", "", &[] as &[Value])
            .await?;
        for arg in spec.arguments {
            let a_name = arg.name.to_object(thread.as_ref()).await?;
            let a_desc = arg.description.to_object(thread.as_ref()).await?;
            let a_type = arg.arg_type.to_object(thread.as_ref()).await?;
            let a_default = match arg.default_value {
                Some(d) => d.to_object(thread.as_ref()).await?,
                None => Value::Object(None),
            };
            let arg_obj = thread
                .object(
                    &arg_class,
                    "Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ZZZI",
                    &[
                        a_name,
                        a_desc,
                        a_type,
                        a_default,
                        Value::from(arg.mandatory),
                        Value::from(arg.option),
                        Value::from(arg.multiple),
                        Value::Int(arg.position),
                    ],
                )
                .await?;
            let _ = thread
                .invoke(
                    "java/util/ArrayList",
                    "add(Ljava/lang/Object;)Z",
                    &[args_list.clone(), arg_obj],
                )
                .await?;
        }

        let j_name = spec.name.to_object(thread.as_ref()).await?;
        let j_desc = spec.description.to_object(thread.as_ref()).await?;
        let j_impact = spec.impact.to_object(thread.as_ref()).await?;

        let info_obj = if is_jdk25 {
            // JDK 25 (JEP 486): 5-arg constructor without permission fields.
            thread
                .object(
                    &info_class,
                    "Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ZLjava/util/List;",
                    &[j_name, j_desc, j_impact, Value::from(true), args_list],
                )
                .await?
        } else {
            let j_perm_class = match spec.permission_class {
                Some(p) => p.to_object(thread.as_ref()).await?,
                None => Value::Object(None),
            };
            let j_perm_name = match spec.permission_name {
                Some(p) => p.to_object(thread.as_ref()).await?,
                None => Value::Object(None),
            };
            let j_perm_action = if spec.permission_class == Some("java.util.PropertyPermission") {
                "read".to_object(thread.as_ref()).await?
            } else {
                Value::Object(None)
            };
            thread
                .object(
                    &info_class,
                    "Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ZLjava/util/List;",
                    &[
                        j_name,
                        j_desc,
                        j_impact,
                        j_perm_class,
                        j_perm_name,
                        j_perm_action,
                        Value::from(true),
                        args_list,
                    ],
                )
                .await?
        };
        infos.push(info_obj);
    }

    let array_class = thread.class(&array_sig).await?;
    let reference = Reference::try_from((array_class, infos))?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

fn format_help_for(spec: &CmdSpec) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", spec.name);
    let _ = writeln!(out, "{}", spec.description);
    let _ = writeln!(out, "\nImpact: {}", spec.impact);
    let _ = writeln!(out, "\nSyntax : {}", spec.name);
    if !spec.arguments.is_empty() {
        let _ = writeln!(out, "\nOptions:");
        for arg in spec.arguments {
            let _ = writeln!(
                out,
                "\t{} : ({}) {}",
                arg.name, arg.arg_type, arg.description
            );
        }
    }
    out
}

/// Executes a diagnostic command string and returns its output text.
#[expect(
    clippy::too_many_lines,
    reason = "dispatches all built-in JVM diagnostic commands in one match"
)]
pub(crate) async fn execute_command_string<T: Thread + 'static>(
    thread: &Arc<T>,
    raw: &str,
) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IllegalArgumentException("Empty diagnostic command".to_string()).into());
    }
    let mut parts = trimmed.split_whitespace();
    let cmd_name = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    let vm = thread.vm()?;

    let output = match cmd_name {
        "help" => {
            if let Some(&target) = rest.iter().find(|arg| !arg.starts_with('-')) {
                let Some(spec) = find_command(target) else {
                    return Err(IllegalArgumentException(format!(
                        "Help unavailable: '{target}': No such command"
                    ))
                    .into());
                };
                format_help_for(spec)
            } else {
                let mut out = String::from("The following commands are available:\n");
                for spec in COMMANDS {
                    let _ = writeln!(out, "{}", spec.name);
                }
                out.push_str(
                    "\nFor more information about a specific command use 'help <command>'.\n",
                );
                out
            }
        }
        "VM.version" => {
            format!(
                "Ristretto JVM {} (Java {})\n",
                env!("CARGO_PKG_VERSION"),
                vm.java_version()
            )
        }
        "VM.uptime" => {
            let ms = vm.metrics().uptime_ms().max(0);
            let secs = ms / 1000;
            let rem = ms % 1000;
            format!("{secs}.{rem:03} s\n")
        }
        "VM.flags" => {
            let state = ManagementState::for_vm(vm.as_ref())?;
            let table = state.flags.read();
            let mut out = String::new();
            for entry in table.values() {
                match &entry.value {
                    VmFlagValue::Bool(true) => {
                        let _ = write!(out, "-XX:+{} ", entry.name);
                    }
                    VmFlagValue::Bool(false) => {
                        let _ = write!(out, "-XX:-{} ", entry.name);
                    }
                    VmFlagValue::Long(v) => {
                        let _ = write!(out, "-XX:{}={v} ", entry.name);
                    }
                    VmFlagValue::Double(v) => {
                        let _ = write!(out, "-XX:{}={v} ", entry.name);
                    }
                    VmFlagValue::String(v) => {
                        let _ = write!(out, "-XX:{}={v} ", entry.name);
                    }
                }
            }
            out.push('\n');
            out
        }
        "VM.system_properties" => {
            let serialized = crate::properties::serialized(thread, false).await?;
            serialized
                .as_bytes()?
                .iter()
                .copied()
                .map(char::from)
                .collect()
        }
        "VM.command_line" => {
            let args = vm.runtime_arguments().join(" ");
            format!("VM Arguments:\njvm_args: {args}\n")
        }
        "GC.run" => {
            vm.garbage_collector().collect_full()?;
            String::new()
        }
        "GC.heap_info" => {
            let stats = vm.garbage_collector().statistics()?;
            format!(
                "Ristretto Heap: used={}K committed={}K max={}K collections={} time={}ms\n",
                stats.bytes_live / 1024,
                stats.committed_heap_bytes / 1024,
                if stats.max_heap_bytes == usize::MAX {
                    0
                } else {
                    stats.max_heap_bytes / 1024
                },
                stats.collections_completed,
                stats.total_collection_time.as_millis()
            )
        }
        "Thread.print" => {
            let mut out = String::from("Full thread dump Ristretto JVM:\n\n");
            let handles = vm.thread_handles().read().await;
            let threads: Vec<_> = handles.values().map(|h| h.thread.clone()).collect();
            drop(handles);
            for t in threads {
                let java_thread = t.carrier_object().await;
                if !java_thread.is_null() && !is_java_thread_alive(&java_thread) {
                    continue;
                }
                let name = t.name().await;
                let _ = writeln!(out, "\"{name}\" #{}", t.id());
                if let Ok(frames) = t.frames().await {
                    for frame in frames.iter().rev() {
                        let class_name = frame.class().name().replace('/', ".");
                        let method_name = frame.method().name();
                        let _ = writeln!(out, "\tat {class_name}.{method_name}");
                    }
                }
                out.push('\n');
            }
            out
        }
        _ => {
            return Err(IllegalArgumentException(format!(
                "Unknown diagnostic command '{cmd_name}'"
            ))
            .into());
        }
    };

    Ok(output)
}

/// Executes a diagnostic command string and returns its output as a Java `String`.
pub(crate) async fn execute_diagnostic_command<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cmd_ref = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // instance receiver `this`
    let Some(cmd_obj) = cmd_ref else {
        return Err(NullPointerException(Some("command is null".to_string())).into());
    };
    let raw = cmd_obj.as_object_view()?.as_string()?;
    let output = execute_command_string(thread, &raw).await?;
    Ok(Some(output.to_object(thread.as_ref()).await?))
}

/// Enables or disables diagnostic command JMX notifications.
pub(crate) fn set_notification_enabled<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enabled = parameters.pop_bool()?;
    let _ = parameters.pop_reference(); // instance receiver `this`
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    state
        .dcmd_notifications_enabled
        .store(enabled, Ordering::Relaxed);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management::state::{VmFlagEntry, VmFlagOrigin};
    use ristretto_classfile::VerifyMode;
    use ristretto_classloader::{ClassPath, DEFAULT_JAVA_VERSION};
    use ristretto_gc::GarbageCollector;
    use ristretto_vm::{ConfigurationBuilder, Thread as VmThread, VM as RistrettoVm};
    use std::path::PathBuf;

    #[tokio::test]
    async fn test_get_diagnostic_commands_and_info_errors() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let cmds = get_diagnostic_commands(&thread).await?;
        assert!(cmds.is_some());

        // Null commands array -> NullPointerException
        let err = get_diagnostic_command_info(
            &thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            "com/sun/management/internal",
        )
        .await;
        assert!(err.is_err());

        // Array with null entry -> IllegalArgumentException
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let arr_with_null = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((str_arr_cls.clone(), vec![Value::Object(None)]))?,
        )
        .await?;
        let err = get_diagnostic_command_info(
            &thread,
            Parameters::new(vec![Value::Object(None), arr_with_null]),
            "com/sun/management/internal",
        )
        .await;
        assert!(err.is_err());

        // Array with unknown command -> IllegalArgumentException
        let bogus = "No.SuchCommand".to_object(thread.as_ref()).await?;
        let arr_bogus = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((str_arr_cls.clone(), vec![bogus]))?,
        )
        .await?;
        let err = get_diagnostic_command_info(
            &thread,
            Parameters::new(vec![Value::Object(None), arr_bogus]),
            "com/sun/management/internal",
        )
        .await;
        assert!(err.is_err());

        // Valid commands covering None, PropertyPermission, ManagementPermission, and args with/without default
        let mut names = Vec::new();
        for name in ["help", "VM.version", "VM.flags", "VM.uptime"] {
            names.push(name.to_object(thread.as_ref()).await?);
        }
        let arr_valid = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((str_arr_cls, names))?,
        )
        .await?;
        let infos = get_diagnostic_command_info(
            &thread,
            Parameters::new(vec![Value::Object(None), arr_valid]),
            "com/sun/management/internal",
        )
        .await?;
        assert!(infos.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_diagnostic_command_info_java25() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let help = "help".to_object(thread.as_ref()).await?;
        let arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((str_arr_cls, vec![help]))?,
        )
        .await?;
        let infos = get_diagnostic_command_info(
            &thread,
            Parameters::new(vec![Value::Object(None), arr]),
            "com/sun/management/internal",
        )
        .await?;
        assert!(infos.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_execute_all_commands_and_errors() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let state = ManagementState::for_vm(vm.as_ref())?;
        {
            let mut flags = state.flags.write();
            flags.insert(
                "TestTrueFlag".to_string(),
                VmFlagEntry {
                    name: "TestTrueFlag".to_string(),
                    value: VmFlagValue::Bool(true),
                    writeable: true,
                    external: true,
                    origin: VmFlagOrigin::Management,
                },
            );
            flags.insert(
                "TestDoubleFlag".to_string(),
                VmFlagEntry {
                    name: "TestDoubleFlag".to_string(),
                    value: VmFlagValue::Double(1.5),
                    writeable: true,
                    external: true,
                    origin: VmFlagOrigin::Management,
                },
            );
        }

        assert!(execute_command_string(&thread, "   ").await.is_err());
        assert!(
            execute_command_string(&thread, "help nonexistent")
                .await
                .is_err()
        );
        assert!(
            execute_command_string(&thread, "Unknown.command")
                .await
                .is_err()
        );

        let help_all = execute_command_string(&thread, "help -all").await?;
        assert!(help_all.contains("VM.version"));
        let help_help = execute_command_string(&thread, "help help").await?;
        assert!(help_help.contains("Options:"));
        let help_ver = execute_command_string(&thread, "help VM.version").await?;
        assert!(help_ver.contains("VM.version"));

        assert!(
            execute_command_string(&thread, "VM.version")
                .await?
                .contains("Ristretto")
        );
        assert!(
            execute_command_string(&thread, "VM.uptime")
                .await?
                .contains(" s")
        );
        let flags_out = execute_command_string(&thread, "VM.flags").await?;
        assert!(flags_out.contains("-XX:+TestTrueFlag"));
        assert!(flags_out.contains("-XX:TestDoubleFlag=1.5"));
        let props_out = execute_command_string(&thread, "VM.system_properties").await?;
        assert_ne!(props_out, "");
        assert!(
            execute_command_string(&thread, "VM.command_line")
                .await?
                .contains("jvm_args:")
        );
        assert_eq!(execute_command_string(&thread, "GC.run").await?, "");
        assert!(
            execute_command_string(&thread, "GC.heap_info")
                .await?
                .contains("Ristretto Heap:")
        );
        assert!(
            execute_command_string(&thread, "Thread.print")
                .await?
                .contains("Full thread dump")
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_execute_diagnostic_command_and_bounded_heap_info() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // Null command -> NullPointerException
        assert!(
            execute_diagnostic_command(
                &thread,
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        let cmd = "VM.version".to_object(thread.as_ref()).await?;
        let out =
            execute_diagnostic_command(&thread, Parameters::new(vec![Value::Object(None), cmd]))
                .await?;
        assert!(out.is_some());

        let _ = set_notification_enabled(
            &thread,
            Parameters::new(vec![Value::Object(None), Value::from(true)]),
        )?;

        // Bounded heap exercises finite `stats.max_heap_bytes` in `GC.heap_info`
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let class_path = ClassPath::from(&[cargo_manifest.join("..").join("classes")]);
        let gc = GarbageCollector::with_config(
            ristretto_gc::ConfigurationBuilder::new()
                .threads(1)
                .max_heap_bytes(32 * 1024 * 1024)
                .build(),
        );
        let config = ConfigurationBuilder::new()
            .class_path(class_path)
            .java_version(DEFAULT_JAVA_VERSION)
            .add_system_property("java.awt.headless", "true")
            .verify_mode(VerifyMode::None)
            .garbage_collector(gc)
            .batch_compilation(false)
            .build()?;
        let bvm = RistrettoVm::new(config).await?;
        let bthread = if let Some(handle) = VM::thread_handles(bvm.as_ref()).get(&1).await {
            handle.thread.clone()
        } else {
            let weak_vm = Arc::downgrade(&bvm);
            VmThread::new(&weak_vm, 3)
        };
        let info = execute_command_string(&bthread, "GC.heap_info").await?;
        assert!(info.contains("max=32768K"));
        Ok(())
    }
}
