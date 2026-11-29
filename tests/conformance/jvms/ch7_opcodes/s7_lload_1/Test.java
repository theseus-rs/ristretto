import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLLOAD_1");
        cb.withMethod(9, "run", "()I", 2, 3, c -> c.lconst(19L).u1(64).u1(31).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLLOAD_1", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 19) throw new AssertionError("JVMS.7.LLOAD_1 expected 19, got " + res);
        System.out.println("JVMS.7.LLOAD_1 passed");
    }
}
