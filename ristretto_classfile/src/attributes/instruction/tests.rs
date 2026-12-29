use super::Instruction;
use crate::byte_reader::ByteReader;
use crate::error::Error::InvalidInstruction;
use crate::error::Result;
use std::io::{Cursor, Read};

mod constants_and_loads;
mod control_and_references;
mod math_and_conversions;
mod stores_and_stack;

#[test]
fn test_invalid_instructions() {
    for code in 203..253 {
        let bytes = [code];
        assert_eq!(
            Err(InvalidInstruction(code)),
            Instruction::from_bytes(&mut ByteReader::new(&bytes))
        );
    }

    // Tableswitch with high < low (codec.rs line 226)
    let mut bad_table = vec![170, 0, 0, 0];
    bad_table.extend_from_slice(&0i32.to_be_bytes()); // default
    bad_table.extend_from_slice(&5i32.to_be_bytes()); // low = 5
    bad_table.extend_from_slice(&2i32.to_be_bytes()); // high = 2
    assert_eq!(
        Err(InvalidInstruction(170)),
        Instruction::from_bytes(&mut ByteReader::new(&bad_table))
    );

    // Lookupswitch with negative npairs (codec.rs line 250)
    let mut bad_lookup_neg = vec![171, 0, 0, 0];
    bad_lookup_neg.extend_from_slice(&0i32.to_be_bytes());
    bad_lookup_neg.extend_from_slice(&(-1i32).to_be_bytes());
    assert_eq!(
        Err(InvalidInstruction(171)),
        Instruction::from_bytes(&mut ByteReader::new(&bad_lookup_neg))
    );

    // Lookupswitch with unsorted keys (codec.rs line 257)
    let mut bad_lookup_order = vec![171, 0, 0, 0];
    bad_lookup_order.extend_from_slice(&0i32.to_be_bytes());
    bad_lookup_order.extend_from_slice(&2i32.to_be_bytes());
    bad_lookup_order.extend_from_slice(&10i32.to_be_bytes());
    bad_lookup_order.extend_from_slice(&0i32.to_be_bytes());
    bad_lookup_order.extend_from_slice(&5i32.to_be_bytes());
    bad_lookup_order.extend_from_slice(&0i32.to_be_bytes());
    assert_eq!(
        Err(InvalidInstruction(171)),
        Instruction::from_bytes(&mut ByteReader::new(&bad_lookup_order))
    );
}

fn test_instruction(instruction: &Instruction, expected_bytes: &[u8], code: u8) -> Result<()> {
    assert_eq!(code, instruction.code());
    assert_eq!(expected_bytes.len(), instruction.byte_len(0));

    let mut buffer = Cursor::new(Vec::new());
    instruction.to_bytes(&mut buffer)?;
    let mut bytes = Vec::new();
    buffer.set_position(0);
    buffer.read_to_end(&mut bytes)?;
    assert_eq!(expected_bytes, bytes);

    let mut bytes = ByteReader::new(expected_bytes);
    assert_eq!(*instruction, Instruction::from_bytes(&mut bytes)?);
    Ok(())
}
