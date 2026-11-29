import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpI2D");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(14).u1(0x87).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpI2D", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 14) throw new AssertionError("JVMS.7.I2D expected 14, got " + res);
        System.out.println("JVMS.7.I2D passed");
    }
}
