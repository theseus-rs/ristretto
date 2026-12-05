use super::helpers::{
    file_attribute, file_size_dword, metadata_file_attributes, set_windows_file_attributes,
};
use super::*;
use ristretto_classloader::Value;
use ristretto_types::{Parameters, Result};

#[test]
fn test_file_size_dword_preserves_unsigned_bits() {
    assert_eq!(i32::MIN, file_size_dword(0x8000_0000));
    assert_eq!(-1, file_size_dword(0xFFFF_FFFF));
    assert_eq!(1, file_size_dword(0x1_0000_0001));
}

#[test]
#[cfg(target_os = "windows")]
fn test_dos_attributes_round_trip() {
    let file = tempfile::NamedTempFile::new().expect("temp file");
    let requested = file_attribute::HIDDEN | file_attribute::SYSTEM | file_attribute::ARCHIVE;
    set_windows_file_attributes(file.path(), requested).expect("set DOS attributes");
    let metadata = std::fs::symlink_metadata(file.path()).expect("metadata");
    let actual = metadata_file_attributes(&metadata);
    assert_eq!(requested, actual & requested);
    set_windows_file_attributes(file.path(), file_attribute::NORMAL).expect("reset DOS attributes");
}

#[tokio::test]
async fn test_close_handle() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let mut parameters = Parameters::default();
    parameters.push_long(999);
    let result = close_handle(thread, parameters).await?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_create_file_0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = create_file_0(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_find_close() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let mut parameters = Parameters::default();
    parameters.push_long(1);
    let result = find_close(thread, parameters).await?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_find_first_file_0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = find_first_file_0(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_file_attributes_ex_0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_file_attributes_ex_0(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_full_path_name_0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_full_path_name_0(thread, Parameters::default()).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_init_ids() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = init_ids(thread, Parameters::default())?;
    assert_eq!(result, None);
    Ok(())
}

#[tokio::test]
async fn test_access_check() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = access_check(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Long(0),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
        ]),
    )
    .await
    .expect("ok");
    assert_eq!(Some(Value::Int(1)), result);
}

#[tokio::test]
async fn test_add_access_allowed_ace_ex() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = add_access_allowed_ace_ex(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Int(0),
            Value::Int(0),
            Value::Long(0),
        ]),
    )
    .await
    .expect("ok");
    assert_eq!(None, result);
}

#[tokio::test]
async fn test_add_access_denied_ace_ex() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = add_access_denied_ace_ex(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Int(0),
            Value::Int(0),
            Value::Long(0),
        ]),
    )
    .await
    .expect("ok");
    assert_eq!(None, result);
}

#[tokio::test]
async fn test_adjust_token_privileges() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = adjust_token_privileges(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Int(0)]),
    )
    .await?;
    assert_eq!(None, result);
    Ok(())
}

#[tokio::test]
async fn test_backup_read0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = backup_read0(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Long(0),
            Value::Int(0),
            Value::from(false),
            Value::Long(0),
            Value::Object(None),
        ]),
    )
    .await
    .expect("ok");
    assert_eq!(None, result);
}

#[tokio::test]
async fn test_backup_seek() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = backup_seek(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
    )
    .await
    .expect("ok");
    assert_eq!(None, result);
}

#[tokio::test]
async fn test_cancel_io() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = cancel_io(thread, Parameters::new(vec![Value::Long(0)])).await;
    assert!(result.expect("cancel_io ok").is_none());
}

#[tokio::test]
async fn test_convert_sid_to_string_sid() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = convert_sid_to_string_sid(thread, Parameters::new(vec![Value::Long(0)]))
        .await
        .expect("ok");
    assert!(result.is_some());
}

#[tokio::test]
async fn test_convert_string_sid_to_sid0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = convert_string_sid_to_sid0(thread, Parameters::new(vec![Value::Long(0)]))
        .await
        .expect("ok");
    assert_eq!(Some(Value::Long(1)), result);
}

#[tokio::test]
async fn test_copy_file_ex0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = copy_file_ex0(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Long(0),
            Value::Int(0),
            Value::Long(0),
        ]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_create_directory0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = create_directory0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_create_event() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = create_event(
        thread,
        Parameters::new(vec![Value::from(false), Value::from(false)]),
    )
    .await;
    let value = result.expect("create_event ok").expect("value");
    assert!(matches!(value, Value::Long(h) if h != 0));
}

#[tokio::test]
async fn test_create_hard_link0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = create_hard_link0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_create_io_completion_port() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = create_io_completion_port(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
    )
    .await;
    let value = result
        .expect("create_io_completion_port ok")
        .expect("value");
    assert!(matches!(value, Value::Long(h) if h != 0));
}

