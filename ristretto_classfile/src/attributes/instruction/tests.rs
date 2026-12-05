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
