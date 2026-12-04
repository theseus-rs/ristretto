# Read Class Example

Demonstrates reading, parsing, verifying, and disassembling a Java `.class` file using
[`ristretto_classfile`](../../ristretto_classfile).

## What It Demonstrates

- Reading raw class file bytes from disk with `std::fs::read`
- Parsing a JVM class file with `ClassFile::from_bytes`
- Running structural and bytecode verification with `ClassFile::verify`
- Formatting the parsed `ClassFile` (header, constant pool, methods, bytecode instructions, and
  attributes) via its `Display` implementation

## Files

- [`src/main.rs`](src/main.rs) — CLI entry point that reads, verifies, and prints a `.class` file
- [`classes/HelloWorld.class`](classes/HelloWorld.class) — Sample Java 21 `HelloWorld` class file

## Running the Example

Pass the path to any `.class` file as a command-line argument.

From the workspace root:

```shell
cargo run -p read_class -- examples/read_class/classes/HelloWorld.class
```

Or from this directory:

```shell
cd examples/read_class
cargo run -- classes/HelloWorld.class
```

Running without an argument prints usage information and exits with an error:

```text
Error: Usage: read_class <file_name>
```

## Expected Output

```text
public class HelloWorld
  minor version: 0
  major version: 65 (Java 21)
  flags: (0x0021) ACC_PUBLIC, ACC_SUPER
  this_class: #21
  super_class: #2
  interfaces: 0, fields: 0, methods: 2, attributes: 1
Constant pool:
   #1 = Methodref          #2.#3
   #2 = Class              #4
...
{
methods:
  flags: (0x0001) ACC_PUBLIC
  name_index: #5
  descriptor_index: #6
  attributes:
    Code:
      stack=1, locals=1
         0: aload_0
         1: invokespecial #1
         4: return
      LineNumberTable:
        line 1: 0

  flags: (0x0009) ACC_PUBLIC, ACC_STATIC
  name_index: #25
  descriptor_index: #26
  attributes:
    Code:
      stack=2, locals=1
         0: getstatic     #7
         3: ldc           #13
         5: invokevirtual #15
         8: return
      LineNumberTable:
        line 3: 0
        line 4: 8
}
SourceFile { name_index: 27, source_file_index: 28 }
```

## Running the Tests

```shell
cargo test -p read_class
```
