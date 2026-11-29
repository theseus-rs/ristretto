import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLSTORE_1");
        cb.withMethod(9, "run", "()I", 2, 3, c -> c.lconst(20L).u1(64).u1(31).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLSTORE_1", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 20) throw new AssertionError("JVMS.6.LSTORE_1 expected 20, got " + res);
        System.out.println("JVMS.6.LSTORE_1 passed");
    }
}
