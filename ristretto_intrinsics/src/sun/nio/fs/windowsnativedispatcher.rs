#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::items_after_statements,
    reason = "Win32 HANDLE/LUID values are transported through Java long bit patterns; API imports stay beside their platform calls"
)]

pub(crate) mod file;
pub(crate) mod find;
mod helpers;
pub(crate) mod io;
pub(crate) mod security;
#[cfg(all(test, not(target_family = "windows")))]
mod tests;
pub(crate) mod volume;

pub(crate) use file::file_identity;
pub use file::{
    backup_read0, backup_seek, close_handle, copy_file_ex0, create_directory0, create_file_0,
    create_hard_link0, create_symbolic_link0, delete_file0, device_io_control_get_reparse_point,
    device_io_control_set_sparse, get_file_attributes_ex_0, get_file_attributes0,
    get_file_information_by_handle, get_file_information_by_handle0, get_file_size_ex,
    get_final_path_name_by_handle, get_full_path_name_0, init_ids, move_file_ex0,
    remove_directory0, set_end_of_file, set_file_attributes0, set_file_time, set_file_time0,
};
pub use find::{
    find_close, find_first_file_0, find_first_file1, find_first_stream0, find_next_file,
    find_next_file0, find_next_stream, find_next_stream0,
};
pub use io::{
    cancel_io, create_event, create_io_completion_port, get_overlapped_result,
    get_queued_completion_status0, post_queued_completion_status, read_directory_changes_w,
};
pub use security::{
    access_check, add_access_allowed_ace_ex, add_access_denied_ace_ex, adjust_token_privileges,
    convert_sid_to_string_sid, convert_string_sid_to_sid0, duplicate_token_ex, get_ace,
    get_acl_information0, get_current_process, get_current_thread, get_file_security0,
    get_length_sid, get_security_descriptor_dacl, get_security_descriptor_owner,
    get_token_information, initialize_acl, initialize_security_descriptor, local_free,
    lookup_account_name0, lookup_account_sid0, lookup_privilege_value0, open_process_token,
    open_thread_token, set_file_security0, set_security_descriptor_dacl,
    set_security_descriptor_owner, set_thread_token,
};
pub use volume::{
    format_message, get_disk_free_space_ex0, get_disk_free_space0, get_drive_type0,
    get_logical_drives, get_volume_information0, get_volume_path_name0,
};

#[cfg(all(test, target_family = "windows"))]
mod windows_tests {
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
    fn test_dos_attributes_round_trip() {
        let file = tempfile::NamedTempFile::new().expect("temp file");
        let requested = file_attribute::HIDDEN | file_attribute::SYSTEM | file_attribute::ARCHIVE;
        set_windows_file_attributes(file.path(), requested).expect("set DOS attributes");
        let metadata = std::fs::symlink_metadata(file.path()).expect("metadata");
        let actual = metadata_file_attributes(&metadata);
        assert_eq!(requested, actual & requested);
        set_windows_file_attributes(file.path(), file_attribute::NORMAL)
            .expect("reset DOS attributes");
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(None, init_ids(thread, Parameters::default())?);
        Ok(())
    }

    #[tokio::test]
    async fn test_invalid_native_arguments_are_rejected() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let access_parameters = Parameters::new(vec![
            Value::Long(0),
            Value::Long(0),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
        ]);
        assert!(
            access_check(thread.clone(), access_parameters)
                .await
                .is_err()
        );

        let ace_parameters = Parameters::new(vec![
            Value::Long(0),
            Value::Int(0),
            Value::Int(0),
            Value::Long(0),
        ]);
        assert!(
            add_access_allowed_ace_ex(thread.clone(), ace_parameters.clone())
                .await
                .is_err()
        );
        assert!(
            add_access_denied_ace_ex(thread.clone(), ace_parameters)
                .await
                .is_err()
        );

        assert!(
            adjust_token_privileges(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Int(0)]),
            )
            .await
            .is_err()
        );
        assert!(
            backup_read0(
                thread.clone(),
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
            .is_err()
        );
        assert!(
            backup_seek(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
            )
            .await
            .is_err()
        );
        assert!(
            cancel_io(thread.clone(), Parameters::new(vec![Value::Long(0)]),)
                .await
                .is_err()
        );
        assert!(
            convert_sid_to_string_sid(thread.clone(), Parameters::new(vec![Value::Long(0)]),)
                .await
                .is_err()
        );
        assert!(
            convert_string_sid_to_sid0(thread.clone(), Parameters::new(vec![Value::Long(0)]),)
                .await
                .is_err()
        );
        assert!(
            create_io_completion_port(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
            )
            .await
            .is_err()
        );
        assert!(
            device_io_control_set_sparse(thread, Parameters::new(vec![Value::Long(0)]),)
                .await
                .is_err()
        );
        Ok(())
    }
}
