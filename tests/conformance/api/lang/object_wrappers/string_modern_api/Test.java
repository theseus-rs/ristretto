import java.lang.invoke.MethodHandles;
import java.util.List;
import java.util.stream.Collectors;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Throwable {
        // JDK 11+ strip/isBlank/lines/repeat
        Checks.assertTrue("  \t\u2000\n ".isBlank(), "isBlank Unicode whitespace");
        Checks.assertFalse(" a ".isBlank(), "non-blank");
        Checks.assertEquals("\u2000abc\u2000".strip(), "abc", "Unicode strip");
        Checks.assertEquals("  abc  ".stripLeading(), "abc  ", "stripLeading");
        Checks.assertEquals("  abc  ".stripTrailing(), "  abc", "stripTrailing");
        Checks.assertEquals("ab".repeat(3), "ababab", "repeat");
        Checks.assertEquals("ab".repeat(0), "", "repeat 0");
        Checks.assertThrows(IllegalArgumentException.class, () -> "a".repeat(-1), "repeat negative");

        List<String> lines = "a\nb\r\nc\rd".lines().collect(Collectors.toList());
        Checks.assertEquals(lines.toString(), "[a, b, c, d]", "lines");

        // JDK 12/15/17+ indent, stripIndent, translateEscapes, formatted, transform, Constable
        Checks.assertEquals("a\nb".indent(2), "  a\n  b\n", "indent(+2)");
        Checks.assertEquals("  a\n    b\n".indent(-2), "a\n  b\n", "indent(-2)");
        Checks.assertEquals("    a\n      b\n    c".stripIndent(), "a\n  b\nc", "stripIndent");
        Checks.assertEquals("a\\nb\\tc\\s!".translateEscapes(), "a\nb\tc !", "translateEscapes");
        Checks.assertEquals("%s=%d".formatted("x", 42), "x=42", "formatted");
        Checks.assertEquals("hello".transform(s -> s.toUpperCase() + "!"), "HELLO!", "transform");
        Checks.assertEquals("const".describeConstable().get().resolveConstantDesc(MethodHandles.lookup()), "const", "Constable");

        System.out.println("API.LANG.STRING_MODERN_API passed");
    }
}
