import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpD2F");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.dconst(12.0d).u1(0x90).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpD2F", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 12) throw new AssertionError("JVMS.6.D2F expected 12, got " + res);
        System.out.println("JVMS.6.D2F passed");
    }
}
