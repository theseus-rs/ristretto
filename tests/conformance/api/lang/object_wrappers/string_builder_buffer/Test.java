import support.Checks;

public class Test {
    public static void main(String[] args) {
        StringBuilder sb = new StringBuilder(4);
        sb.append("Hello").append(' ').append(123).append(true);
        Checks.assertEquals(sb.toString(), "Hello 123true", "append");
        sb.insert(5, ",");
        Checks.assertEquals(sb.toString(), "Hello, 123true", "insert");
        sb.delete(6, 10);
        Checks.assertEquals(sb.toString(), "Hello,true", "delete");
        sb.replace(6, 10, " World!");
        Checks.assertEquals(sb.toString(), "Hello, World!", "replace");

        // Surrogate-preserving reverse()!
        StringBuilder rev = new StringBuilder("A\uD83D\uDE00B");
        rev.reverse();
        Checks.assertEquals(rev.toString(), "B\uD83D\uDE00A", "reverse preserves surrogate pair");
        Checks.assertEquals(rev.codePointAt(1), 0x1F600, "reversed surrogate code point intact");

        // setLength padding with '\0' and truncation
        sb.setLength(5);
        Checks.assertEquals(sb.toString(), "Hello", "truncate");
        sb.setLength(7);
        Checks.assertEquals(sb.charAt(5), '\0', "zero pad");
        Checks.assertEquals(sb.charAt(6), '\0', "zero pad 2");

        // StringBuffer synchronized parity
        StringBuffer sbuf = new StringBuffer("abc");
        sbuf.appendCodePoint(0x1F600);
        Checks.assertEquals(sbuf.codePointCount(0, sbuf.length()), 4, "StringBuffer codePointCount");
        sbuf.reverse();
        Checks.assertEquals(sbuf.codePointAt(0), 0x1F600, "StringBuffer reverse surrogate");

        System.out.println("API.LANG.STRING_BUILDER_BUFFER passed");
    }
}
