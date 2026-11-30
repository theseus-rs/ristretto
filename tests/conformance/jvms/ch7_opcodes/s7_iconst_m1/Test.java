import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIconstM1");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.u1(0x02).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIconstM1", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -1) throw new AssertionError("JVMS.7.ICONST_M1 expected -1, got " + res);
        System.out.println("JVMS.7.ICONST_M1 passed");
    }
}
