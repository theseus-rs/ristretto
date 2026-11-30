import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDreturn")
            .withMethod(9, "run", "()D", 2, 0, c -> c.dconst(1.0d).u1(0xAF));
        Class<?> cls = new MemoryLoader().define("OpDreturn", cb.build());
        if ((Double) cls.getMethod("run").invoke(null) != 1.0d) throw new AssertionError("JVMS.7.DRETURN");
        System.out.println("JVMS.7.DRETURN passed");
    }
}
