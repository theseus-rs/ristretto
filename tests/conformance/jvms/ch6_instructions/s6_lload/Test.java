import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLload");
        cb.withMethod(9, "run", "()I", 2, 7, c -> c.lconst(43L).u1(0x37).u1(5).u1(0x16).u1(5).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLload", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 43) throw new AssertionError("JVMS.6.LLOAD expected 43, got " + res);
        System.out.println("JVMS.6.LLOAD passed");
    }
}
