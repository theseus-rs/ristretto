import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLDIV");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(-23L).lconst(5L).u1(0x6D).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLDIV", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -4) throw new AssertionError("JVMS.6.LDIV expected -4, got " + res);
        System.out.println("JVMS.6.LDIV passed");
    }
}
