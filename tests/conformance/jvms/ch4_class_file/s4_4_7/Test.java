import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        String expected = "A\u0000B\uD83D\uDE00C"; // NUL + U+1F600 surrogate pair
        ClassBuilder cb = ClassBuilder.of("Mutf8Decode");
        int sIdx = cb.cp().string(expected);
        cb.withMethod(9, "get", "()Ljava/lang/String;", 1, 0, c -> c.ldc(sIdx).areturn());
        Class<?> cls = new MemoryLoader().define("Mutf8Decode", cb.build());
        String actual = (String) cls.getMethod("get").invoke(null);
        if (!expected.equals(actual) || actual.length() != 6 || actual.charAt(1) != 0) {
            throw new AssertionError("MUTF-8 decode mismatch: len=" + actual.length());
        }
        System.out.println("JVMS.4.4.7 passed");
    }
}
