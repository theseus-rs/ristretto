import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLLOAD_2");
        cb.withMethod(9, "run", "()I", 2, 4, c -> c.lconst(19L).u1(65).u1(32).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLLOAD_2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 19) throw new AssertionError("JVMS.7.LLOAD_2 expected 19, got " + res);
        System.out.println("JVMS.7.LLOAD_2 passed");
    }
}
