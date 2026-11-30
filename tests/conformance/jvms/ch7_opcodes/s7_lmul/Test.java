import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpLMUL");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(6L).lconst(8L).u1(0x69).l2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpLMUL", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 48) throw new AssertionError("JVMS.7.LMUL expected 48, got " + res);
        System.out.println("JVMS.7.LMUL passed");
    }
}
