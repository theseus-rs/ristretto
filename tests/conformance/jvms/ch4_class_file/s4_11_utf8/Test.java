import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // 21845 3-byte chars (U+4E00) = 65535 encoded MUTF-8 bytes -> fits in CONSTANT_Utf8!
        StringBuilder sb = new StringBuilder(21845);
        for (int i = 0; i < 21845; i++) sb.append('\u4E00');
        String s = sb.toString();
        ClassBuilder cb = ClassBuilder.of("MaxUtf8");
        int idx = cb.cp().string(s);
        cb.withMethod(9, "get", "()Ljava/lang/String;", 1, 0, c -> c.ldc(idx).areturn());
        String actual = (String) new MemoryLoader().define("MaxUtf8", cb.build()).getMethod("get").invoke(null);
        if (actual.length() != 21845 || actual.charAt(0) != '\u4E00') throw new AssertionError("65535-byte MUTF-8");
        System.out.println("JVMS.4.11.UTF8 passed");
    }
}
