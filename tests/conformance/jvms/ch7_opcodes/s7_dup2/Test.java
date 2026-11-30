import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDup2");
        cb.withMethod(9, "run", "()I", 4, 0, c -> c.lconst(16L).u1(0x5C).ladd().l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDup2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 32) throw new AssertionError("JVMS.7.DUP2 expected 32, got " + res);
        System.out.println("JVMS.7.DUP2 passed");
    }
}
