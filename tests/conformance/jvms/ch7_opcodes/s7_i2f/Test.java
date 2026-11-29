import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpI2F");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.bipush(13).u1(0x86).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpI2F", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 13) throw new AssertionError("JVMS.7.I2F expected 13, got " + res);
        System.out.println("JVMS.7.I2F passed");
    }
}
