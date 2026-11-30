import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // Static ConstantValue is initialized BEFORE <clinit> reads it!
        ClassBuilder cb = ClassBuilder.of("ConstValInit");
        int cIdx = cb.cp().integer(99);
        cb.withConstantField(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC | ClassBuilder.ACC_FINAL, "C", "I", cIdx);
        cb.withField(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "OBSERVED", "I");
        cb.withMethod(ClassBuilder.ACC_STATIC, "<clinit>", "()V", 1, 0,
            c -> c.getstatic("ConstValInit", "C", "I").putstatic("ConstValInit", "OBSERVED", "I").returnVoid());
        Class<?> cls = new MemoryLoader().define("ConstValInit", cb.build());
        if (cls.getField("OBSERVED").getInt(null) != 99) throw new AssertionError("ConstantValue not set before <clinit>");
        System.out.println("JVMS.4.7.2 passed");
    }
}
