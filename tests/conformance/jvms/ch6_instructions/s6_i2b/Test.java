import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpI2B");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.sipush(255).u1(0x91).ireturn());
        Class<?> cls = new MemoryLoader().define("OpI2B", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -1) throw new AssertionError("JVMS.6.I2B expected -1, got " + res);
        System.out.println("JVMS.6.I2B passed");
    }
}
