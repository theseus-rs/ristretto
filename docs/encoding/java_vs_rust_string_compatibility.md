# Java vs Rust String Compatibility

This document describes important differences between Java and Rust with respect to valid string values, character
encoding, and how Ristretto represents Java strings losslessly across class files and the VM runtime. It specifically
addresses UTF-16 surrogates, MUTF-8, CESU-8, and Rust's strict UTF-8 enforcement.

---

## Unicode Scalar Values and Surrogate Handling

### Unicode Scalar Values

A **Unicode scalar value** is any Unicode code point except high and low surrogates. Formally:

- **Scalar values:** `U+0000..=U+D7FF` and `U+E000..=U+10FFFF`
- **Surrogates (not scalar):** `U+D800..=U+DFFF`

### Java String Representation

- Java's `String` type is a sequence of UTF-16 code units (`u16`).
- A Java string **may contain any sequence of `u16` values**, including unpaired or misordered surrogates.
- Java-specific UTF encodings (MUTF-8, CESU-8) can encode and decode unpaired surrogates as well as valid surrogate
  pairs.

### Rust String Representation

- Rust's `String`, `&str`, and `char` types only accept **valid Unicode scalar values**.
- Any attempt to construct a Rust `String` or `char` with an unpaired surrogate (`U+D800..=U+DFFF`) will fail (e.g.,
  `String::from_utf16` returns `Err`) or replace the surrogate with `�` (`U+FFFD`, the replacement character) when
  converting lossily.

---

## Examples of (Non-)Representable Characters

| UTF-16 Code Units              | Description                        | Java `String`? | Ristretto `JavaStr`/`JavaString`? | Rust `String`? |
|--------------------------------|------------------------------------|:--------------:|:---------------------------------:|:--------------:|
| `U+0041`                       | Normal character `'A'`             |      Yes       |                Yes                |      Yes       |
| `U+1F600` (`[0xD83D, 0xDE00]`) | Supplementary char (emoji 😀)      |      Yes       |                Yes                |      Yes       |
| `U+D800`                       | Lone high surrogate                |      Yes       |                Yes                |       No       |
| `U+DC00`                       | Lone low surrogate                 |      Yes       |                Yes                |       No       |
| `[0xD800, 0xDC00]`             | Valid surrogate pair (`U+10000`)   |      Yes       |                Yes                |      Yes       |
| `[0xDC00, 0xD800]`             | Misordered surrogates (ill-formed) |      Yes       |                Yes                |       No       |

---

## How Ristretto Handles Java Strings

Rather than eagerly decoding Java strings into Rust `String` with `String::from_utf16_lossy`, Ristretto preserves Java
string identity losslessly across both class files and the VM runtime:

- **Class-file & constant-pool strings (`JavaStr` / `JavaString`):** Defined in
  [`ristretto_classfile/src/java_string.rs`](../../ristretto_classfile/src/java_string.rs), `JavaStr` (borrowed slice)
  and `JavaString` (owned `Vec<u8>`) wrap validated raw Modified UTF-8 (MUTF-8) bytes. Lone surrogates, misordered
  surrogates, and embedded NUL (`[0xC0, 0x80]`) are preserved losslessly through parsing, hashing, equality (including
  `PartialEq<str>`, where a lone surrogate is never considered equal to `U+FFFD`), and re-serialization.
- **Lossless UTF-16 & runtime `java.lang.String` materialization:** `JavaStr::to_utf16()` (backed by
  `ristretto_classfile::mutf8::to_utf16()`) decodes MUTF-8 directly to `Vec<u16>` without losing lone surrogates. When
  creating a JVM `java.lang.String` object from a `&JavaStr`, Ristretto decodes directly to UTF-16 via `to_utf16()` and
  constructs the runtime string from UTF-16 code units, preserving unpaired surrogates end-to-end.
