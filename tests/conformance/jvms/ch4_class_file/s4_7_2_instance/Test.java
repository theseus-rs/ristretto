import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("InstConstVal").withDefaultConstructor();
        int cIdx = cb.cp().integer(123);
        cb.withConstantField(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_FINAL, "inst", "I", cIdx);
        Class<?> cls = new MemoryLoader().define("InstConstVal", cb.build());
        Object obj = cls.getConstructor().newInstance();
        if (cls.getField("inst").getInt(obj) != 0) throw new AssertionError("ConstantValue must be ignored on instance field");
        System.out.println("JVMS.4.7.2.INSTANCE passed");
    }
}
