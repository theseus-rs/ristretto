import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpIUSHR");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.iconst(-1).bipush(28).u1(0x7C).ireturn());
        Class<?> cls = new MemoryLoader().define("OpIUSHR", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 15) throw new AssertionError("JVMS.6.IUSHR expected 15, got " + res);
        System.out.println("JVMS.6.IUSHR passed");
    }
}