- **Zero-copy Rust `&str` borrowing when compatible:** `JavaStr::as_str()` returns `Some(&str)` with zero allocation
  when the MUTF-8 bytes contain no MUTF-8-specific sequences (NUL or surrogates), and `None` otherwise.
- **Explicit lossy conversion to Rust strings:** Conversion to Rust `&str`/`String` for display, diagnostics, or Rust
  interoperability is explicit via `JavaStr::to_str_lossy()`, `JavaStr::to_rust_string()`, `Display`/`Debug`, or
  `mutf8::from_bytes()` / `mutf8::from_bytes_cow()`. Only on these Rust-string conversion paths are unpaired surrogates
  replaced with `�` (`U+FFFD`).

---

## Encoding Implications (MUTF-8 / CESU-8)

| Bytes                                  | Encoding       | Decoded UTF-16     | `JavaStr` / Java `String`        | Rust `String` (`to_str_lossy()`) |
|----------------------------------------|----------------|--------------------|----------------------------------|----------------------------------|
| `[0xC0, 0x80]`                         | MUTF-8         | `[0x0000]`         | `U+0000` (NUL)                   | `"\0"` (`U+0000`)                |
| `[0xED, 0xA0, 0x80]`                   | MUTF-8/CESU-8  | `[0xD800]`         | `U+D800` (lone high surrogate)   | `�` (`U+FFFD`)                  |
| `[0xED, 0xB0, 0x80]`                   | MUTF-8/CESU-8  | `[0xDC00]`         | `U+DC00` (lone low surrogate)    | `�` (`U+FFFD`)                  |
| `[0xED, 0xA0, 0x80, 0xED, 0xB0, 0x80]` | MUTF-8/CESU-8  | `[0xD800, 0xDC00]` | `U+10000` (`𐀀`)                  | `U+10000` (`𐀀`)                  |
| `[0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80]` | MUTF-8/CESU-8  | `[0xD83D, 0xDE00]` | `U+1F600` (`😀`)                 | `U+1F600` (`😀`)                 |
| `[0xF0, 0x9F, 0x98, 0x80]`             | Standard UTF-8 | `[0xD83D, 0xDE00]` | Invalid MUTF-8 (4-byte rejected) | `U+1F600` (`😀`)                 |

---

## Summary Table

| UTF-16 Value       | Rust `String`?     | Java `String` / `JavaStr`? | Notes                              |
|--------------------|:------------------:|:--------------------------:|------------------------------------|
| `U+0041`           |        Yes         |            Yes             | Normal character                   |
| `U+1F600`          |        Yes         |            Yes             | Supplementary character (emoji 😀) |
| `U+D800`           |       **No**       |            Yes             | Lone high surrogate                |
| `U+DC00`           |       **No**       |            Yes             | Lone low surrogate                 |
| `[0xD800, 0xDC00]` | Yes (as `U+10000`) |            Yes             | Proper surrogate pair              |
| `[0xDC00, 0xD800]` |       **No**       |            Yes             | Misordered surrogates (ill-formed) |

---

## Conclusion

When working with strings across Java and Rust, keep in mind that Rust's `String` and `char` only represent Unicode
scalar values while Java's `String` and MUTF-8 permit arbitrary UTF-16 code units including unpaired surrogates.
Ristretto bridges this gap by keeping class-file strings in validated MUTF-8 (`JavaStr` / `JavaString`) and decoding
directly to UTF-16 (`to_utf16()`) for JVM `java.lang.String` objects, preserving full Java fidelity losslessly and
limiting `U+FFFD` replacement strictly to explicit Rust-string conversions such as `to_str_lossy()`, `to_rust_string()`,
and `Display`/`Debug`.

---

## References

- [Java Virtual Machine Specification (SE 25), §4.4.7: The `CONSTANT_Utf8_info` Structure](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.7)
- [Ristretto `JavaStr` / `JavaString` implementation](../../ristretto_classfile/src/java_string.rs)
- [Ristretto MUTF-8 codec](../../ristretto_classfile/src/mutf8.rs)

---
