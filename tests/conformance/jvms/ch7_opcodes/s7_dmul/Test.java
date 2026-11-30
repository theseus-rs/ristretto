import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDMUL");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.dconst(3.0d).dconst(5.0d).u1(0x6B).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDMUL", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 15) throw new AssertionError("JVMS.7.DMUL expected 15, got " + res);
        System.out.println("JVMS.7.DMUL passed");
    }
}
