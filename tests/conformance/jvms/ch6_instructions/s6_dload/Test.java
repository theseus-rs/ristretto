import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDload");
        cb.withMethod(9, "run", "()I", 2, 7, c -> c.dconst(45.0d).u1(0x39).u1(5).u1(0x18).u1(5).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDload", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 45) throw new AssertionError("JVMS.6.DLOAD expected 45, got " + res);
        System.out.println("JVMS.6.DLOAD passed");
    }
}
