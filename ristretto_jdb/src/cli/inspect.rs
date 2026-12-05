//! Thread, stack, variable, expression, class, source, lock, and heap inspection commands for
//! `InteractiveShell`.

use super::InteractiveShell;
use super::parse::{parse_id_token, split_first_word};
use crate::client::JdwpClient;
use crate::error::{Error, Result};
use crate::protocol::{
    TaggedValue, class_name_to_signature, parse_method_signature, signature_to_type_name,
};
use crate::session::is_thread_suspended;
use std::io::Write;

impl InteractiveShell {
    pub(super) fn cmd_threads<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let filter_group = rest.trim();
        let top_groups = if filter_group.is_empty() {
            if let Some(gid) = session.current_thread_group() {
                vec![gid]
            } else {
                session.client().vm_top_level_thread_groups()?
            }
        } else {
            let all = collect_all_thread_groups(session.client())?;
            all.into_iter()
                .filter(|&gid| {
                    session
                        .client()
                        .thread_group_name(gid)
                        .is_ok_and(|n| n == filter_group)
                })
                .collect()
        };
        for gid in top_groups {
            print_thread_group_recursive(session.client(), gid, stdout)?;
        }
        Ok(())
    }

    pub(super) fn cmd_thread<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let tid = parse_id_token(rest.trim())?;
        let session = self.require_session_mut()?;
        let all = session.client().vm_all_threads()?;
        if !all.contains(&tid) {
            return Err(Error::NotFound(format!("Thread 0x{tid:x} not found")));
        }
        session.set_current_thread(tid);
        let name = session
            .client()
            .thread_name(tid)
            .unwrap_or_else(|_| format!("0x{tid:x}"));
        let _ = writeln!(stdout, "Current thread set to \"{name}\" (0x{tid:x})");
        Ok(())
    }

    pub(super) fn cmd_threadgroups<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let groups = collect_all_thread_groups(session.client())?;
        for (idx, gid) in groups.into_iter().enumerate() {
            let name = session
                .client()
                .thread_group_name(gid)
                .unwrap_or_else(|_| format!("0x{gid:x}"));
            let _ = writeln!(
                stdout,
                "{}. (java.lang.ThreadGroup)0x{gid:x} {name}",
                idx + 1
            );
        }
        Ok(())
    }

    pub(super) fn cmd_threadgroup<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let name = rest.trim();
        let session = self.require_session_mut()?;
        if name.is_empty() {
            session.set_current_thread_group(None);
            let _ = writeln!(stdout, "Current threadgroup reset to top-level.");
            return Ok(());
        }
        let groups = collect_all_thread_groups(session.client())?;
        for gid in groups {
            if session
                .client()
                .thread_group_name(gid)
                .is_ok_and(|n| n == name)
            {
                session.set_current_thread_group(Some(gid));
                let _ = writeln!(stdout, "Current threadgroup set to {name}");
                return Ok(());
            }
        }
        Err(Error::NotFound(format!("ThreadGroup '{name}' not found")))
    }

    pub(super) fn cmd_where<W1: Write>(
        &mut self,
        rest: &str,
        include_bci: bool,
        stdout: &mut W1,
    ) -> Result<()> {
        let target = rest.trim();
        let session = self.require_session_mut()?;
        if target == "all" {
            let threads = session.client().vm_all_threads()?;
            for tid in threads {
                let tname = session
                    .client()
                    .thread_name(tid)
                    .unwrap_or_else(|_| format!("0x{tid:x}"));
                let _ = writeln!(stdout, "{tname}:");
                if let Ok(frames) = session.client().thread_frames(tid, 0, -1) {
                    for (idx, frame) in frames.iter().enumerate() {
                        let line = session.format_stack_frame(idx, frame.location, include_bci);
                        let _ = writeln!(stdout, "{line}");
                    }
                }
            }
            return Ok(());
        }
        let tid = if target.is_empty() {
            session.require_current_thread()?
        } else {
            parse_id_token(target)?
        };
        let frames = session.client().thread_frames(tid, 0, -1)?;
        for (idx, frame) in frames.iter().enumerate() {
            let line = session.format_stack_frame(idx, frame.location, include_bci);
            let _ = writeln!(stdout, "{line}");
        }
        Ok(())
    }

    pub(super) fn cmd_up_down<W1: Write>(
        &mut self,
        rest: &str,
        up: bool,
        stdout: &mut W1,
    ) -> Result<()> {
        let count = if rest.trim().is_empty() {
            1
        } else {
            rest.trim()
                .parse::<usize>()
                .map_err(|_| Error::InvalidCommand(format!("invalid frame count '{rest}'")))?
        };
        let session = self.require_session_mut()?;
        let new_idx = if up {
            session.frame_up(count)?
        } else {
            session.frame_down(count)?
        };
        if let Ok((_, frame)) = session.current_frame() {
            let formatted = session.format_stack_frame(new_idx, frame.location, false);
            let _ = writeln!(stdout, "{formatted}");
        }
        Ok(())
    }

    pub(super) fn cmd_locals<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let locals = session.locals()?;
        let mut args_printed = false;
        let mut vars_printed = false;
        for local in &locals {
            if local.is_arg {
                if !args_printed {
                    let _ = writeln!(stdout, "Method arguments:");
                    args_printed = true;
                }
                let val_str = session.format_value(&local.value);
                let _ = writeln!(stdout, "{} = {val_str}", local.name);
            }
        }
        for local in &locals {
            if !local.is_arg {
                if !vars_printed {
                    let _ = writeln!(stdout, "Local variables:");
                    vars_printed = true;
                }
                let val_str = session.format_value(&local.value);
                let _ = writeln!(stdout, "{} = {val_str}", local.name);
            }
        }
        if !args_printed && !vars_printed {
            let _ = writeln!(stdout, "No local variables");
        }
        Ok(())
    }

    pub(super) fn cmd_threadlocks<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let tid = if rest.trim().is_empty() {
            session.require_current_thread()?
        } else {
            parse_id_token(rest.trim())?
        };
        let tname = session
            .client()
            .thread_name(tid)
            .unwrap_or_else(|_| format!("0x{tid:x}"));
        let _ = writeln!(stdout, "Monitor information for thread {tname}:");
        let owned = session.client().thread_owned_monitors(tid)?;
        if owned.is_empty() {
            let _ = writeln!(stdout, "  Owned monitor: None");
        } else {
            for mon in owned {
                let val_str = session.format_value(&TaggedValue::Object(mon.object_id));
                let _ = writeln!(stdout, "  Owned monitor: {val_str}");
            }
        }
        let contended = session.client().thread_current_contended_monitor(tid)?;
        if contended.is_null() {
            let _ = writeln!(stdout, "  Not waiting for a monitor");
        } else {
            let val_str = session.format_value(&TaggedValue::Object(contended.object_id));
            let _ = writeln!(stdout, "  Waiting for monitor: {val_str}");
        }
        Ok(())
    }

    pub(super) fn cmd_lock<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let expr = rest.trim();
        if expr.is_empty() {
            return Err(Error::InvalidCommand("Usage: lock <expr>".to_string()));
        }
        let session = self.require_session_mut()?;
        let val = session.eval(expr)?;
        let oid = val.as_object_id().filter(|&id| id != 0).ok_or_else(|| {
            Error::Evaluation("lock target must be a non-null object".to_string())
        })?;
        let info = session.client().object_monitor_info(oid)?;
        let obj_str = session.format_value(&val);
        let _ = writeln!(stdout, "Monitor information for {obj_str}:");
        if info.owner == 0 {
            let _ = writeln!(stdout, "  Not owned");
        } else {
            let owner_name = session
                .client()
                .thread_name(info.owner)
                .unwrap_or_else(|_| format!("0x{:x}", info.owner));
            let _ = writeln!(
                stdout,
                "  Owned by: {owner_name}, entry count: {}",
                info.entry_count
            );
        }
        if info.waiters.is_empty() {
            let _ = writeln!(stdout, "  No waiters");
        } else {
            for w in info.waiters {
                let wname = session
                    .client()
                    .thread_name(w)
                    .unwrap_or_else(|_| format!("0x{w:x}"));
                let _ = writeln!(stdout, "  Waiting thread: {wname}");
            }
        }
        Ok(())
    }

    pub(super) fn cmd_print<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let expr = rest.trim();
        if expr.is_empty() {
            return Err(Error::InvalidCommand("Usage: print <expr>".to_string()));
        }
        let session = self.require_session_mut()?;
        let val = session.eval(expr)?;
        let formatted = session.format_value(&val);
        let _ = writeln!(stdout, " {expr} = {formatted}");
        Ok(())
    }

    pub(super) fn cmd_dump<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let expr = rest.trim();
        if expr.is_empty() {
            return Err(Error::InvalidCommand("Usage: dump <expr>".to_string()));
        }
        let session = self.require_session_mut()?;
        let val = session.eval(expr)?;
        let dumped = session.dump_value(&val)?;
        let _ = writeln!(stdout, " {expr} = {dumped}");
        Ok(())
    }

    pub(super) fn cmd_set<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let expr = rest.trim();
        if expr.is_empty() {
            return Err(Error::InvalidCommand(
                "Usage: set <lvalue> = <expr>".to_string(),
            ));
        }
        let session = self.require_session_mut()?;
        let val = session.set_expression(expr)?;
        let formatted = session.format_value(&val);
        let lhs = expr.split_once('=').map_or(expr, |(l, _)| l.trim());
        let _ = writeln!(stdout, " {lhs} = {formatted}");
        Ok(())
    }

    pub(super) fn cmd_classes<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let classes = session.client().vm_all_classes()?;
        let mut names: Vec<String> = classes
            .into_iter()
            .map(|c| signature_to_type_name(&c.signature))
            .collect();
        names.sort();
        let _ = writeln!(stdout, "** classes list **");
        for name in names {
            let _ = writeln!(stdout, "{name}");
        }
        Ok(())
    }

    pub(super) fn cmd_class<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let name = rest.trim();
        if name.is_empty() {
            return Err(Error::InvalidCommand("Usage: class <class id>".to_string()));
        }
        let session = self.require_session_mut()?;
        let (_, class_id) = session.find_loaded_class(name)?.ok_or_else(|| {
            Error::NotFound(format!("\"{name}\" is not a valid id or class name."))
        })?;
        let full_name = session.class_name(class_id)?;
        let _ = writeln!(stdout, "Class: {full_name}");
        let mut cur = class_id;
        while let Ok(sup) = session.client().class_superclass(cur)
            && sup != 0
        {
            let sup_name = session.class_name(sup)?;
            let _ = writeln!(stdout, "extends: {sup_name}");
            cur = sup;
        }
        if let Ok(ifaces) = session.client().ref_type_interfaces(class_id) {
            for iface in ifaces {
                if let Ok(inm) = session.class_name(iface) {
                    let _ = writeln!(stdout, "implements: {inm}");
                }
            }
        }
        if let Ok(nested) = session.client().ref_type_nested_types(class_id) {
            for nt in nested {
                if let Ok(nnm) = session.class_name(nt.type_id) {
                    let _ = writeln!(stdout, "nested: {nnm}");
                }
            }
        }
        Ok(())
    }

    pub(super) fn cmd_methods<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let name = rest.trim();
        if name.is_empty() {
            return Err(Error::InvalidCommand(
                "Usage: methods <class id>".to_string(),
            ));
        }
        let session = self.require_session_mut()?;
        let (_, class_id) = session.find_loaded_class(name)?.ok_or_else(|| {
            Error::NotFound(format!("\"{name}\" is not a valid id or class name."))
        })?;
        let mut cur = class_id;
        let mut visited = Vec::new();
        let _ = writeln!(stdout, "** methods list **");
        while cur != 0 && !visited.contains(&cur) {
            visited.push(cur);
            let cname = session.class_name(cur)?;
            let methods = session.methods_for_class(cur)?;
            for m in methods {
                let params = parse_method_signature(&m.signature)
                    .map_or_else(String::new, |(ps, _)| ps.join(", "));
                let _ = writeln!(stdout, "{cname} {}({params})", m.name);
            }
            cur = session.client().class_superclass(cur).unwrap_or(0);
        }
        Ok(())
    }

    pub(super) fn cmd_fields<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let name = rest.trim();
        if name.is_empty() {
            return Err(Error::InvalidCommand(
                "Usage: fields <class id>".to_string(),
            ));
        }
        let session = self.require_session_mut()?;
        let (_, class_id) = session.find_loaded_class(name)?.ok_or_else(|| {
            Error::NotFound(format!("\"{name}\" is not a valid id or class name."))
        })?;
        let fields = session.all_fields_for_class(class_id)?;
        let _ = writeln!(stdout, "** fields list **");
        for (decl_cid, field) in fields {
            let ty = signature_to_type_name(&field.signature);
            if decl_cid == class_id {
                let _ = writeln!(stdout, "{ty} {}", field.name);
            } else {
                let owner = session.class_name(decl_cid).unwrap_or_default();
                let _ = writeln!(stdout, "{ty} {} (inherited from {owner})", field.name);
            }
        }
        Ok(())
    }

    pub(super) fn cmd_list<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let arg = rest.trim();
        let session = self.require_session_mut()?;
        let target_line = if arg.is_empty() {
            None
        } else if let Ok(line_no) = arg.parse::<i32>() {
            Some(line_no)
        } else {
            // Method name inside current class.
            let (_, frame) = session.current_frame()?;
            let methods = session.methods_for_class(frame.location.class_id)?;
            let found = methods
                .into_iter()
                .find(|m| m.name == arg)
                .ok_or_else(|| Error::NotFound(format!("method '{arg}' not found")))?;
            session
                .line_table(frame.location.class_id, found.method_id)
                .and_then(|t| t.lines.first().map(|l| l.line_number))
        };
        let listing = session.list_source(target_line, 4)?;
        let _ = write!(stdout, "{listing}");
        Ok(())
    }

    pub(super) fn cmd_classpath<W1: Write>(&mut self, stdout: &mut W1) -> Result<()> {
        let session = self.require_session_mut()?;
        let cp = session.client().vm_class_paths()?;
        let _ = writeln!(stdout, "base directory: {}", cp.base_dir);
        let _ = writeln!(stdout, "classpath: [{}]", cp.classpaths.join(", "));
        let _ = writeln!(stdout, "bootclasspath: [{}]", cp.boot_classpaths.join(", "));
        Ok(())
    }

    pub(super) fn cmd_redefine<W1: Write>(&mut self, rest: &str, stdout: &mut W1) -> Result<()> {
        let (class_name, file_path) = split_first_word(rest).ok_or_else(|| {
            Error::InvalidCommand("Usage: redefine <class id> <class file name>".to_string())
        })?;
        if file_path.is_empty() {
            return Err(Error::InvalidCommand(
                "Usage: redefine <class id> <class file name>".to_string(),
            ));
        }
        let bytes = std::fs::read(file_path.trim())?;
        let session = self.require_session_mut()?;
        let sig = class_name_to_signature(class_name);
        let matches = session.client().vm_classes_by_signature(&sig)?;
        let class_id = matches
            .first()
            .map(|c| c.type_id)
            .ok_or_else(|| Error::NotFound(format!("class '{class_name}' is not loaded")))?;
        session
            .client()
            .vm_redefine_classes(&[(class_id, bytes.as_slice())])?;
        session.invalidate_class_cache(class_id);
        let _ = writeln!(stdout, "Redefined class {class_name}");
        Ok(())
    }

    pub(super) fn cmd_gc_toggle<W1: Write>(
        &mut self,
        rest: &str,
        disable: bool,
        stdout: &mut W1,
    ) -> Result<()> {
        let expr = rest.trim();
        if expr.is_empty() {
            let name = if disable { "disablegc" } else { "enablegc" };
            return Err(Error::InvalidCommand(format!("Usage: {name} <expr>")));
        }
        let session = self.require_session_mut()?;
        let val = session.eval(expr)?;
        let oid = val
            .as_object_id()
            .filter(|&id| id != 0)
            .ok_or_else(|| Error::Evaluation("target must be a non-null object".to_string()))?;
        if disable {
            session.client().object_disable_collection(oid)?;
            let _ = writeln!(stdout, "GC Disabled for {expr}:");
        } else {
            session.client().object_enable_collection(oid)?;
            let _ = writeln!(stdout, "GC Enabled for {expr}:");
        }
        Ok(())
    }
}

