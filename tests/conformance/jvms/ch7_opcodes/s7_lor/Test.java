import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLOR");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(0x0AL).lconst(0x05L).u1(0x81).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLOR", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 15) throw new AssertionError("JVMS.7.LOR expected 15, got " + res);
        System.out.println("JVMS.7.LOR passed");
    }
}
