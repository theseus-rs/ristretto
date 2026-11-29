import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLUSHR");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(-1L).bipush(60).u1(0x7D).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLUSHR", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 15) throw new AssertionError("JVMS.7.LUSHR expected 15, got " + res);
        System.out.println("JVMS.7.LUSHR passed");
    }
}