#[tokio::test]
async fn test_create_symbolic_link0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = create_symbolic_link0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Int(0)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_delete_file0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = delete_file0(thread, Parameters::new(vec![Value::Long(0)])).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_device_io_control_get_reparse_point() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = device_io_control_get_reparse_point(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Int(0)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_device_io_control_set_sparse() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = device_io_control_set_sparse(thread, Parameters::new(vec![Value::Long(0)]))
        .await
        .expect("ok");
    assert_eq!(None, result);
}

#[tokio::test]
async fn test_duplicate_token_ex() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = duplicate_token_ex(thread, Parameters::new(vec![Value::Long(7), Value::Int(0)]))
        .await
        .expect("ok");
    assert_eq!(Some(Value::Long(7)), result);
}

#[tokio::test]
async fn test_find_first_file1() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = find_first_file1(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_find_first_stream0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = find_first_stream0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Object(None)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_find_next_file() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = find_next_file(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(-1)]),
    )
    .await?;
    assert_eq!(Some(Value::Object(None)), result);
    Ok(())
}

#[tokio::test]
async fn test_find_next_file0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = find_next_file0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(-1)]),
    )
    .await?;
    assert_eq!(Some(Value::Object(None)), result);
    Ok(())
}

#[tokio::test]
async fn test_find_next_stream() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = find_next_stream(thread, Parameters::new(vec![Value::Long(0)]))
        .await
        .expect("ok");
    assert_eq!(Some(Value::Object(None)), result);
}

#[tokio::test]
async fn test_find_next_stream0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = find_next_stream0(thread, Parameters::new(vec![Value::Long(0)]))
        .await
        .expect("ok");
    assert_eq!(Some(Value::Object(None)), result);
}

#[tokio::test]
async fn test_format_message() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = format_message(thread, Parameters::new(vec![Value::Int(0)])).await?;
    assert!(result.is_some());
    Ok(())
}

#[tokio::test]
async fn test_get_ace() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_ace(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]))
        .await
        .expect("ok");
    assert_eq!(Some(Value::Long(0)), result);
}

#[tokio::test]
async fn test_get_acl_information0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_acl_information0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Object(None)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_current_process() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_current_process(thread, Parameters::default()).expect("ok");
    assert_eq!(Some(Value::Long(-1)), result);
}

#[tokio::test]
async fn test_get_current_thread() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_current_thread(thread, Parameters::default()).expect("ok");
    assert_eq!(Some(Value::Long(-2)), result);
}

#[tokio::test]
async fn test_get_disk_free_space0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_disk_free_space0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Object(None)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_disk_free_space_ex0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_disk_free_space_ex0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Object(None)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_drive_type0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_drive_type0(thread, Parameters::new(vec![Value::Long(0)]));
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_file_attributes0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    // Null pointer should fail with a WindowsException
    let result = get_file_attributes0(thread, Parameters::new(vec![Value::Long(0)])).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_file_information_by_handle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_file_information_by_handle(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_file_information_by_handle0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_file_information_by_handle0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_file_security0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_file_security0(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Int(0),
            Value::Long(0),
            Value::Int(0),
        ]),
    )
    .await
    .expect("ok");
    assert_eq!(Some(Value::Int(0)), result);
}

#[tokio::test]
async fn test_get_file_size_ex() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_file_size_ex(thread, Parameters::new(vec![Value::Long(0)])).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_final_path_name_by_handle() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_final_path_name_by_handle(thread, Parameters::new(vec![Value::Long(0)])).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_length_sid() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_length_sid(thread, Parameters::new(vec![Value::Long(0)])).expect("ok");
    assert_eq!(Some(Value::Int(12)), result);
}

#[tokio::test]
async fn test_get_logical_drives() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_logical_drives(thread, Parameters::default()).await;
    let value = result.expect("ok").expect("some");
    let mask = value.as_i32().expect("i32");
    assert!(mask != 0, "expected at least one logical drive bit set");
}

#[tokio::test]
async fn test_get_overlapped_result() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_overlapped_result(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0)]),
    )
    .await;
    assert_eq!(
        Some(Value::Int(0)),
        result.expect("get_overlapped_result ok")
    );
}

#[tokio::test]
async fn test_get_queued_completion_status0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_queued_completion_status0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Object(None)]),
    )
    .await;
    // null status object surfaces as InternalError
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_security_descriptor_dacl() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result =
        get_security_descriptor_dacl(thread, Parameters::new(vec![Value::Long(0)])).expect("ok");
    assert_eq!(Some(Value::Long(0)), result);
}

