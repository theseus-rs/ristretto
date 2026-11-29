import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDNEG");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.dconst(8.0d).u1(0x77).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDNEG", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != -8) throw new AssertionError("JVMS.7.DNEG expected -8, got " + res);
        System.out.println("JVMS.7.DNEG passed");
    }
}
