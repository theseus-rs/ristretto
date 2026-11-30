import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLSTORE_0");
        cb.withMethod(9, "run", "()I", 2, 2, c -> c.lconst(20L).u1(63).u1(30).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLSTORE_0", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 20) throw new AssertionError("JVMS.6.LSTORE_0 expected 20, got " + res);
        System.out.println("JVMS.6.LSTORE_0 passed");
    }
}
