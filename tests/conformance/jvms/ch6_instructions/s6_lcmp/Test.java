import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLCMP");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(10L).lconst(5L).u1(0x94).ireturn());
        Class<?> cls = new MemoryLoader().define("OpLCMP", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 1) throw new AssertionError("JVMS.6.LCMP expected 1, got " + res);
        System.out.println("JVMS.6.LCMP passed");
    }
}
