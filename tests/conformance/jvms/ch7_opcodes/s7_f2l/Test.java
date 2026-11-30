import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpF2L");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(9.9f).u1(0x8C).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpF2L", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 9) throw new AssertionError("JVMS.7.F2L expected 9, got " + res);
        System.out.println("JVMS.7.F2L passed");
    }
}
