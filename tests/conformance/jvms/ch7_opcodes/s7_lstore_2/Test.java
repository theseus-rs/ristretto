import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLSTORE_2");
        cb.withMethod(9, "run", "()I", 2, 4, c -> c.lconst(20L).u1(65).u1(32).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLSTORE_2", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 20) throw new AssertionError("JVMS.7.LSTORE_2 expected 20, got " + res);
        System.out.println("JVMS.7.LSTORE_2 passed");
    }
}