fn collect_all_thread_groups(client: &JdwpClient) -> Result<Vec<u64>> {
    let top = client.vm_top_level_thread_groups()?;
    let mut out = Vec::new();
    let mut stack = top;
    while let Some(gid) = stack.first().copied() {
        stack.remove(0);
        if out.contains(&gid) {
            continue;
        }
        out.push(gid);
        if let Ok(children) = client.thread_group_children(gid) {
            stack.extend(children.child_groups);
        }
    }
    Ok(out)
}

fn print_thread_group_recursive<W1: Write>(
    client: &JdwpClient,
    group_id: u64,
    stdout: &mut W1,
) -> Result<()> {
    let gname = client
        .thread_group_name(group_id)
        .unwrap_or_else(|_| format!("0x{group_id:x}"));
    let _ = writeln!(stdout, "Group {gname}:");
    let children = client.thread_group_children(group_id)?;
    for tid in children.child_threads {
        let tname = client
            .thread_name(tid)
            .unwrap_or_else(|_| format!("0x{tid:x}"));
        let status_str = client.thread_status(tid).map_or_else(
            |_| "unknown".to_string(),
            |info| {
                if is_thread_suspended(info.suspend_status) {
                    format!("{} (suspended)", info.thread_status)
                } else {
                    info.thread_status.to_string()
                }
            },
        );
        let _ = writeln!(
            stdout,
            "  (java.lang.Thread)0x{tid:x} {tname:<24} {status_str}"
        );
    }
    for sub in children.child_groups {
        print_thread_group_recursive(client, sub, stdout)?;
    }
    Ok(())
}
