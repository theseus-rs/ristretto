import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpFSUB");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.fconst(20.0f).fconst(5.0f).u1(0x66).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpFSUB", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 15) throw new AssertionError("JVMS.6.FSUB expected 15, got " + res);
        System.out.println("JVMS.6.FSUB passed");
    }
}
