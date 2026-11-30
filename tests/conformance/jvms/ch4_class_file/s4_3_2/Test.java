import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder ok = ClassBuilder.of("ArrFieldOk").withField(ClassBuilder.ACC_PUBLIC, "a", "[[Ljava/lang/String;");
        Class<?> cls = new MemoryLoader().define("ArrFieldOk", ok.build());
        if (cls.getField("a").getType() != String[][].class) throw new AssertionError("rank/component");
        byte[] bad = ClassBuilder.of("VoidArrField").withField(ClassBuilder.ACC_PUBLIC, "v", "[V").build();
        try {
            new MemoryLoader().define("VoidArrField", bad);
            throw new AssertionError("[V field descriptor accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.3.2 passed");
    }
}
