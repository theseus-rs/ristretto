#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_jdb::{
    class_name_to_signature, parse_method_param_tags, parse_method_signature,
    signature_to_type_name, IdSizes, Packet, PacketReader, PacketWriter,
};

fuzz_target!(|data: &[u8]| {
    if let Ok(packet) = Packet::decode(data) {
        if let Ok(encoded) = packet.encode() {
            let reparsed = Packet::decode(&encoded);
            assert_eq!(reparsed.ok(), Some(packet));
        }
    }

    let sizes = IdSizes::default();
    let mut reader = PacketReader::new(data, sizes);
    if let Ok(composite) = reader.read_composite_event() {
        let mut writer = PacketWriter::new(sizes);
        if writer.write_composite_event(&composite).is_ok() {
            let round_trip_bytes = writer.into_bytes();
            let mut rt_reader = PacketReader::new(&round_trip_bytes, sizes);
            let _ = rt_reader.read_composite_event();
        }
    }

    let mut reader = PacketReader::new(data, sizes);
    let _ = reader.read_array_region();

    let mut reader = PacketReader::new(data, sizes);
    let _ = reader.read_tagged_value();

    let mut reader = PacketReader::new(data, sizes);
    let _ = reader.read_location();

    let mut reader = PacketReader::new(data, sizes);
    let _ = reader.read_string();

    if let Ok(text) = std::str::from_utf8(data) {
        let _ = class_name_to_signature(text);
        let _ = signature_to_type_name(text);
        let _ = parse_method_signature(text);
        let _ = parse_method_param_tags(text);
    }
});
