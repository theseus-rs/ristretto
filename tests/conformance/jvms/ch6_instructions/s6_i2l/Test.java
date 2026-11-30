import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpI2L");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(-5).u1(0x85).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpI2L", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -5) throw new AssertionError("JVMS.6.I2L expected -5, got " + res);
        System.out.println("JVMS.6.I2L passed");
    }
}