#[tokio::test]
async fn test_get_security_descriptor_owner() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result =
        get_security_descriptor_owner(thread, Parameters::new(vec![Value::Long(0)])).expect("ok");
    assert_eq!(Some(Value::Long(0)), result);
}

#[tokio::test]
async fn test_get_token_information() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_token_information(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Int(0),
            Value::Long(0),
            Value::Int(0),
        ]),
    )
    .await
    .expect("ok");
    assert_eq!(Some(Value::Int(0)), result);
}

#[tokio::test]
async fn test_get_volume_information0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_volume_information0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Object(None)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_get_volume_path_name0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_volume_path_name0(thread, Parameters::new(vec![Value::Long(0)])).await;
    // Address 0 yields a bad-address read error.
    assert!(result.is_err());
}

#[tokio::test]
async fn test_initialize_acl() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = initialize_acl(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]))
        .await
        .expect("ok");
    assert_eq!(None, result);
}

#[tokio::test]
async fn test_initialize_security_descriptor() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result =
        initialize_security_descriptor(thread, Parameters::new(vec![Value::Long(0)])).expect("ok");
    assert_eq!(None, result);
}

#[tokio::test]
async fn test_local_free() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = local_free(thread, Parameters::new(vec![Value::Long(0)]))?;
    assert_eq!(None, result);
    Ok(())
}

#[tokio::test]
async fn test_lookup_account_name0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = lookup_account_name0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Int(0)]),
    )
    .await
    .expect("ok");
    assert_eq!(Some(Value::Int(0)), result);
}

#[tokio::test]
async fn test_lookup_account_sid0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = lookup_account_sid0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Object(None)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_lookup_privilege_value0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = lookup_privilege_value0(thread, Parameters::new(vec![Value::Long(0)])).await?;
    assert_eq!(Some(Value::Long(1)), result);
    Ok(())
}

#[tokio::test]
async fn test_move_file_ex0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = move_file_ex0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Int(0)]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_open_process_token() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = open_process_token(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]))
        .await
        .expect("ok");
    assert_eq!(Some(Value::Long(1)), result);
}

#[tokio::test]
async fn test_open_thread_token() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = open_thread_token(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Int(0), Value::from(false)]),
    )
    .await
    .expect("ok");
    assert_eq!(Some(Value::Long(0)), result);
}

#[tokio::test]
async fn test_post_queued_completion_status() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    // Posting to a non-existent port surfaces ERROR_INVALID_HANDLE.
    let result = post_queued_completion_status(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0)]),
    );
    assert!(result.is_err());
}

#[tokio::test]
async fn test_read_directory_changes_w() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = read_directory_changes_w(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Long(0),
            Value::Int(0),
            Value::from(false),
            Value::Int(0),
            Value::Long(0),
            Value::Long(0),
        ]),
    )
    .await;
    assert!(result.expect("read_directory_changes_w ok").is_none());
}

#[tokio::test]
async fn test_remove_directory0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = remove_directory0(thread, Parameters::new(vec![Value::Long(0)])).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_set_end_of_file() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = set_end_of_file(thread, Parameters::new(vec![Value::Long(0)])).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_set_file_attributes0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result =
        set_file_attributes0(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)])).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_set_file_security0() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = set_file_security0(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Int(0), Value::Long(0)]),
    )
    .await?;
    assert_eq!(None, result);
    Ok(())
}

#[tokio::test]
async fn test_set_file_time() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = set_file_time(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Long(0),
            Value::Long(0),
            Value::Long(0),
        ]),
    )
    .await?;
    assert_eq!(None, result);
    Ok(())
}

#[tokio::test]
async fn test_set_file_time0() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    // Handle 0 is invalid; call should surface a Windows exception.
    let result = set_file_time0(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Long(-1),
            Value::Long(-1),
            Value::Long(-1),
        ]),
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_set_security_descriptor_dacl() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = set_security_descriptor_dacl(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0)]),
    )
    .expect("ok");
    assert_eq!(None, result);
}

#[tokio::test]
async fn test_set_security_descriptor_owner() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = set_security_descriptor_owner(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0)]),
    )
    .expect("ok");
    assert_eq!(None, result);
}

#[tokio::test]
async fn test_set_thread_token() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let result = set_thread_token(
        thread,
        Parameters::new(vec![Value::Long(0), Value::Long(0)]),
    )
    .await?;
    assert_eq!(None, result);
    Ok(())
}
