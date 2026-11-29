import support.*;
public class Test {
    public static int mark;
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpReturn")
            .withMethod(9, "run", "()V", 1, 0, c -> c.iconst(1).putstatic("Test", "mark", "I").u1(0xB1));
        Class<?> cls = new MemoryLoader().define("OpReturn", cb.build());
        cls.getMethod("run").invoke(null);
        if (mark != 1) throw new AssertionError("JVMS.6.RETURN");
        System.out.println("JVMS.6.RETURN passed");
    }
}
