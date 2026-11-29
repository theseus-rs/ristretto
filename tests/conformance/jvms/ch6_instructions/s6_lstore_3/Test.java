import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLSTORE_3");
        cb.withMethod(9, "run", "()I", 2, 5, c -> c.lconst(20L).u1(66).u1(33).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLSTORE_3", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 20) throw new AssertionError("JVMS.6.LSTORE_3 expected 20, got " + res);
        System.out.println("JVMS.6.LSTORE_3 passed");
    }
}
