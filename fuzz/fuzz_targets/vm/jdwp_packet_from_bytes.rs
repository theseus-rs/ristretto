#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_vm::jdwp::protocol::{CommandPacket, PacketReader, ReplyPacket};

fuzz_target!(|data: &[u8]| {
    if let Ok(cmd) = CommandPacket::decode(data) {
        let encoded = cmd.encode();
        let _ = CommandPacket::decode(&encoded);
    }
    if let Ok(reply) = ReplyPacket::decode(data) {
        let encoded = reply.encode();
        let _ = ReplyPacket::decode(&encoded);
    }
    let mut reader = PacketReader::new(data);
    let _ = reader.read_u8();
    let _ = reader.read_u16();
    let _ = reader.read_u32();
    let _ = reader.read_u64();
    let _ = reader.read_string();
    let _ = reader.read_location();
});
