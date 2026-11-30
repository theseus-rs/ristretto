import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpF2I");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(9.9f).u1(0x8B).ireturn());
        Class<?> cls = new MemoryLoader().define("OpF2I", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 9) throw new AssertionError("JVMS.6.F2I expected 9, got " + res);
        System.out.println("JVMS.6.F2I passed");
    }
}
