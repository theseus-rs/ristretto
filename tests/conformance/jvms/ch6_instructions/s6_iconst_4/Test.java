import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIconst4");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(7).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIconst4", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 4) throw new AssertionError("JVMS.6.ICONST_4 expected 4, got " + res);
        System.out.println("JVMS.6.ICONST_4 passed");
    }
}
