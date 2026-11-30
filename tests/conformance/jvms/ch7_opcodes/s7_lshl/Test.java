import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLSHL");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(3L).iconst(3).u1(0x79).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLSHL", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 24) throw new AssertionError("JVMS.7.LSHL expected 24, got " + res);
        System.out.println("JVMS.7.LSHL passed");
    }
}
