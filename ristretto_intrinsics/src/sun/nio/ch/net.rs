pub(crate) mod multicast;
pub(crate) mod options;
pub(crate) mod poll;
pub(crate) mod socket;

pub use multicast::{
    block_or_unblock_4, block_or_unblock_6, can_ipv6_socket_join_ipv4_group_0,
    can_join_6_with_ipv4_group_0, get_interface_4, get_interface_6, join_or_drop_4, join_or_drop_6,
    set_interface_4, set_interface_6,
};
pub use options::{
    can_use_ipv6_options_with_ipv4_local_address_0, get_int_option_0, init_ids,
    is_exclusive_bind_available, is_ipv6_available_0, is_reuse_port_available_0, set_int_option_0,
    should_set_both_ipv4_and_ipv6_options_0, should_shutdown_write_before_close_0,
};
pub use poll::{
    poll, poll_connect, pollconn_value, pollerr_value, pollhup_value, pollin_value, pollnval_value,
    pollout_value,
};
pub(crate) use socket::check_connect;
#[cfg(windows)]
pub(crate) use socket::connect_windows_socket;
pub use socket::{
    accept, available, bind_0, connect_0, discard_oob, listen, local_inet_address, local_port,
    remote_inet_address, remote_port, send_oob, shutdown, socket_0,
};
