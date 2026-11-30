import java.nio.charset.StandardCharsets;
public class Test {
    public static void main(String[] args) {
        String s = "ASCII-\u00E9-\u4E2D-\uD83D\uDE80";
        byte[] utf8 = s.getBytes(StandardCharsets.UTF_8);
        String rt = new String(utf8, StandardCharsets.UTF_8);
        if (!s.equals(rt) || s.codePointCount(0, s.length()) != 11) throw new AssertionError("utf8/codepoints");
        String dyn = new String(new char[]{'a', 'b', 'c'});
        if (dyn.intern() != "abc") throw new AssertionError("intern");
        System.out.println("API.LANG.STRING_ENCODING passed");
    }
}
