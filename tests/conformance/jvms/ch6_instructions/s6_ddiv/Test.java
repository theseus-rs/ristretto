import support.*;
public class Test {

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpDDIV");
        cb.withMethod(9, "run", "()I", 4, 2, c -> c.dconst(24.0d).dconst(4.0d).u1(0x6F).d2i().ireturn());
        Class<?> cls = new MemoryLoader().define("OpDDIV", cb.build());
        int res = (Integer) cls.getMethod("run").invoke(null);
        if (res != 6) throw new AssertionError("JVMS.6.DDIV expected 6, got " + res);
        System.out.println("JVMS.6.DDIV passed");
    }
}
