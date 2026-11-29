import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpL2F");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.lconst(15L).u1(0x89).f2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpL2F", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 15) throw new AssertionError("JVMS.7.L2F expected 15, got " + res);
        System.out.println("JVMS.7.L2F passed");
    }
}
