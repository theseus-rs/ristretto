import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpL2I");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(0x10000002AL).u1(0x88).ireturn());
        Class<?> cls = new MemoryLoader().define("OpL2I", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 42) throw new AssertionError("JVMS.6.L2I expected 42, got " + res);
        System.out.println("JVMS.6.L2I passed");
    }
}
