import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpL2D");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(16L).u1(0x8A).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpL2D", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 16) throw new AssertionError("JVMS.6.L2D expected 16, got " + res);
        System.out.println("JVMS.6.L2D passed");
    }
}
