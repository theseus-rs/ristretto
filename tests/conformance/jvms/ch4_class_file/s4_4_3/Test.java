import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder ok = ClassBuilder.of("InternStr");
        int sIdx = ok.cp().string("conformance_intern_test");
        ok.withMethod(9, "get", "()Ljava/lang/String;", 1, 0, c -> c.ldc(sIdx).areturn());
        Class<?> cls = new MemoryLoader().define("InternStr", ok.build());
        String s = (String) cls.getMethod("get").invoke(null);
        if (s != "conformance_intern_test".intern()) throw new AssertionError("string constant not interned");
        // Bad CONSTANT_String pointing to Integer
        ClassBuilder bad = ClassBuilder.of("BadStrConst");
        int intIdx = bad.cp().integer(1);
        bad.cp().addRaw(new byte[]{ClassBuilder.TAG_STRING, (byte)(intIdx>>>8), (byte)intIdx}, false);
        try {
            new MemoryLoader().define("BadStrConst", bad.build());
            throw new AssertionError("CONSTANT_String pointing to Integer accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.4.3 passed");
    }
}
