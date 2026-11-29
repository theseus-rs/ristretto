import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpI2S");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.ldcInt(65535).u1(0x93).ireturn());
        Class<?> cls = new MemoryLoader().define("OpI2S", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -1) throw new AssertionError("JVMS.7.I2S expected -1, got " + res);
        System.out.println("JVMS.7.I2S passed");
    }
}
