import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpD2I");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.dconst(-9.9d).u1(0x8E).ireturn());
        Class<?> cls = new MemoryLoader().define("OpD2I", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -9) throw new AssertionError("JVMS.6.D2I expected -9, got " + res);
        System.out.println("JVMS.6.D2I passed");
    }
}
