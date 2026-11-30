import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpI2C");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.iconst(-1).u1(0x92).ireturn());
        Class<?> cls = new MemoryLoader().define("OpI2C", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 65535) throw new AssertionError("JVMS.6.I2C expected 65535, got " + res);
        System.out.println("JVMS.6.I2C passed");
    }
}
