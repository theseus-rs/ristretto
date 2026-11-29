import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLNEG");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(43L).u1(0x75).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLNEG", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -43) throw new AssertionError("JVMS.7.LNEG expected -43, got " + res);
        System.out.println("JVMS.7.LNEG passed");
    }
}
