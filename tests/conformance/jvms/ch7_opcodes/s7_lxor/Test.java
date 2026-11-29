import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLXOR");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(0x0FL).lconst(0x09L).u1(0x83).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLXOR", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 6) throw new AssertionError("JVMS.7.LXOR expected 6, got " + res);
        System.out.println("JVMS.7.LXOR passed");
    }
}
